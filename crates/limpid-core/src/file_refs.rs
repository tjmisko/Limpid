//! `gf`: find file paths in the agent-written part of a span of a document
//! and resolve them, deterministically, to files on disk.
//!
//! Extraction reads the parsed [`Doc`], never the rendered text, and skips
//! what the user wrote: saved replies and comments ([`BlockKind::Annotation`])
//! and, on an agent page, the quoted prompt under each `# Turn N` heading.
//!
//! Resolution only ever consults the page's own context (the session `cwd`
//! from its meta file, the page's directory, their git root) and never the
//! viewer's working directory, so the same page resolves the same way however
//! limpid was launched. Every result is a file that exists.

use crate::doc::{Block, BlockKind, Doc, Inline, Mode};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

/// How sure extraction is that a candidate is meant as a path. Lower is
/// surer; results sort by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    /// The `href` of a Markdown link: a relative path or `file://` URL.
    Link,
    /// A whole inline code span.
    InlineCode,
    /// A path-shaped token in prose.
    Prose,
    /// A path-shaped token inside a fenced or indented code block.
    CodeBlock,
}

/// A file name as `git ls-files -z` prints it: the file's own bytes on Unix.
#[cfg(unix)]
fn path_from_git(name: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(name))
}

/// A file name as `git ls-files -z` prints it: UTF-8 on Windows.
#[cfg(not(unix))]
fn path_from_git(name: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(name).into_owned())
}

/// One path-like mention found in the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRef {
    /// The mention as written, e.g. `` src/foo.rs:42 ``.
    pub text: String,
    /// The path part, cleaned: no wrapping quotes, trailing punctuation or
    /// location suffix.
    pub path: String,
    pub line: Option<u32>,
    pub col: Option<u32>,
    pub tier: Tier,
    /// Byte offset of the mention's block in `Doc::source`; orders mentions.
    pub at: usize,
}

/// Where relative paths are looked up, in order of preference.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bases {
    /// What `~` expands to.
    pub home: Option<PathBuf>,
    /// Directories a relative path is joined to, first existing match wins.
    pub dirs: Vec<PathBuf>,
    /// The repository searched for bare file names and partial paths.
    pub repo_root: Option<PathBuf>,
}

/// The filesystem as resolution sees it, so tests need no disk.
pub trait Fs {
    fn is_file(&self, path: &Path) -> bool;
    fn is_dir(&self, path: &Path) -> bool;
    /// The top of the git work tree holding `dir`, if any.
    fn git_root(&self, dir: &Path) -> Option<PathBuf>;
    /// Files tracked (and untracked but not ignored) under `root`, relative
    /// to it, sorted.
    fn tracked_files(&self, root: &Path) -> Vec<PathBuf>;
}

/// The real filesystem. Caches `git` answers for its lifetime; make one per
/// `gf` press or per page.
#[derive(Default)]
pub struct RealFs {
    cache: std::cell::RefCell<std::collections::HashMap<PathBuf, Vec<PathBuf>>>,
}

impl Fs for RealFs {
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }
    fn git_root(&self, dir: &Path) -> Option<PathBuf> {
        let output = limpid_platform::process::command("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "--show-toplevel"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        let root = text.trim_end_matches(['\n', '\r']);
        if root.is_empty() {
            return None;
        }
        Some(PathBuf::from(root))
    }
    fn tracked_files(&self, root: &Path) -> Vec<PathBuf> {
        if let Some(cached) = self.cache.borrow().get(root) {
            return cached.clone();
        }
        let files = limpid_platform::process::command("git")
            .arg("-C")
            .arg(root)
            .args([
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| {
                let mut files: Vec<PathBuf> = output
                    .stdout
                    .split(|byte| *byte == 0)
                    .filter(|name| !name.is_empty())
                    .map(path_from_git)
                    .collect();
                files.sort();
                files.dedup();
                files
            })
            .unwrap_or_default();
        self.cache
            .borrow_mut()
            .insert(root.to_path_buf(), files.clone());
        files
    }
}

/// A file `gf` can open: one row of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Absolute, canonical where possible.
    pub path: PathBuf,
    /// The path relative to the base it matched, or absolute (with `~`) when
    /// it matched none.
    pub label: String,
    /// The first mention's location.
    pub line: Option<u32>,
    pub col: Option<u32>,
    /// Every mention that resolved here, as written, in document order.
    pub mentions: Vec<String>,
}

// ---------------------------------------------------------------- extraction

/// The mentions in the agent-written part of `range` (the focused block or
/// the visual selection), in document order.
pub fn extract(doc: &Doc, range: Range<usize>) -> Vec<FileRef> {
    let mut out = Vec::new();
    walk(&doc.blocks, &range, doc.mode == Mode::Agent, &mut out);
    out
}

