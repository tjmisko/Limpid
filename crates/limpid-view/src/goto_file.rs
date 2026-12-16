//! `gf`: the view side. Finding targets and launching an external opener sit
//! behind small traits so the page can be tested without a disk or a process.

use limpid_core::{
    doc::{Doc, Mode},
    file_refs::{self, RealFs, Target},
    page_meta,
};
use std::{
    ops::Range,
    path::Path,
    process::Stdio,
};

/// What a search of a source range found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// Files that exist, deduplicated and ordered.
    pub targets: Vec<Target>,
    /// The first path-like mention, as written, even when it resolved to
    /// nothing; names the file in the not-found message.
    pub first_mention: Option<String>,
}

/// Maps a source range of a page to the files it names.
pub trait TargetFinder {
    fn find(&self, doc: &Doc, range: Range<usize>, page: Option<&Path>, mode: Mode) -> Found;
}

/// The real thing: `file_refs` on the real filesystem.
pub struct FileRefsFinder;

impl TargetFinder for FileRefsFinder {
    fn find(&self, doc: &Doc, range: Range<usize>, page: Option<&Path>, mode: Mode) -> Found {
        let home = limpid_platform::dirs::home();
        let session_cwd = page.and_then(|page| page_meta::session_cwd(page, home.as_deref()));
        let fs = RealFs::default();
        let bases = file_refs::bases_for(
            page,
            session_cwd.as_deref(),
            mode == Mode::Agent,
            home.as_deref(),
            &fs,
        );
        let refs = file_refs::extract(doc, range);
        let targets = file_refs::resolve_all(&refs, &bases, &fs);
        Found {
            targets,
            first_mention: refs.first().map(|found| found.text.clone()),
        }
    }
}

/// Runs an external command, detached.
pub trait Opener {
    fn open(&self, argv: &[String]) -> Result<(), String>;
}

pub struct SpawnOpener;

impl Opener for SpawnOpener {
    fn open(&self, argv: &[String]) -> Result<(), String> {
        let (program, args) = argv.split_first().ok_or("open_command is empty")?;
        // Not `process::command`: it suppresses the console window on
        // Windows, and the user's open command may be a console program
        // (nvim in a terminal wrapper, say) that must get a window of its own.
        std::process::Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("could not run {program}: {error}"))
    }
}

/// The opener used when `view.open_command` is unset, for `os` (as in
/// `std::env::consts::OS`).
fn default_template(os: &str) -> String {
    let program = limpid_platform::launch::opener(os);
    format!("{program} {{path}}")
}

/// The argv for opening `target`: `template` split on whitespace (no shell),
/// with `{path}`, `{line}` and `{col}` replaced inside each element, so a
/// path with spaces stays one element. Missing line and column are 1.
pub fn expand_command(template: Option<&str>, target: &Target, os: &str) -> Vec<String> {
    let template = template
        .filter(|template| !template.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| default_template(os));
    let path = target.path.to_string_lossy();
    let line = target.line.unwrap_or(1).to_string();
    let col = target.col.unwrap_or(1).to_string();
    template
        .split_whitespace()
        .map(|word| {
            word.replace("{path}", &path)
                .replace("{line}", &line)
                .replace("{col}", &col)
        })
        .collect()
}

/// The picker row for a target: its label, `:line` when it has one, and the
/// mentions that differ from the label.
pub fn row_for(target: &Target) -> crate::picker::ListRow {
    let label = match target.line {
        Some(line) => format!("{}:{line}", target.label),
        None => target.label.clone(),
    };
    let differs = target
        .mentions
        .iter()
        .any(|mention| mention != &target.label);
    crate::picker::ListRow {
        label,
        detail: differs.then(|| target.mentions.join(", ")),
    }
}

pub fn current_os() -> &'static str {
    std::env::consts::OS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn target(path: &str, line: Option<u32>) -> Target {
        Target {
            path: path.into(),
            label: "x".into(),
            line,
            col: None,
            mentions: vec!["x".into()],
        }
    }

    #[test]
    fn should_default_line_and_col_to_one_when_the_target_has_none() {
        let argv = expand_command(
            Some("nvim +{line} {path} {col}"),
            &target("/a/b.rs", None),
            "linux",
        );
        assert_eq!(argv, ["nvim", "+1", "/a/b.rs", "1"]);
        let argv = expand_command(Some("nvim +{line}"), &target("/a/b.rs", Some(42)), "linux");
        assert_eq!(argv, ["nvim", "+42"]);
    }

    #[test]
    fn should_keep_a_path_with_spaces_one_element_when_expanding() {
        let argv = expand_command(Some("ed {path}"), &target("/my dir/a b.rs", None), "linux");
        assert_eq!(argv, ["ed", "/my dir/a b.rs"]);
    }

    #[test]
    fn should_use_the_system_opener_when_no_command_is_set() {
        let t = target("/a/b.rs", None);
        assert_eq!(expand_command(None, &t, "linux"), ["xdg-open", "/a/b.rs"]);
        assert_eq!(expand_command(None, &t, "macos"), ["open", "/a/b.rs"]);
        let windows = target(r"C:\my dir\a b.rs", Some(3));
        assert_eq!(
            expand_command(None, &windows, "windows"),
            ["explorer", r"C:\my dir\a b.rs"]
        );
        assert_eq!(
            expand_command(Some("  "), &t, "linux"),
            ["xdg-open", "/a/b.rs"]
        );
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    /// The whole chain on a real disk: the page's meta file names the session
    /// `cwd`, a subdirectory of a git repository; relative paths resolve
    /// against it, bare names through the repository, and the prompt quote
    /// is ignored.
    #[test]
    fn should_resolve_against_the_session_repository_when_the_page_is_an_agent_page() {
        let root = std::env::temp_dir().join(format!("limpid-gf-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // git reports the repository by its real path, and the macOS
        // temporary directory is behind a symlink.
        let root = limpid_platform::files::canonical(root).unwrap();
        let repo = root.join("repo");
        let sub = repo.join("crates/app");
        std::fs::create_dir_all(sub.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        std::fs::write(sub.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo.join("docs/guide.md"), "# Guide\n").unwrap();
        std::fs::write(repo.join("prompt.md"), "# Prompt\n").unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["add", "."]);
        let cache = root.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let page = cache.join("claude-x.md");
        let markdown = "# Turn 1\n\n> look at `prompt.md`\n\n\
                        Edit `src/main.rs:3` and read `guide.md`.\n";
        std::fs::write(&page, markdown).unwrap();
        std::fs::write(
            page.with_extension("meta.json"),
            serde_json::json!({"title": "T", "cwd": sub}).to_string(),
        )
        .unwrap();
        let doc = limpid_core::doc::parse(
            markdown,
            Mode::Agent,
            &limpid_core::settings::Settings::default(),
        );
        let whole = 0..markdown.len();
        let found = FileRefsFinder.find(&doc, whole, Some(&page), Mode::Agent);
        let paths: Vec<_> = found.targets.iter().map(|t| t.path.clone()).collect();
        assert_eq!(
            paths,
            [sub.join("src/main.rs"), repo.join("docs/guide.md")],
            "{found:?}"
        );
        assert_eq!(found.targets[0].line, Some(3));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn should_show_line_and_differing_mentions_when_building_a_row() {
        let mut t = target("/a/b.rs", Some(7));
        let row = row_for(&t);
        assert_eq!(row.label, "x:7");
        assert_eq!(row.detail, None);
        t.mentions = vec!["x".into(), "./x".into()];
        assert_eq!(row_for(&t).detail.as_deref(), Some("x, ./x"));
    }
}