fn overlaps(src: &Range<usize>, range: &Range<usize>) -> bool {
    let end = range.end.max(range.start + 1);
    src.start < end && range.start < src.end
}

/// Whether `block` is the `# Turn N` heading that opens an agent-page turn.
fn is_turn_heading(block: &Block) -> bool {
    let BlockKind::Heading {
        level: 1, inlines, ..
    } = &block.kind
    else {
        return false;
    };
    let mut text = String::new();
    for inline in inlines {
        if let Inline::Text(part) = inline {
            text.push_str(part);
        }
    }
    text.trim()
        .strip_prefix("Turn ")
        .is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}
fn walk(siblings: &[Block], range: &Range<usize>, agent: bool, out: &mut Vec<FileRef>) {
    for (index, block) in siblings.iter().enumerate() {
        if !overlaps(&block.src, range) {
            continue;
        }
        let at = block.src.start;
        match &block.kind {
            BlockKind::Annotation { .. } => {}
            BlockKind::Heading { inlines, .. } | BlockKind::Paragraph(inlines) => {
                scan_inlines(inlines, at, out);
            }
            BlockKind::Code { text, .. } => scan_code(text, at, out),
            BlockKind::List { items, .. } => {
                for item in items {
                    walk(&item.blocks, range, agent, out);
                }
            }
            BlockKind::Quote { callout, blocks } => {
                let user_prompt = agent
                    && callout.is_none()
                    && index > 0
                    && is_turn_heading(&siblings[index - 1]);
                if !user_prompt {
                    walk(blocks, range, agent, out);
                }
            }
            BlockKind::Table { head, rows, .. } => {
                for cell in head.iter().chain(rows.iter().flatten()) {
                    scan_inlines(cell, at, out);
                }
            }
            BlockKind::Field {
                prompt, options, ..
            } => {
                scan_inlines(prompt, at, out);
                for option in options {
                    scan_inlines(option, at, out);
                }
            }
            BlockKind::FootnoteDef { blocks, .. } => walk(blocks, range, agent, out),
            BlockKind::Math { .. }
            | BlockKind::Mermaid { .. }
            | BlockKind::Rule
            | BlockKind::Image { .. }
            | BlockKind::Html(_) => {}
        }
    }
}

fn scan_inlines(inlines: &[Inline], at: usize, out: &mut Vec<FileRef>) {
    let mut text = String::new();
    for inline in inlines {
        if let Inline::Text(part) = inline {
            text.push_str(part);
            continue;
        }
        flush_prose(&mut text, at, out);
        match inline {
            Inline::Code(code) => out.extend(candidate(code, Tier::InlineCode, at)),
            Inline::Link {
                href,
                inlines: label,
                ..
            } => match link_candidate(href, at) {
                Some(found) => out.push(found),
                None => scan_inlines(label, at, out),
            },
            Inline::Emph(inner) | Inline::Strong(inner) | Inline::Strike(inner) => {
                scan_inlines(inner, at, out);
            }
            _ => {}
        }
    }
    flush_prose(&mut text, at, out);
}

fn flush_prose(text: &mut String, at: usize, out: &mut Vec<FileRef>) {
    for token in text.split_whitespace() {
        out.extend(candidate(token, Tier::Prose, at));
    }
    text.clear();
}

fn scan_code(text: &str, at: usize, out: &mut Vec<FileRef>) {
    let separator = |c: char| c.is_whitespace() || "\"'`()[]<>{},;=".contains(c);
    for token in text.split(separator).filter(|token| !token.is_empty()) {
        out.extend(candidate(token, Tier::CodeBlock, at));
    }
}

struct Cleaned {
    text: String,
    path: String,
    line: Option<u32>,
    col: Option<u32>,
}

const LEADING_WRAP: &[char] = &['"', '\'', '`', '(', '[', '<'];
const TRAILING_WRAP: &[char] = &['"', '\'', '`', ')', ']', '>', '.', ',', ';', ':', '!', '?'];

fn parse_number(digits: &str) -> Option<u32> {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// `foo.rs (line 12)` and `foo.rs, line 12`: the path and the line.
fn split_line_words(text: &str) -> Option<(&str, u32)> {
    let trimmed = text.trim_end_matches([')', ']', '.', ',', ';', '!', '?', ' ']);
    let (head, number) = trimmed.rsplit_once(' ')?;
    let line = parse_number(number)?;
    let path = head
        .strip_suffix("(line")
        .or_else(|| head.strip_suffix(", line"))?;
    Some((path.trim_end(), line))
}

/// `#L12`, `#L12-L20`, `#L12C5`: the first number after `#L`.
fn split_hash_line(text: &str) -> Option<(&str, u32)> {
    let (path, fragment) = text.rsplit_once("#L")?;
    let digits: String = fragment
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let rest = &fragment[digits.len()..];
    if !(rest.is_empty() || rest.starts_with(['-', 'C'])) {
        return None;
    }
    Some((path, parse_number(&digits)?))
}

/// `:12` and `:12:5`.
fn split_colon_location(text: &str) -> Option<(&str, u32, Option<u32>)> {
    let (head, last) = text.rsplit_once(':')?;
    let last = parse_number(last)?;
    if let Some((path, line)) = head.rsplit_once(':')
        && let Some(line) = parse_number(line)
        && !path.is_empty()
    {
        return Some((path, line, Some(last)));
    }
    if head.is_empty() {
        return None;
    }
    Some((head, last, None))
}

fn is_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.contains('\\') || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Strip wrapping and trailing punctuation from a mention and split off its
/// location. `None` when nothing path-like is left.
fn clean(raw: &str) -> Option<Cleaned> {
    let raw = raw.trim();
    let start = raw.trim_start_matches(LEADING_WRAP);
    let mut text = start.trim_end_matches(TRAILING_WRAP);
    let mut line = None;
    let mut col = None;
    let mut path = text;
    if let Some((head, number)) = split_line_words(start) {
        path = head.trim_start_matches(LEADING_WRAP);
        text = raw;
        line = Some(number);
    } else if let Some((head, number)) = split_hash_line(text) {
        path = head;
        line = Some(number);
    } else if let Some((head, first, second)) = split_colon_location(text) {
        path = head;
        line = Some(first);
        col = second;
    }
    let path = path.trim_end_matches(TRAILING_WRAP);
    if path.is_empty() || is_windows_path(path) {
        return None;
    }
    Some(Cleaned {
        text: text.to_owned(),
        path: path.to_owned(),
        line,
        col,
    })
}

/// 1 to 10 alphanumerics after the last dot of the last component, with a
/// non-empty stem.
fn has_extension(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && (1..=10).contains(&extension.len())
        && extension.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn looks_like_code(path: &str) -> bool {
    path.starts_with('-')
        || path.contains("://")
        || path.contains(['(', ')', '=', ';', '{', '<', '>', '|', '*'])
}

fn prose_shaped(path: &str) -> bool {
    let anchored = path.len() > 1
        && ["/", "~/", "./", "../"]
            .iter()
            .any(|prefix| path.starts_with(prefix));
    anchored || (path.contains('/') && has_extension(path))
}

fn candidate(raw: &str, tier: Tier, at: usize) -> Option<FileRef> {
    let cleaned = clean(raw)?;
    if looks_like_code(&cleaned.path) {
        return None;
    }
    let shaped = match tier {
        Tier::Link => true,
        Tier::InlineCode => cleaned.path.contains('/') || has_extension(&cleaned.path),
        Tier::Prose | Tier::CodeBlock => prose_shaped(&cleaned.path),
    };
    shaped.then_some(FileRef {
        text: cleaned.text,
        path: cleaned.path,
        line: cleaned.line,
        col: cleaned.col,
        tier,
        at,
    })
}

fn has_scheme(href: &str) -> bool {
    let Some((scheme, _)) = href.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .and_then(|pair| std::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        match (bytes[at], hex) {
            (b'%', Some(byte)) => {
                decoded.push(byte);
                at += 3;
            }
            (byte, _) => {
                decoded.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(decoded).unwrap_or_else(|_| text.to_owned())
}

/// A Markdown link whose `href` names a file: relative, absolute, `~/` or
/// `file://`. Other schemes and pure fragments are not files.
fn link_candidate(href: &str, at: usize) -> Option<FileRef> {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return None;
    }
    let local = match href.get(..7) {
        Some(prefix) if prefix.eq_ignore_ascii_case("file://") => {
            let rest = &href[7..];
            rest.strip_prefix("localhost").unwrap_or(rest)
        }
        _ if has_scheme(href) => return None,
        _ => href,
    };
    let (path, fragment) = match local.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (local, None),
    };
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let mut decoded = percent_decode(path);
    if let Some(fragment) = fragment.filter(|f| f.starts_with('L')) {
        decoded.push('#');
        decoded.push_str(fragment);
    }
    let cleaned = clean(&decoded)?;
    Some(FileRef {
        text: href.to_owned(),
        path: cleaned.path,
        line: cleaned.line,
        col: cleaned.col,
        tier: Tier::Link,
        at,
    })
}

// ---------------------------------------------------------------- resolution

/// The lookup bases for a page. `page` is the Markdown file shown, if any;
/// `session_cwd` is the agent session's working directory from the page's
/// meta file; `agent` is true for an agent page.
pub fn bases_for(
    page: Option<&Path>,
    session_cwd: Option<&Path>,
    agent: bool,
    home: Option<&Path>,
    fs: &dyn Fs,
) -> Bases {
    let page_dir = page
        .and_then(Path::parent)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf);
    let existing = |dir: Option<&Path>| dir.filter(|dir| fs.is_dir(dir)).map(Path::to_path_buf);
    let cwd = existing(session_cwd);
    let page_dir = existing(page_dir.as_deref());
    let cwd_root = cwd.as_deref().and_then(|dir| fs.git_root(dir));
    let page_root = page_dir.as_deref().and_then(|dir| fs.git_root(dir));
    let candidates: [Option<PathBuf>; 3] = if agent {
        [cwd.clone(), cwd_root.clone(), page_dir.clone()]
    } else {
        [page_dir.clone(), page_root.clone(), cwd.clone()]
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in candidates.into_iter().flatten() {
        if fs.is_dir(&dir) && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    let session_root = cwd_root.filter(|_| agent);
    let repo_root = session_root.or(page_root).or_else(|| dirs.first().cloned());
    Bases {
        home: home.map(Path::to_path_buf),
        dirs,
        repo_root,
    }
}

/// Collapse `.` and `..` components without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let last = out.components().next_back();
                match last {
                    Some(Component::Normal(_)) => {
                        out.pop();
                    }
                    Some(Component::RootDir) => {}
                    _ => out.push(".."),
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `~/rest` for a path under home, else the path itself.
pub fn absolute_label(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home
        && let Ok(rest) = path.strip_prefix(home)
        && !rest.as_os_str().is_empty()
    {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

fn label_under(path: &Path, base: &Path, home: Option<&Path>) -> String {
    match path.strip_prefix(base) {
        Ok(rest) if !rest.as_os_str().is_empty() => rest.display().to_string(),
        _ => absolute_label(path, home),
    }
}

/// The files `reference` names, in search order, each with its label.
fn hits(reference: &FileRef, bases: &Bases, fs: &dyn Fs) -> Vec<(PathBuf, String)> {
    let home = bases.home.as_deref();
    let written = reference.path.as_str();
    let expanded = if written == "~" {
        return Vec::new();
    } else if let Some(rest) = written.strip_prefix("~/") {
        let Some(home) = home else {
            return Vec::new();
        };
        home.join(rest)
    } else {
        PathBuf::from(written)
    };
    if expanded.is_absolute() {
        let path = normalize(&expanded);
        if fs.is_file(&path) {
            let label = absolute_label(&path, home);
            return vec![(path, label)];
        }
        return Vec::new();
    }
    for dir in &bases.dirs {
        let path = normalize(&dir.join(&expanded));
        if fs.is_file(&path) {
            let label = label_under(&path, dir, home);
            return vec![(path, label)];
        }
    }
    let Some(root) = &bases.repo_root else {
        return Vec::new();
    };
    let tail = normalize(&expanded);
    if tail.as_os_str().is_empty() || tail.components().next() == Some(Component::ParentDir) {
        return Vec::new();
    }
    let mut found: Vec<PathBuf> = fs
        .tracked_files(root)
        .into_iter()
        .filter(|tracked| tracked.ends_with(&tail))
        .filter(|tracked| fs.is_file(&root.join(tracked)))
        .collect();
    found.sort_by(|a, b| {
        (a.components().count(), a.as_path()).cmp(&(b.components().count(), b.as_path()))
    });
    found
        .into_iter()
        .map(|tracked| (root.join(&tracked), tracked.display().to_string()))
        .collect()
}

struct Entry {
    target: Target,
    tier: Tier,
    at: usize,
    order: usize,
}

/// Resolve every mention, drop those that match no file, and merge mentions
/// of the same file. Ordered by (best tier, first mention), then path.
pub fn resolve_all(refs: &[FileRef], bases: &Bases, fs: &dyn Fs) -> Vec<Target> {
    let mut entries: Vec<Entry> = Vec::new();
    for reference in refs {
        for (order, (path, label)) in hits(reference, bases, fs).into_iter().enumerate() {
            let Some(entry) = entries.iter_mut().find(|e| e.target.path == path) else {
                entries.push(Entry {
                    target: Target {
                        path,
                        label,
                        line: reference.line,
                        col: reference.col.filter(|_| reference.line.is_some()),
                        mentions: vec![reference.text.clone()],
                    },
                    tier: reference.tier,
                    at: reference.at,
                    order,
                });
                continue;
            };
            if !entry.target.mentions.contains(&reference.text) {
                entry.target.mentions.push(reference.text.clone());
            }
            if entry.target.line.is_none() && reference.line.is_some() {
                entry.target.line = reference.line;
                entry.target.col = reference.col;
            }
            entry.tier = entry.tier.min(reference.tier);
            if reference.at < entry.at {
                entry.at = reference.at;
                entry.order = order;
            }
        }
    }
    entries.sort_by_key(|entry| (entry.tier, entry.at, entry.order));
    entries.into_iter().map(|entry| entry.target).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::parse;
    use crate::settings::Settings;
    use std::collections::{HashMap, HashSet};

    #[derive(Default)]
    struct FakeFs {
        files: HashSet<PathBuf>,
        dirs: HashSet<PathBuf>,
        roots: HashMap<PathBuf, PathBuf>,
        tracked: HashMap<PathBuf, Vec<PathBuf>>,
    }

    impl FakeFs {
        fn file(mut self, path: &str) -> Self {
            self.files.insert(path.into());
            self
        }
        fn dir(mut self, path: &str) -> Self {
            self.dirs.insert(path.into());
            self
        }
        fn root(mut self, dir: &str, root: &str) -> Self {
            self.roots.insert(dir.into(), root.into());
            self
        }
        fn tracked(mut self, root: &str, files: &[&str]) -> Self {
            let list = files.iter().map(PathBuf::from).collect();
            self.tracked.insert(root.into(), list);
            for file in files {
                self.files.insert(Path::new(root).join(file));
            }
            self
        }
    }

    impl Fs for FakeFs {
        fn is_file(&self, path: &Path) -> bool {
            self.files.contains(path)
        }
        fn is_dir(&self, path: &Path) -> bool {
            self.dirs.contains(path)
        }
        fn git_root(&self, dir: &Path) -> Option<PathBuf> {
            self.roots.get(dir).cloned()
        }
        fn tracked_files(&self, root: &Path) -> Vec<PathBuf> {
            self.tracked.get(root).cloned().unwrap_or_default()
        }
    }

    fn doc(markdown: &str, mode: Mode) -> Doc {
        parse(markdown, mode, &Settings::default())
    }

    fn refs_in(markdown: &str, mode: Mode) -> Vec<FileRef> {
        let doc = doc(markdown, mode);
        extract(&doc, 0..doc.source.len())
    }

    fn paths(markdown: &str) -> Vec<String> {
        refs_in(markdown, Mode::File)
            .into_iter()
            .map(|r| r.path)
            .collect()
    }

    fn bases(dirs: &[&str], repo: Option<&str>) -> Bases {
        Bases {
            home: Some("/home/me".into()),
            dirs: dirs.iter().map(PathBuf::from).collect(),
            repo_root: repo.map(PathBuf::from),
        }
    }

    fn resolve(markdown: &str, bases: &Bases, fs: &FakeFs) -> Vec<Target> {
        resolve_all(&refs_in(markdown, Mode::File), bases, fs)
    }

    fn only(markdown: &str) -> FileRef {
        let mut found = refs_in(markdown, Mode::File);
        assert_eq!(found.len(), 1, "{found:?}");
        found.remove(0)
    }

    #[test]
    fn should_split_the_line_when_inline_code_has_a_colon_suffix() {
        let found = only("See `src/foo.rs:42`.");
        assert_eq!(found.path, "src/foo.rs");
        assert_eq!(found.line, Some(42));
        assert_eq!(found.col, None);
        assert_eq!(found.tier, Tier::InlineCode);
        assert_eq!(found.text, "src/foo.rs:42");
    }

    #[test]
    fn should_split_line_and_column_when_there_are_two_numbers() {
        let found = only("See `src/foo.rs:12:5`.");
        assert_eq!((found.line, found.col), (Some(12), Some(5)));
        assert_eq!(found.path, "src/foo.rs");
    }

    #[test]
    fn should_take_the_first_line_when_the_suffix_is_a_github_range() {
        let found = only("See `src/foo.rs#L12-L20`.");
        assert_eq!((found.line, found.col), (Some(12), None));
        assert_eq!(found.path, "src/foo.rs");
    }

    #[test]
    fn should_split_the_line_when_the_suffix_is_written_in_words() {
        let found = only("See `src/foo.rs (line 12)` and more.");
        assert_eq!((found.path.as_str(), found.line), ("src/foo.rs", Some(12)));
        let found = only("See `src/foo.rs, line 7`.");
        assert_eq!((found.path.as_str(), found.line), ("src/foo.rs", Some(7)));
    }

    #[test]
    fn should_not_extract_saved_replies_or_comments_when_they_mention_paths() {
        let markdown = "Body `a/b.rs`.\n\n<!-- limpid comment\nsee `c/d.rs` and /e/f.rs -->\n\nTail `g/h.rs`.\n";
        assert_eq!(paths(markdown), ["a/b.rs", "g/h.rs"]);
    }

    #[test]
    fn should_skip_the_prompt_quote_when_it_follows_a_turn_heading_on_an_agent_page() {
        let markdown = "# Turn 2\n\n> look at `p/q.rs`\n\nSee `r/s.rs`.\n\n> quoted `t/u.rs`\n";
        let found: Vec<_> = refs_in(markdown, Mode::Agent)
            .into_iter()
            .map(|r| r.path)
            .collect();
        assert_eq!(found, ["r/s.rs", "t/u.rs"]);
    }

    #[test]
    fn should_keep_the_quote_when_a_file_has_a_turn_heading() {
        let markdown = "# Turn 1\n\n> look at `p/q.rs`\n";
        assert_eq!(paths(markdown), ["p/q.rs"]);
    }

    #[test]
    fn should_keep_a_callout_when_it_follows_a_turn_heading_on_an_agent_page() {
        let markdown = "# Turn 1\n\n> [!NOTE]\n> see `p/q.rs`\n";
        let found = refs_in(markdown, Mode::Agent);
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn should_extract_nothing_when_prose_has_abbreviations_or_versions() {
        assert!(paths("e.g. this, i.e. that, v1.2 and 1.2.3 or and/or so.").is_empty());
    }

    #[test]
    fn should_ignore_a_bare_filename_when_it_is_in_prose() {
        assert!(paths("Edit foo.rs now.").is_empty());
    }

    #[test]
    fn should_extract_a_bare_filename_when_it_is_inline_code() {
        let found = only("Edit `foo.rs` now.");
        assert_eq!(
            (found.path.as_str(), found.tier),
            ("foo.rs", Tier::InlineCode)
        );
    }

    #[test]
    fn should_extract_prose_tokens_when_they_look_like_paths() {
        let found = refs_in(
            "Open /abs/a.rs, ~/b.md; (./c.txt) and ../d then src/e.rs.",
            Mode::File,
        );
        let got: Vec<_> = found.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(got, ["/abs/a.rs", "~/b.md", "./c.txt", "../d", "src/e.rs"]);
        assert!(found.iter().all(|r| r.tier == Tier::Prose));
    }

    #[test]
    fn should_reject_inline_code_when_it_looks_like_code() {
        for code in [
            "foo(a/b.rs)",
            "x = a/b.rs",
            "a/b.rs | wc",
            "src/*.rs",
            "-a/b.rs",
            "https://x.io/a.rs",
            "a<b>/c.rs",
            "let x; y/z.rs",
        ] {
            assert!(paths(&format!("`{code}`")).is_empty(), "{code}");
        }
    }

    #[test]
    fn should_keep_spaces_when_the_path_is_in_a_code_span() {
        let found = only("Read `my notes.md`.");
        assert_eq!(found.path, "my notes.md");
    }

    #[test]
    fn should_strip_trailing_punctuation_and_wrapping_when_cleaning() {
        for (markdown, path) in [
            ("see src/a.rs.", "src/a.rs"),
            ("see src/a.rs, ok", "src/a.rs"),
            ("(src/a.rs)", "src/a.rs"),
            ("\"src/a.rs\"", "src/a.rs"),
            ("<src/a.rs>", "src/a.rs"),
            ("is it src/a.rs?", "src/a.rs"),
            ("src/a.rs:", "src/a.rs"),
        ] {
            assert_eq!(only(markdown).path, path, "{markdown}");
        }
    }

    #[test]
    fn should_ignore_a_windows_path_when_it_is_in_code() {
        assert!(paths("`C:\\x\\y.rs` and `C:/x/y.rs`").is_empty());
    }

    #[test]
    fn should_extract_links_when_the_href_is_a_file() {
        let found = refs_in(
            "[a](docs/a.md) [b](https://x.io/b.md) [c](mailto:me@x.io) [d](#top) \
             [e](file:///abs/e%20f.md) [g](g.md#L3) [h](g.md#intro)",
            Mode::File,
        );
        let got: Vec<_> = found
            .iter()
            .map(|r| (r.path.as_str(), r.line, r.tier))
            .collect();
        assert_eq!(
            got,
            [
                ("docs/a.md", None, Tier::Link),
                ("/abs/e f.md", None, Tier::Link),
                ("g.md", Some(3), Tier::Link),
                ("g.md", None, Tier::Link),
            ]
        );
    }

    #[test]
    fn should_extract_code_block_tokens_when_they_look_like_paths() {
        let found = refs_in(
            "```\nerror: src/a.rs:3:9: bad\nopen \"docs/b.md\" or ./c\ncat foo.rs\n```\n",
            Mode::File,
        );
        let got: Vec<_> = found
            .iter()
            .map(|r| (r.path.as_str(), r.line, r.col))
            .collect();
        assert_eq!(
            got,
            [
                ("src/a.rs", Some(3), Some(9)),
                ("docs/b.md", None, None),
                ("./c", None, None)
            ]
        );
        assert!(found.iter().all(|r| r.tier == Tier::CodeBlock));
    }

    #[test]
    fn should_only_extract_the_range_when_one_is_given() {
        let markdown = "First `a/one.rs`.\n\nSecond `b/two.rs`.\n";
        let doc = doc(markdown, Mode::File);
        let second = markdown.find("Second").unwrap();
        let found = extract(&doc, second..second + 3);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "b/two.rs");
        assert_eq!(found[0].at, second);
    }

    #[test]
    fn should_extract_from_lists_tables_quotes_and_headings_when_nested() {
        let markdown = "# Head `h/a.rs`\n\n- item `l/b.rs`\n  - deep `l/c.rs`\n\n> quote `q/d.rs`\n\n| x |\n|---|\n| `t/e.rs` |\n";
        assert_eq!(
            paths(markdown),
            ["h/a.rs", "l/b.rs", "l/c.rs", "q/d.rs", "t/e.rs"]
        );
    }

    #[test]
    fn should_extract_from_question_fields_when_a_prompt_names_a_file() {
        let markdown = "## Questions\n\n1. Rename `src/old.rs`?\n   - keep `src/new.rs`\n";
        assert_eq!(paths(markdown), ["src/old.rs", "src/new.rs"]);
    }

    #[test]
    fn should_order_bases_by_session_cwd_first_when_the_page_is_an_agent_page() {
        let fs = FakeFs::default()
            .dir("/w/proj/sub")
            .dir("/w/proj")
            .dir("/cache")
            .root("/w/proj/sub", "/w/proj");
        let got = bases_for(
            Some(Path::new("/cache/claude-1.md")),
            Some(Path::new("/w/proj/sub")),
            true,
            Some(Path::new("/home/me")),
            &fs,
        );
        assert_eq!(
            got.dirs,
            [
                PathBuf::from("/w/proj/sub"),
                PathBuf::from("/w/proj"),
                PathBuf::from("/cache")
            ]
        );
        assert_eq!(got.repo_root, Some("/w/proj".into()));
        assert_eq!(got.home, Some("/home/me".into()));
    }

    #[test]
    fn should_order_bases_by_page_directory_first_when_the_page_is_a_plain_file() {
        let fs = FakeFs::default()
            .dir("/w/proj/docs")
            .dir("/w/proj")
            .dir("/other")
            .root("/w/proj/docs", "/w/proj");
        let got = bases_for(
            Some(Path::new("/w/proj/docs/a.md")),
            Some(Path::new("/other")),
            false,
            None,
            &fs,
        );
        assert_eq!(
            got.dirs,
            [
                PathBuf::from("/w/proj/docs"),
                PathBuf::from("/w/proj"),
                PathBuf::from("/other")
            ]
        );
        assert_eq!(got.repo_root, Some("/w/proj".into()));
    }

    #[test]
    fn should_skip_a_session_cwd_when_it_no_longer_exists() {
        let fs = FakeFs::default().dir("/cache").file("/cache/x.rs");
        let got = bases_for(
            Some(Path::new("/cache/p.md")),
            Some(Path::new("/gone/proj")),
            true,
            None,
            &fs,
        );
        assert_eq!(got.dirs, [PathBuf::from("/cache")]);
        assert_eq!(got.repo_root, Some("/cache".into()));
        let found = resolve("`x.rs`", &got, &fs);
        assert_eq!(found[0].path, Path::new("/cache/x.rs"));
    }

    #[test]
    fn should_resolve_against_the_session_cwd_when_the_page_lives_elsewhere() {
        let fs = FakeFs::default()
            .dir("/w/proj")
            .dir("/cache")
            .file("/w/proj/src/foo.rs")
            .file("/cache/src/foo.rs");
        let got = bases_for(
            Some(Path::new("/cache/p.md")),
            Some(Path::new("/w/proj")),
            true,
            None,
            &fs,
        );
        let found = resolve("`src/foo.rs`", &got, &fs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, Path::new("/w/proj/src/foo.rs"));
        assert_eq!(found[0].label, "src/foo.rs");
    }

    #[test]
    fn should_merge_mentions_when_the_same_file_is_named_twice() {
        let fs = FakeFs::default().file("/w/a/b.rs");
        let found = resolve("`a/b.rs` then `a/b.rs:3`.", &bases(&["/w"], None), &fs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].mentions, ["a/b.rs", "a/b.rs:3"]);
        assert_eq!(found[0].line, Some(3));
    }

    #[test]
    fn should_resolve_a_path_with_spaces_when_it_is_in_a_code_span() {
        let fs = FakeFs::default().file("/w/my notes.md");
        let found = resolve("`my notes.md`", &bases(&["/w"], None), &fs);
        assert_eq!(found[0].path, Path::new("/w/my notes.md"));
    }

    #[test]
    fn should_expand_home_when_the_path_starts_with_a_tilde() {
        let fs = FakeFs::default().file("/home/me/x.md");
        let found = resolve("`~/x.md`", &bases(&["/w"], None), &fs);
        assert_eq!(found[0].path, Path::new("/home/me/x.md"));
        assert_eq!(found[0].label, "~/x.md");
        let nohome = Bases::default();
        assert!(resolve("`~/x.md`", &nohome, &fs).is_empty());
    }

    #[test]
    fn should_label_an_absolute_hit_with_its_path_when_it_is_outside_home() {
        let fs = FakeFs::default().file("/etc/x.conf");
        let found = resolve("see /etc/x.conf.", &bases(&["/w"], None), &fs);
        assert_eq!(found[0].label, "/etc/x.conf");
    }

    #[test]
    fn should_resolve_when_the_path_has_dot_segments() {
        let fs = FakeFs::default().file("/w/a/b.rs").file("/w/c.rs");
        let found = resolve(
            "`./a/../a/b.rs` and `a/../c.rs`",
            &bases(&["/w"], None),
            &fs,
        );
        let got: Vec<_> = found.iter().map(|t| t.path.clone()).collect();
        assert_eq!(got, [PathBuf::from("/w/a/b.rs"), PathBuf::from("/w/c.rs")]);
    }

    #[test]
    fn should_match_every_tracked_file_when_a_bare_name_is_ambiguous() {
        let fs = FakeFs::default().tracked(
            "/r",
            &["crates/x/src/picker.rs", "picker.rs", "crates/picker.rs"],
        );
        let b = bases(&["/r/docs"], Some("/r"));
        let found = resolve("`picker.rs`", &b, &fs);
        let got: Vec<_> = found.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(
            got,
            ["picker.rs", "crates/picker.rs", "crates/x/src/picker.rs"]
        );
        assert!(resolve("`icker.rs`", &b, &fs).is_empty());
        let found = resolve("`x/src/picker.rs` and `src/picker.rs`", &b, &fs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].mentions.len(), 2);
        assert_eq!(found[0].path, Path::new("/r/crates/x/src/picker.rs"));
    }

    #[test]
    fn should_prefer_a_direct_hit_over_the_repository_search_when_both_exist() {
        let fs = FakeFs::default()
            .tracked("/r", &["a/foo.rs", "foo.rs"])
            .file("/r/docs/foo.rs");
        let found = resolve("`foo.rs`", &bases(&["/r/docs"], Some("/r")), &fs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, Path::new("/r/docs/foo.rs"));
    }

    #[test]
    fn should_ignore_http_links_and_resolve_file_urls_when_resolving_links() {
        let fs = FakeFs::default().file("/abs/x.md");
        let found = resolve(
            "[a](https://e.io/abs/x.md) [b](file:///abs/x.md)",
            &bases(&["/w"], None),
            &fs,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, Path::new("/abs/x.md"));
    }

    #[test]
    fn should_not_match_a_directory_when_the_path_names_one() {
        let fs = FakeFs::default().dir("/w/src").dir("/w/src/inner");
        let b = bases(&["/w"], Some("/w"));
        assert!(resolve("`src` and `src/inner` and `src/`", &b, &fs).is_empty());
    }

    #[test]
    fn should_drop_a_code_block_token_when_nothing_exists_and_keep_it_when_it_does() {
        let markdown = "```\nopen src/a.rs and src/b.rs\n```\n";
        let fs = FakeFs::default().file("/w/src/b.rs");
        let found = resolve(markdown, &bases(&["/w"], None), &fs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, Path::new("/w/src/b.rs"));
    }

    #[test]
    fn should_order_targets_by_tier_then_position_when_mentions_differ() {
        let fs = FakeFs::default()
            .file("/w/p.rs")
            .file("/w/c.rs")
            .file("/w/l.md");
        let markdown = "Prose /w/p.rs first.\n\nThen `c.rs`.\n\n[l](l.md)\n";
        let found = resolve(markdown, &bases(&["/w"], None), &fs);
        let got: Vec<_> = found.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(got, ["l.md", "c.rs", "/w/p.rs"]);
    }

    #[test]
    fn should_give_equal_output_when_resolving_the_same_input_twice() {
        let fs = FakeFs::default().tracked("/r", &["a/x.rs", "b/x.rs"]);
        let b = bases(&["/r"], Some("/r"));
        let markdown = "`x.rs` and `a/x.rs:4` and ~/none and [l](x.rs)";
        assert_eq!(resolve(markdown, &b, &fs), resolve(markdown, &b, &fs));
    }

    #[test]
    fn should_return_nothing_from_real_fs_when_git_is_absent_for_the_directory() {
        let fs = RealFs::default();
        assert_eq!(fs.git_root(Path::new("/nonexistent/limpid-xyz")), None);
        assert!(
            fs.tracked_files(Path::new("/nonexistent/limpid-xyz"))
                .is_empty()
        );
    }
}
