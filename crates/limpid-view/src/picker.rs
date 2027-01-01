use crate::{
    nav::{
        ZoomStep,
        command::{self, BufferCommand, Command as Typed, LineEditor},
        complete::{self, Completer, PathBase},
        keymap::KeyInput,
        yank::{Paste, SystemClipboard},
    },
    paint::{Canvas, Rect},
    text::{Fonts, Span, TextBlock, TextStyle},
    theme::{Color, Theme},
    window::{Page, PointerEvent},
};
use limpid_core::{
    delivery_log,
    page_meta::{self, DeliveryState, PageInfo},
    paths::Paths,
    recent,
    transport::{Handoff, Scheme},
};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Duration,
};
use winit::{
    event::{ElementState, KeyEvent, MouseButton},
    keyboard::ModifiersState,
};

pub mod turns;

/// Below this many logical pixels of window width, a list's preview goes
/// under its rows instead of beside them.
const PREVIEW_STACK_WIDTH: f32 = 900.0;
/// The share of the list area the rows take when the preview is beside them.
const PREVIEW_ROWS_SHARE: f32 = 0.38;
const PANEL_MARGIN: f32 = 16.0;
const MAX_RESULTS: usize = 200;
const SCAN_POLL_INTERVAL: Duration = Duration::from_millis(30);
/// Ranks a recent file above others in its [`MatchTier`].
const RECENT_BONUS: i64 = 240;
/// A command only the picker has.
const UNSENT_COMMAND: &str = "unsent";
const SEARCH_LIMIT: usize = 20_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PickerScope {
    #[default]
    RecentFirst,
    All,
    RecentOnly,
}

impl PickerScope {
    pub fn parse(name: &str) -> Result<Self, String> {
        match name {
            "default" | "recent-first" => Ok(Self::RecentFirst),
            "all" => Ok(Self::All),
            "recent" | "recent-only" => Ok(Self::RecentOnly),
            other => Err(format!(
                "unknown picker mode {other:?}; use default, all or recent"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RecentFirst => "default",
            Self::All => "all",
            Self::RecentOnly => "recent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edit {
    None,
    Cursor,
    Text,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct QueryLine {
    text: String,
    cursor: usize,
}

impl QueryLine {
    fn text(&self) -> &str {
        &self.text
    }

    fn cursor(&self) -> usize {
        self.cursor
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn insert(&mut self, typed: &str) -> bool {
        let clean: String = typed
            .chars()
            .filter(|character| !character.is_control())
            .collect();
        if clean.is_empty() {
            return false;
        }
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
        true
    }

    fn paste(&mut self, pasted: &str) -> bool {
        let folded = crate::nav::command::fold_lines(pasted, false);
        self.insert(&folded)
    }

    fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let start = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(at, _)| at);
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
        true
    }

    fn delete(&mut self) -> bool {
        let Some(end) = self.text[self.cursor..]
            .chars()
            .next()
            .map(|character| self.cursor + character.len_utf8())
        else {
            return false;
        };
        self.text.replace_range(self.cursor..end, "");
        true
    }

    fn word_start(&self) -> usize {
        let before = &self.text[..self.cursor];
        let trimmed = before.trim_end_matches(char::is_whitespace).len();
        if trimmed == 0 {
            0
        } else {
            before[..trimmed]
                .rfind(char::is_whitespace)
                .map_or(0, |at| at + 1)
        }
    }

    fn delete_word(&mut self) -> bool {
        let start = self.word_start();
        if start == self.cursor {
            return false;
        }
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
        true
    }

    fn delete_to_start(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.text.replace_range(..self.cursor, "");
        self.cursor = 0;
        true
    }

    fn delete_to_end(&mut self) -> bool {
        if self.cursor == self.text.len() {
            return false;
        }
        self.text.truncate(self.cursor);
        true
    }

    fn left(&mut self) -> bool {
        let Some(start) = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(at, _)| at)
        else {
            return false;
        };
        self.cursor = start;
        true
    }

    fn right(&mut self) -> bool {
        let Some(width) = self.text[self.cursor..].chars().next().map(char::len_utf8) else {
            return false;
        };
        self.cursor += width;
        true
    }

    fn word_left(&mut self) -> bool {
        let start = self.word_start();
        if start == self.cursor {
            return false;
        }
        self.cursor = start;
        true
    }

    fn word_right(&mut self) -> bool {
        let mut at = self.cursor;
        let mut in_word = false;
        for (offset, character) in self.text[self.cursor..].char_indices() {
            if character.is_whitespace() {
                if in_word {
                    at = self.cursor + offset;
                    break;
                }
            } else {
                in_word = true;
                at = self.cursor + offset + character.len_utf8();
            }
        }
        if at == self.cursor {
            return false;
        }
        self.cursor = at;
        true
    }

    fn home(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor = 0;
        true
    }

    fn end(&mut self) -> bool {
        if self.cursor == self.text.len() {
            return false;
        }
        self.cursor = self.text.len();
        true
    }

    fn edit(&mut self, input: &KeyInput) -> Edit {
        let chord = &input.chord;
        if chord.ctrl {
            return match chord.key.as_str() {
                "a" | "home" => cursor_edit(self.home()),
                "e" | "end" => cursor_edit(self.end()),
                "b" => cursor_edit(self.left()),
                "f" => cursor_edit(self.right()),
                "h" | "backspace" => text_edit(self.backspace()),
                "d" | "delete" => text_edit(self.delete()),
                "k" => text_edit(self.delete_to_end()),
                "u" => text_edit(self.delete_to_start()),
                "w" => text_edit(self.delete_word()),
                "left" => cursor_edit(self.word_left()),
                "right" => cursor_edit(self.word_right()),
                _ => Edit::None,
            };
        }
        if chord.alt {
            return match chord.key.as_str() {
                "b" | "left" => cursor_edit(self.word_left()),
                "f" | "right" => cursor_edit(self.word_right()),
                "backspace" => text_edit(self.delete_word()),
                _ => Edit::None,
            };
        }
        match chord.key.as_str() {
            "left" => cursor_edit(self.left()),
            "right" => cursor_edit(self.right()),
            "home" => cursor_edit(self.home()),
            "end" => cursor_edit(self.end()),
            "backspace" => text_edit(self.backspace()),
            "delete" => text_edit(self.delete()),
            _ => {
                if input
                    .text
                    .as_deref()
                    .is_some_and(|typed| self.insert(typed))
                {
                    Edit::Text
                } else {
                    Edit::None
                }
            }
        }
    }
}

fn text_edit(changed: bool) -> Edit {
    if changed { Edit::Text } else { Edit::None }
}

fn cursor_edit(changed: bool) -> Edit {
    if changed { Edit::Cursor } else { Edit::None }
}

/// What a picker finished with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked {
    /// Escape, `q` or `:q`.
    Dismissed,
    /// A file was chosen.
    Path(PathBuf),
    /// A row of a fixed list ([`PickerPage::list`]) was chosen.
    Row(usize),
    /// A buffer command typed on the picker's `:` line, for the window.
    Command(BufferCommand),
}

/// One row of a fixed list: a label on the left, a muted detail on the right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRow {
    pub label: String,
    pub detail: Option<String>,
}

/// What a fixed list shows instead of files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedList {
    pub heading: String,
    pub rows: Vec<ListRow>,
    /// The row selected when the list opens.
    pub selected: usize,
    /// What the count in the search box calls the rows ("buffers").
    pub noun: String,
}

/// What a fixed list can add to [`PickerPage::list`]: its own search, its own
/// rows, and a preview of the selected row. Only the turn picker has one.
pub trait ListPreview {
    /// How well `row` matches `query` (never empty): a score, higher first,
    /// and the matched character positions in the row's label. `None` hides
    /// the row.
    fn score(&self, row: usize, query: &str) -> Option<(i64, Vec<usize>)>;
    /// The selection or the query changed: show `row`, or nothing.
    fn select(&mut self, row: Option<usize>, query: &str);
    /// The row the preview shows.
    fn showing(&self) -> Option<usize>;
    /// `ctrl+d` (positive) and `ctrl+u`: scroll by half a viewport. Returns
    /// whether the preview moved.
    fn scroll(&mut self, half_pages: i32) -> bool;
    /// The picker was zoomed: draw rows and preview at this font size, CSS px.
    fn set_font_size(&mut self, font_size: f32);
    /// Paint the selected row's preview into `rect`, clipped to it.
    fn paint(&mut self, canvas: &mut Canvas, rect: Rect, scale: f32);
    /// Paint `row` into `rect`, which is two text lines high.
    fn paint_row(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        row: usize,
        positions: &[usize],
        selected: bool,
        scale: f32,
    );
}

/// Where the rows and the preview of a list with one go inside `area`: the
/// rows on the left, the preview on the right, or the preview under the rows
/// when the window is narrower than [`PREVIEW_STACK_WIDTH`] logical pixels.
pub fn split_rows_and_preview(area: Rect, window_logical_width: f32, scale: f32) -> (Rect, Rect) {
    let gap = 12.0 * scale;
    if window_logical_width < PREVIEW_STACK_WIDTH {
        let rows_h = ((area.h - gap) * 0.4).max(0.0);
        let rows = Rect::new(area.x, area.y, area.w, rows_h);
        let preview = Rect::new(
            area.x,
            area.y + rows_h + gap,
            area.w,
            (area.h - rows_h - gap).max(0.0),
        );
        return (rows, preview);
    }
    let rows_w = ((area.w - gap) * PREVIEW_ROWS_SHARE).max(0.0);
    let rows = Rect::new(area.x, area.y, rows_w, area.h);
    let preview = Rect::new(
        area.x + rows_w + gap,
        area.y,
        (area.w - rows_w - gap).max(0.0),
        area.h,
    );
    (rows, preview)
}

#[derive(Debug, Clone, PartialEq)]
struct Entry {
    path: PathBuf,
    /// The row of a fixed list this entry shows.
    row: Option<usize>,
    label: String,
    recent: bool,
    /// Match positions in the searchable text: the label, plus the project for
    /// an agent page (see `searchable`).
    positions: Vec<usize>,
    /// Set for an agent page, whose label is its title.
    info: Option<PageInfo>,
}

impl Entry {
    fn rank(&self, query: &str) -> Option<((MatchTier, i64), Vec<usize>)> {
        let is_path = self.info.is_none();
        rank(query, &self.label, self.info.as_ref(), is_path)
    }
}

/// The text a query is matched against: an agent page matches on its title
/// and its project.
fn searchable(label: &str, info: Option<&PageInfo>) -> String {
    match info.and_then(|info| info.project.as_deref()) {
        Some(project) => format!("{label}  {project}"),
        None => label.to_owned(),
    }
}

/// Split `text` into runs of matched and unmatched characters.
fn runs(text: &str, marked: &BTreeSet<usize>) -> Vec<(String, bool)> {
    let mut runs: Vec<(String, bool)> = Vec::new();
    for (at, character) in text.chars().enumerate() {
        let matched = marked.contains(&at);
        match runs.last_mut() {
            Some((run, state)) if *state == matched => run.push(character),
            _ => runs.push((character.to_string(), matched)),
        }
    }
    runs
}

pub fn fuzzy_score(query: &str, candidate: &str) -> Option<(i64, Vec<usize>)> {
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let wanted: Vec<char> = query.chars().map(fold).collect();
    let text: Vec<char> = candidate.chars().collect();
    let folded: Vec<char> = text.iter().copied().map(fold).collect();
    let mut positions = Vec::with_capacity(wanted.len());
    let mut at = 0;
    for want in wanted {
        let offset = folded.get(at..)?.iter().position(|found| *found == want)?;
        let found = at + offset;
        positions.push(found);
        at = found + 1;
    }
    Some((score_positions(&text, &positions), positions))
}

/// How good a match at `positions` of `text` is: runs and word boundaries
/// score, gaps and long texts cost.
fn score_positions(text: &[char], positions: &[usize]) -> i64 {
    let mut score = 0i64;
    let mut previous = None;
    for (order, &position) in positions.iter().enumerate() {
        score += 12;
        if let Some(previous) = previous {
            let gap = position.saturating_sub(previous + 1);
            if gap == 0 {
                score += 18;
            } else {
                score -= gap.min(30) as i64;
            }
        }
        let boundary = position == 0
            || text
                .get(position - 1)
                .is_none_or(|previous| !previous.is_alphanumeric());
        if boundary {
            score += 24;
        }
        if order == positions.len() - 1
            && text
                .get(position + 1)
                .is_none_or(|next| !next.is_alphanumeric())
        {
            score += 8;
        }
        previous = Some(position);
    }
    score - text.len() as i64 / 8
}

/// How closely a query matches a row, loosest first. A closer tier always
/// ranks above a looser one; scores and recency only order rows within one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MatchTier {
    /// The query's characters appear in order, with gaps.
    Scattered,
    /// The query appears whole in the directory or the project.
    Text,
    /// The query appears whole in the title or the file name.
    Title,
    /// The query is the title, the path, or the file name with or without its
    /// extension.
    Exact,
}

/// The best whole occurrence of `query` in `text[from..]`, as a score and its
/// positions in `text`.
fn whole_match(query: &str, text: &str, from: usize) -> Option<(i64, Vec<usize>)> {
    let wanted: Vec<char> = query.chars().map(fold).collect();
    if wanted.is_empty() {
        return None;
    }
    let text: Vec<char> = text.chars().collect();
    let folded: Vec<char> = text.iter().copied().map(fold).collect();
    let mut best: Option<(i64, usize)> = None;
    for (offset, window) in folded.get(from..)?.windows(wanted.len()).enumerate() {
        if window != wanted {
            continue;
        }
        let start = from + offset;
        let positions: Vec<usize> = (start..start + wanted.len()).collect();
        let score = score_positions(&text, &positions);
        if best.is_none_or(|(known, _)| score > known) {
            best = Some((score, start));
        }
    }
    best.map(|(score, start)| (score, (start..start + wanted.len()).collect()))
}

/// Rank a row against a non-empty query. `is_path` says the label is a path,
/// whose title is its last component; otherwise the label is the title.
fn rank(
    query: &str,
    label: &str,
    info: Option<&PageInfo>,
    is_path: bool,
) -> Option<((MatchTier, i64), Vec<usize>)> {
    let text = searchable(label, info);
    let title_start = if is_path {
        label
            .chars()
            .enumerate()
            .filter(|(_, character)| std::path::is_separator(*character))
            .last()
            .map_or(0, |(at, _)| at + 1)
    } else {
        0
    };
    let same = |other: &str| query.chars().map(fold).eq(other.chars().map(fold));
    let name =
        |part: Option<&std::ffi::OsStr>| part.is_some_and(|part| same(&part.to_string_lossy()));
    let path = Path::new(label);
    let exact = same(label) || (is_path && (name(path.file_name()) || name(path.file_stem())));
    // The title's own text: a hit that starts in it but runs into the project
    // is not a title hit.
    if let Some((score, positions)) = whole_match(query, label, title_start) {
        let tier = if exact {
            MatchTier::Exact
        } else {
            MatchTier::Title
        };
        return Some(((tier, score), positions));
    }
    let loose = whole_match(query, &text, 0)
        .map(|(score, positions)| (MatchTier::Text, score, positions))
        .or_else(|| {
            let (score, positions) = fuzzy_score(query, &text)?;
            Some((MatchTier::Scattered, score, positions))
        });
    if exact {
        let (score, positions) =
            loose.map_or((0, Vec::new()), |(_, score, positions)| (score, positions));
        return Some(((MatchTier::Exact, score), positions));
    }
    let (tier, score, positions) = loose?;
    Some(((tier, score), positions))
}

fn fold(character: char) -> char {
    character.to_lowercase().next().unwrap_or(character)
}

fn relative_label(path: &Path, root: &Path, home: Option<&Path>) -> String {
    let under_root = path
        .strip_prefix(root)
        .ok()
        .filter(|path| !path.as_os_str().is_empty());
    let under_home = home.and_then(|home| {
        path.strip_prefix(home)
            .ok()
            .filter(|path| !path.as_os_str().is_empty())
    });
    match (under_root, under_home) {
        (Some(relative), _) => relative.display().to_string(),
        (None, Some(relative)) => format!("~/{}", relative.display()),
        (None, None) => path.display().to_string(),
    }
}

fn fit(label: &str, max_chars: usize) -> String {
    let count = label.chars().count();
    if count <= max_chars || max_chars < 2 {
        return label.to_owned();
    }
    let tail: String = label
        .chars()
        .skip(count - (max_chars - 1))
        .collect::<String>();
    format!("…{tail}")
}

fn spawn_scan(root: PathBuf) -> Receiver<Vec<PathBuf>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(capture_files(root));
    });
    receiver
}

fn capture_files(root: PathBuf) -> Vec<PathBuf> {
    let files = capture_with_rg(&root).unwrap_or_else(|| walk_files(&root));
    let mut files: Vec<PathBuf> = files
        .into_iter()
        .filter(|path| recent::is_openable(path) && path.is_file())
        .take(SEARCH_LIMIT)
        .collect();
    files.sort();
    files.dedup();
    files
}

fn capture_with_rg(root: &Path) -> Option<Vec<PathBuf>> {
    let mut command = limpid_platform::process::command("rg");
    command
        .arg("--files")
        .arg("--null")
        .arg("--hidden")
        .arg("--glob")
        .arg("!.git")
        .arg("--iglob")
        .arg("*.md")
        .arg("--iglob")
        .arg("*.markdown")
        .arg("--iglob")
        .arg("*.mdown")
        .arg("--iglob")
        .arg("*.mkdn")
        .current_dir(root);
    let output = command.output().ok()?;
    if !output.status.success() && output.status.code() != Some(1) {
        return None;
    }
    Some(
        output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
            .map(|name| root.join(String::from_utf8_lossy(name).as_ref()))
            .collect(),
    )
}

fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    walk(root, &mut files, 0);
    files
}

fn shaped(
    fonts: &mut Fonts,
    theme: &Theme,
    size: f32,
    line: f32,
    text: &str,
    color: Color,
) -> TextBlock {
    let mut block = TextBlock::new(fonts, size, line);
    block.set_text(fonts, text, TextStyle::mono(color), &theme.families);
    block.set_width(fonts, None);
    block
}

fn extent(block: &TextBlock) -> f32 {
    block
        .glyphs()
        .map(|glyph| glyph.x + glyph.width)
        .fold(0.0, f32::max)
}

/// Completion for a picker of its own, whose paths start where it searches.
fn completer_for(root: &Path) -> Completer {
    let mut completer = Completer::default().with_extra_names(&[UNSENT_COMMAND]);
    completer.set_base(PathBase::new(root, None));
    completer
}

/// The directories of the user running the viewer.
fn platform_paths() -> Paths {
    Paths {
        home: limpid_platform::dirs::home(),
        config: limpid_platform::dirs::config(),
        cache: limpid_platform::dirs::cache(),
        data: limpid_platform::dirs::data(),
    }
}

/// Title, project, session and delivery state of the agent pages among
/// `pages`, with the cutoff `limpid-core unsent` applies.
fn page_infos(pages: &[PathBuf], paths: &Paths) -> HashMap<PathBuf, PageInfo> {
    let since = page_meta::delivery_cutoff(paths);
    pages
        .iter()
        .filter_map(|path| {
            let info = page_meta::page_info_since(path, paths.home.as_deref(), since)?;
            Some((path.clone(), info))
        })
        .collect()
}

/// What `limpid-core unsent` (without `--all`) lists, read from the cache.
fn unsent_pages(paths: &Paths) -> Result<Vec<delivery_log::UnsentPage>, String> {
    let cache = paths
        .cache_dir()
        .ok_or("a cache directory is required to find unsent feedback")?;
    let since = page_meta::delivery_cutoff(paths);
    match delivery_log::unsent_pages(&cache, since) {
        Ok(pages) => Ok(pages),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("{}: {error}", cache.display())),
    }
}

/// How a delivery mark is coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MarkTone {
    Accent,
    Error,
    Muted,
}

/// The mark beside an agent page's title: `unsent`, `failed`, or `sent 4m ago`
/// counted back from `now` (Unix seconds). Nothing for a page without
/// feedback.
fn delivery_mark(delivery: Option<&DeliveryState>, now: i64) -> Option<(String, MarkTone)> {
    match delivery? {
        DeliveryState::Unsent => Some(("unsent".into(), MarkTone::Accent)),
        DeliveryState::Failed { .. } => Some(("failed".into(), MarkTone::Error)),
        DeliveryState::Sent { at: None } => Some(("sent".into(), MarkTone::Muted)),
        DeliveryState::Sent { at: Some(at) } => {
            let at = at
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs() as i64);
            Some((
                format!("sent {}", turns::relative_time(at, now)),
                MarkTone::Muted,
            ))
        }
    }
}

/// A muted red for errors, readable on either scheme's surface: the values
/// the status bar's error notices use (`nav/status.rs`).
fn error_color(theme: &Theme) -> Color {
    match theme.scheme {
        Scheme::Dark => Color::rgb(0xd9, 0x8a, 0x8a),
        Scheme::Light => Color::rgb(0xa8, 0x44, 0x42),
    }
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>, depth: usize) {
    if files.len() >= SEARCH_LIMIT || depth > 16 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if files.len() >= SEARCH_LIMIT {
            return;
        }
        let path = entry.path();
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        if path.is_dir() {
            walk(&path, files, depth + 1);
        } else if recent::is_openable(&path) {
            files.push(path);
        }
    }
}

/// Why an HTML file cannot be opened.
pub const PLAIN_HTML: &str = "Limpid reads Markdown; open HTML files in a browser";

/// What opening `path` in this window takes: the handoff `limpid <path>` would
/// send. An HTML file is an error: there is no Markdown to show.
pub fn handoff_for(path: &Path, scheme: Scheme) -> Result<Handoff, String> {
    let is_html = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
        });
    let describe = |error: std::io::Error, path: &Path| format!("{}: {error}", path.display());
    if is_html {
        return Err(format!("{}: {PLAIN_HTML}", path.display()));
    }
    if page_meta::is_agent_page(path) {
        // Replies and comments are kept beside it.
        return limpid_platform::files::canonical(path)
            .map(|markdown| Handoff {
                path: markdown,
                theme: scheme,
                source: None,
                source_hash: None,
                source_backed: false,
                args: Vec::new(),
                cwd: None,
            })
            .map_err(|error| describe(error, path));
    }
    // A file is its own source: replies and comments are written into it.
    let opened = std::fs::read(path)
        .and_then(|bytes| Ok((bytes, limpid_platform::files::canonical(path)?)))
        .map(|(bytes, canonical)| Handoff {
            path: canonical.clone(),
            theme: scheme,
            source: Some(canonical),
            source_hash: Some(limpid_core::replies::source_hash(&bytes)),
            source_backed: true,
            args: Vec::new(),
            cwd: None,
        });
    opened.map_err(|error| describe(error, path))
}

/// A `done` that only cares about a chosen file.
fn path_only(mut done: Box<dyn FnMut(Option<PathBuf>)>) -> Box<dyn FnMut(Picked)> {
    Box::new(move |picked| match picked {
        Picked::Path(path) => done(Some(path)),
        _ => done(None),
    })
}

/// The row for an unsent page whose meta has no title: the name `unsent`
/// gives it, and its delivery state from the attempt it records.
fn untitled_unsent_info(page: &delivery_log::UnsentPage) -> PageInfo {
    let failed = page
        .last_delivery
        .as_ref()
        .filter(|last| last.via == limpid_core::replies::DeliveryVia::None);
    let delivery = match failed {
        Some(last) => DeliveryState::Failed {
            error: last.error.clone(),
        },
        None => DeliveryState::Unsent,
    };
    PageInfo {
        title: page.title.clone(),
        session: page.session_id.clone(),
        delivery: Some(delivery),
        ..PageInfo::default()
    }
}

pub struct PickerPage {
    root: PathBuf,
    home: Option<PathBuf>,
    theme: Theme,
    fonts: Rc<RefCell<Fonts>>,
    scope: PickerScope,
    query: QueryLine,
    recent: Vec<PathBuf>,
    /// Title, project and session of the recent agent pages.
    infos: HashMap<PathBuf, PageInfo>,
    files: Vec<PathBuf>,
    files_rx: Option<Receiver<Vec<PathBuf>>>,
    entries: Vec<Entry>,
    selected: usize,
    scroll: usize,
    rows: Vec<(Rect, usize)>,
    pointer: Option<(f32, f32)>,
    hover: Option<usize>,
    modifiers: ModifiersState,
    done: Box<dyn FnMut(Picked)>,
    finished: bool,
    /// Set for `:ls` and the other lists that are not files.
    fixed: Option<FixedList>,
    mode: PickerMode,
    /// The `:` line while `mode` is `Command`.
    line: LineEditor,
    /// Tab on the `:` line.
    completer: Completer,
    /// A message for the status slot, cleared by the next key.
    notice: Option<String>,
    /// Painted over a document that stays visible, dimmed, behind the panel.
    overlay: bool,
    /// Set for the turn list: its search, rows and preview.
    preview: Option<Box<dyn ListPreview>>,
    /// The row `ctrl+enter` chose to open aside, for the page that owns the
    /// picker to take; the picker stays open.
    aside: Option<usize>,
    /// Where recents, the cache and the delivery cutoff are read from.
    paths: Paths,
    /// Set by `:unsent`: the agent pages with undelivered feedback, listed
    /// instead of recents.
    unsent: Option<Vec<PathBuf>>,
    /// The zoom the picker's text is drawn at, and the font size it scales.
    zoom: f32,
    base_font_size: f32,
}

/// Where keys go. Escape leaves `Search` for `Normal`, as in the page view,
/// and `:` there opens the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerMode {
    Search,
    Normal,
    Command,
}

impl PickerPage {
    pub fn new(
        root: PathBuf,
        scope: PickerScope,
        theme: Theme,
        fonts: Rc<RefCell<Fonts>>,
        done: Box<dyn FnMut(Option<PathBuf>)>,
    ) -> Self {
        Self::with_outcome(root, scope, theme, fonts, path_only(done))
    }

    /// [`PickerPage::new`] reporting everything it can finish with.
    pub fn with_outcome(
        root: PathBuf,
        scope: PickerScope,
        theme: Theme,
        fonts: Rc<RefCell<Fonts>>,
        done: Box<dyn FnMut(Picked)>,
    ) -> Self {
        let paths = platform_paths();
        let recent = recent::load(&paths);
        let infos = page_infos(&recent, &paths);
        let files_rx = (scope != PickerScope::RecentOnly).then(|| spawn_scan(root.clone()));
        let home = paths.home.clone();
        let completer = completer_for(&root);
        let mut picker = Self {
            root,
            home,
            theme,
            fonts,
            scope,
            query: QueryLine::default(),
            recent,
            infos,
            files: Vec::new(),
            files_rx,
            entries: Vec::new(),
            selected: 0,
            scroll: 0,
            rows: Vec::new(),
            pointer: None,
            hover: None,
            modifiers: ModifiersState::empty(),
            done,
            finished: false,
            fixed: None,
            mode: PickerMode::Search,
            line: LineEditor::default(),
            completer,
            notice: None,
            overlay: false,
            preview: None,
            aside: None,
            paths,
            unsent: None,
            zoom: 1.0,
            base_font_size: 0.0,
        };
        picker.base_font_size = picker.theme.font_size;
        picker.rebuild();
        picker
    }

    /// A list of rows that are not files (`:ls`), drawn over the page. It
    /// searches and moves like the file picker; choosing a row reports its
    /// index.
    /// `root` is where `:open` typed on the list searches.
    pub fn list(
        list: FixedList,
        root: PathBuf,
        theme: Theme,
        fonts: Rc<RefCell<Fonts>>,
        done: Box<dyn FnMut(Picked)>,
    ) -> Self {
        let selected = list.selected;
        let completer = completer_for(&root);
        let mut picker = Self {
            root,
            home: None,
            theme,
            fonts,
            scope: PickerScope::RecentOnly,
            query: QueryLine::default(),
            recent: Vec::new(),
            infos: HashMap::new(),
            files: Vec::new(),
            files_rx: None,
            entries: Vec::new(),
            selected: 0,
            scroll: 0,
            rows: Vec::new(),
            pointer: None,
            hover: None,
            modifiers: ModifiersState::empty(),
            done,
            finished: false,
            fixed: Some(list),
            // A short list is walked with j and k; `/` or `i` searches it.
            mode: PickerMode::Normal,
            line: LineEditor::default(),
            completer,
            notice: None,
            overlay: true,
            preview: None,
            aside: None,
            paths: platform_paths(),
            unsent: None,
            zoom: 1.0,
            base_font_size: 0.0,
        };
        picker.base_font_size = picker.theme.font_size;
        picker.rebuild();
        picker.jump_to(selected);
        picker
    }

    /// Give a fixed list its own search, rows and preview.
    pub fn with_preview(mut self, preview: Box<dyn ListPreview>) -> Self {
        let selected = self.fixed.as_ref().map_or(0, |list| list.selected);
        self.preview = Some(preview);
        self.rebuild();
        self.jump_to(selected);
        self.sync_preview();
        self
    }

    /// The row `ctrl+enter` chose since the last call.
    pub fn take_aside(&mut self) -> Option<usize> {
        self.aside.take()
    }

    /// Take keys again after finishing, as when what was chosen could not be
    /// opened and the picker stays to say why.
    pub fn resume(&mut self) {
        self.finished = false;
    }

    /// Tell the preview which row is selected now.
    fn sync_preview(&mut self) {
        let row = self.entries.get(self.selected).and_then(|entry| entry.row);
        let query = self.query.text().trim().to_owned();
        if let Some(preview) = self.preview.as_mut() {
            preview.select(row, &query);
        }
    }

    /// `ctrl+enter` on a list with a preview: report the row, stay open.
    fn open_aside(&mut self) -> bool {
        if self.preview.is_none() || self.finished {
            return false;
        }
        let Some(row) = self.entries.get(self.selected).and_then(|entry| entry.row) else {
            return false;
        };
        self.aside = Some(row);
        true
    }

    fn scroll_preview(&mut self, half_pages: i32) -> bool {
        self.preview
            .as_mut()
            .is_some_and(|preview| preview.scroll(half_pages))
    }

    /// A picker drawn over the page it was opened from rather than in a
    /// window of its own.
    pub fn overlay(
        root: PathBuf,
        scope: PickerScope,
        theme: Theme,
        fonts: Rc<RefCell<Fonts>>,
        done: Box<dyn FnMut(Picked)>,
    ) -> Self {
        let mut picker = Self::with_outcome(root, scope, theme, fonts, done);
        picker.overlay = true;
        picker
    }

    #[cfg(test)]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Show `text` in the status slot until the next key, as for a message
    /// from the window the picker is drawn in.
    pub fn set_notice(&mut self, text: impl Into<String>) {
        self.notice = Some(text.into());
    }

    /// `:open` and `:recent`: change what the picker lists, then go back to
    /// searching it.
    fn switch_scope(&mut self, scope: PickerScope) {
        self.mode = PickerMode::Search;
        if self.fixed.take().is_some() {
            self.scope = scope;
            self.load_recent();
            if scope != PickerScope::RecentOnly {
                self.files_rx = Some(spawn_scan(self.root.clone()));
            }
            self.rebuild();
            return;
        }
        if self.scope == scope {
            return;
        }
        self.scope = scope;
        if scope != PickerScope::RecentOnly && self.files.is_empty() && self.files_rx.is_none() {
            self.files_rx = Some(spawn_scan(self.root.clone()));
        }
        self.rebuild();
    }

    /// `:unsent`: list the agent pages whose feedback never reached an agent,
    /// read from the cache rather than recents. The list is short, so it is
    /// walked with j and k, as `:ls` is; escape goes back to the normal list.
    fn show_unsent(&mut self) {
        let pages = match unsent_pages(&self.paths) {
            Ok(pages) => pages,
            Err(error) => {
                self.notice = Some(error);
                return;
            }
        };
        if self.fixed.take().is_some() {
            // Leaving the unsent list then shows recents, not the old list.
            self.preview = None;
            self.load_recent();
        }
        let since = page_meta::delivery_cutoff(&self.paths);
        let home = self.paths.home.clone();
        for page in &pages {
            let info = page_meta::page_info_since(&page.page, home.as_deref(), since)
                .unwrap_or_else(|| untitled_unsent_info(page));
            self.infos.insert(page.page.clone(), info);
        }
        self.unsent = Some(pages.into_iter().map(|page| page.page).collect());
        self.query = QueryLine::default();
        self.mode = PickerMode::Normal;
        self.rebuild();
    }

    /// Escape, or backspace on an empty query, on the unsent list: back to
    /// the normal list.
    fn leave_unsent(&mut self) -> bool {
        if self.unsent.take().is_none() {
            return false;
        }
        self.query = QueryLine::default();
        self.rebuild();
        true
    }

    fn jump_to(&mut self, index: usize) -> bool {
        let Some(last) = self.entries.len().checked_sub(1) else {
            return false;
        };
        let index = index.min(last);
        if index == self.selected {
            return false;
        }
        self.selected = index;
        self.sync_preview();
        true
    }

    /// Where the paths on the `:` line start, when that is not where the
    /// picker searches.
    pub fn set_path_base(&mut self, base: PathBase) {
        self.completer.set_base(base);
    }

    #[cfg(test)]
    pub fn path_base(&self) -> &PathBase {
        self.completer.base()
    }

    fn run_command(&mut self) -> bool {
        let command = command::parse(self.line.text());
        self.line.clear();
        self.completer.reset();
        self.mode = PickerMode::Normal;
        match command {
            Typed::Empty => {}
            Typed::Quit | Typed::QuitForce | Typed::WriteQuit { .. } => {
                return self.cancel();
            }
            Typed::Open => self.switch_scope(PickerScope::All),
            Typed::Recent => self.switch_scope(PickerScope::RecentOnly),
            Typed::Buffer(command) => {
                if !self.finished {
                    self.finished = true;
                    (self.done)(Picked::Command(command));
                }
                return false;
            }
            Typed::Write
            | Typed::Export
            | Typed::Copy
            | Typed::Feedback
            | Typed::Help
            | Typed::Shell(_) => {
                self.notice = Some("Not available in the picker".into());
            }
            // Only the picker knows `:unsent`, so it arrives unparsed.
            Typed::Unknown(name) if name == UNSENT_COMMAND => self.show_unsent(),
            Typed::Unknown(name) => {
                self.notice = Some(format!("Not a command: {name}"));
            }
        }
        true
    }

    fn command_key(&mut self, input: &KeyInput) -> bool {
        let chord = &input.chord;
        if chord.key == "tab" && !chord.ctrl && !chord.alt {
            self.completer.tab(&mut self.line, chord.shift);
            return true;
        }
        let handled = self.edit_command(input);
        if self.mode != PickerMode::Command {
            self.completer.reset();
        }
        self.completer.line_changed(self.line.text());
        handled
    }

    fn edit_command(&mut self, input: &KeyInput) -> bool {
        let chord = &input.chord;
        if chord.ctrl {
            match chord.key.as_str() {
                "c" | "q" => return self.cancel(),
                "v" if !chord.alt => {
                    let Ok(text) = SystemClipboard.paste() else {
                        return false;
                    };
                    self.line.paste(&text, false);
                }
                _ => return self.line.edit(chord),
            }
            return true;
        }
        if chord.alt {
            return self.line.edit(chord);
        }
        match chord.key.as_str() {
            "escape" => {
                self.line.clear();
                self.mode = PickerMode::Normal;
            }
            "enter" => return self.run_command(),
            "backspace" => {
                if !self.line.backspace() {
                    self.mode = PickerMode::Normal;
                }
            }
            _ if self.line.edit(chord) => {}
            _ => match &input.text {
                Some(text) if !chord.alt => self.completer.insert(&mut self.line, text),
                _ => return false,
            },
        }
        true
    }

    /// `+`, `-` and `0` zoom in normal mode; searching types them, so there
    /// zoom takes `ctrl`. `=` zooms in like `+`, as on the page.
    fn zoom_step_for(&self, input: &KeyInput) -> Option<ZoomStep> {
        let chord = &input.chord;
        if chord.alt || (self.mode == PickerMode::Command) {
            return None;
        }
        if !chord.ctrl && self.mode != PickerMode::Normal {
            return None;
        }
        match chord.key.as_str() {
            "+" | "=" => Some(ZoomStep::In),
            "-" => Some(ZoomStep::Out),
            "0" => Some(ZoomStep::Reset),
            _ => None,
        }
    }

    fn zoom_by(&mut self, step: ZoomStep) {
        let zoom = match step {
            ZoomStep::In => self.zoom + 0.1,
            ZoomStep::Out => self.zoom - 0.1,
            ZoomStep::Reset => 1.0,
        };
        self.zoom =
            ((zoom.clamp(limpid_core::zoom::MIN, limpid_core::zoom::MAX)) * 100.0).round() / 100.0;
        self.theme.font_size = self.base_font_size * self.zoom;
        if let Some(preview) = self.preview.as_mut() {
            preview.set_font_size(self.theme.font_size);
        }
        self.notice = Some(format!("Zoom {}%", (self.zoom * 100.0).round()));
    }

    fn normal_key(&mut self, input: &KeyInput) -> bool {
        let chord = &input.chord;
        if chord.ctrl {
            return match chord.key.as_str() {
                "n" => self.move_by(1),
                "p" => self.move_by(-1),
                "c" | "q" => self.cancel(),
                "d" => self.scroll_preview(1),
                "u" => self.scroll_preview(-1),
                "enter" => self.open_aside(),
                _ => false,
            };
        }
        match chord.key.as_str() {
            // A list with a preview fills its window: escape closes it.
            "escape" if self.preview.is_some() => self.cancel(),
            "escape" if self.unsent.is_some() => self.leave_unsent(),
            "j" | "down" => self.move_by(1),
            "k" | "up" => self.move_by(-1),
            "g" if chord.shift => self.jump_to(usize::MAX),
            "g" => self.jump_to(0),
            "enter" => self.choose(),
            "q" => self.cancel(),
            "i" | "a" | "/" => {
                self.mode = PickerMode::Search;
                true
            }
            ":" => {
                self.line.clear();
                self.mode = PickerMode::Command;
                true
            }
            _ => false,
        }
    }

    fn search_key(&mut self, input: &KeyInput) -> bool {
        let chord = &input.chord;
        if chord.ctrl {
            match chord.key.as_str() {
                "n" => return self.move_by(1),
                "p" => return self.move_by(-1),
                "c" | "q" => return self.cancel(),
                "enter" => return self.open_aside(),
                "d" if self.preview.is_some() => return self.scroll_preview(1),
                "u" if self.preview.is_some() => return self.scroll_preview(-1),
                "v" if !chord.alt => {
                    let mut paste = SystemClipboard;
                    let Ok(text) = paste.paste() else {
                        return false;
                    };
                    if !self.query.paste(&text) {
                        return false;
                    }
                    self.rebuild();
                    return true;
                }
                _ => {}
            }
        }
        let unsent_and_empty = self.unsent.is_some() && self.query.is_empty() && !chord.ctrl;
        match chord.key.as_str() {
            "escape" => {
                self.mode = PickerMode::Normal;
                true
            }
            "backspace" if unsent_and_empty => self.leave_unsent(),
            "enter" => self.choose(),
            "up" => self.move_by(-1),
            "down" => self.move_by(1),
            "tab" if chord.shift => self.move_by(-1),
            "tab" => self.move_by(1),
            _ => match self.query.edit(input) {
                Edit::Text => {
                    self.rebuild();
                    true
                }
                Edit::Cursor => true,
                Edit::None => false,
            },
        }
    }

    fn label(&self, path: &Path) -> String {
        relative_label(path, &self.root, self.home.as_deref())
    }

    /// The row label for `path`: an agent page's title, else its path.
    fn describe(&self, path: &Path) -> (String, Option<PageInfo>) {
        match self.infos.get(path) {
            Some(info) => (info.title.clone(), Some(info.clone())),
            None => (self.label(path), None),
        }
    }

    fn entry(&self, path: &Path, recent: bool) -> Entry {
        let (label, info) = self.describe(path);
        Entry {
            path: path.to_path_buf(),
            row: None,
            label,
            recent,
            positions: Vec::new(),
            info,
        }
    }

    fn rebuild(&mut self) {
        if self.fixed.is_some() {
            return self.rebuild_fixed();
        }
        if self.unsent.is_some() {
            return self.rebuild_unsent();
        }
        let query = self.query.text().trim();
        let mut entries = Vec::new();
        if query.is_empty() {
            let files = match self.scope {
                PickerScope::RecentFirst if self.recent.is_empty() => true,
                PickerScope::RecentFirst => false,
                PickerScope::All => true,
                PickerScope::RecentOnly => false,
            };
            if files {
                entries.extend(
                    self.files
                        .iter()
                        .take(MAX_RESULTS)
                        .map(|path| self.entry(path, false)),
                );
            } else {
                entries.extend(self.recent.iter().map(|path| self.entry(path, true)));
            }
        } else {
            let mut scored = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            // `:open` searches the working directory: a recent file elsewhere
            // is not under it.
            let recent = self
                .recent
                .iter()
                .filter(|path| self.scope != PickerScope::All || path.starts_with(&self.root))
                .map(|path| (path, true));
            let files = self
                .files
                .iter()
                .filter(|_| self.scope != PickerScope::RecentOnly)
                .map(|path| (path, false));
            for (path, is_recent) in recent.chain(files) {
                if !seen.insert(path.clone()) {
                    continue;
                }
                let mut entry = self.entry(path, is_recent);
                let Some(((tier, mut score), positions)) = entry.rank(query) else {
                    continue;
                };
                if is_recent {
                    score += RECENT_BONUS;
                }
                entry.positions = positions;
                scored.push(((tier, score), entry));
            }
            scored.sort_by(|left, right| {
                right
                    .0
                    .cmp(&left.0)
                    .then_with(|| left.1.label.cmp(&right.1.label))
            });
            entries.extend(scored.into_iter().take(MAX_RESULTS).map(|(_, entry)| entry));
        }
        self.entries = entries;
        self.selected = 0;
        self.scroll = 0;
        self.hover = None;
        self.rows.clear();
    }

    /// The unsent pages that match the query: newest feedback first, or best
    /// match first while searching.
    fn rebuild_unsent(&mut self) {
        let Some(pages) = &self.unsent else {
            return;
        };
        let query = self.query.text().trim();
        let mut scored: Vec<(Option<(MatchTier, i64)>, Entry)> = pages
            .iter()
            .filter_map(|path| {
                let mut entry = self.entry(path, false);
                if query.is_empty() {
                    return Some((None, entry));
                }
                let (score, positions) = entry.rank(query)?;
                entry.positions = positions;
                Some((Some(score), entry))
            })
            .collect();
        // Stable: equal scores keep the newest feedback first.
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        self.entries = scored.into_iter().map(|(_, entry)| entry).collect();
        self.selected = 0;
        self.scroll = 0;
        self.hover = None;
        self.rows.clear();
    }

    /// The rows of a fixed list that match the query: closest [`MatchTier`]
    /// first, and in their own order within one.
    fn rebuild_fixed(&mut self) {
        let Some(list) = &self.fixed else {
            return;
        };
        let query = self.query.text().trim();
        if let Some(preview) = self.preview.as_ref()
            && !query.is_empty()
        {
            let mut scored: Vec<(i64, Entry)> = list
                .rows
                .iter()
                .enumerate()
                .filter_map(|(at, row)| {
                    let (score, positions) = preview.score(at, query)?;
                    Some((
                        score,
                        Entry {
                            path: PathBuf::new(),
                            row: Some(at),
                            label: row.label.clone(),
                            recent: false,
                            positions,
                            info: None,
                        },
                    ))
                })
                .collect();
            scored.sort_by(|left, right| right.0.cmp(&left.0).then(left.1.row.cmp(&right.1.row)));
            self.entries = scored.into_iter().map(|(_, entry)| entry).collect();
            self.selected = 0;
            self.scroll = 0;
            self.hover = None;
            self.rows.clear();
            self.sync_preview();
            return;
        }
        let mut ranked: Vec<(Option<MatchTier>, Entry)> = list
            .rows
            .iter()
            .enumerate()
            .filter_map(|(at, row)| {
                let info = PageInfo {
                    title: row.label.clone(),
                    project: row.detail.clone(),
                    ..PageInfo::default()
                };
                let (tier, positions) = if query.is_empty() {
                    (None, Vec::new())
                } else {
                    let ((tier, _), positions) = rank(query, &row.label, Some(&info), false)?;
                    (Some(tier), positions)
                };
                let entry = Entry {
                    path: PathBuf::new(),
                    row: Some(at),
                    label: row.label.clone(),
                    recent: false,
                    positions,
                    info: Some(info),
                };
                Some((tier, entry))
            })
            .collect();
        // Stable, so rows of one tier keep the list's order.
        ranked.sort_by_key(|(tier, _)| std::cmp::Reverse(*tier));
        self.entries = ranked.into_iter().map(|(_, entry)| entry).collect();
        self.selected = 0;
        self.scroll = 0;
        self.hover = None;
        self.rows.clear();
        self.sync_preview();
    }

    /// Read the recent files again, for a list that turns into the picker.
    fn load_recent(&mut self) {
        self.recent = recent::load(&self.paths);
        self.infos = page_infos(&self.recent, &self.paths);
        self.home = self.paths.home.clone();
    }

    fn move_by(&mut self, delta: isize) -> bool {
        if self.entries.is_empty() || delta == 0 {
            return false;
        }
        let last = self.entries.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, last as isize) as usize;
        if next == self.selected {
            return false;
        }
        self.selected = next;
        self.sync_preview();
        true
    }

    fn choose(&mut self) -> bool {
        if self.finished {
            return false;
        }
        let picked = match self.entries.get(self.selected) {
            Some(Entry { row: Some(row), .. }) => Picked::Row(*row),
            Some(entry) => Picked::Path(entry.path.clone()),
            None => Picked::Dismissed,
        };
        self.finish(picked);
        false
    }

    fn cancel(&mut self) -> bool {
        if self.finished {
            return false;
        }
        self.finish(Picked::Dismissed);
        false
    }

    /// How many entries there are, or how many match: shown at the end of the
    /// search box.
    fn status_text(&self) -> String {
        if let Some(notice) = &self.notice {
            return notice.clone();
        }
        if let Some(pages) = &self.unsent {
            if self.query.is_empty() {
                return format!("{} unsent", pages.len());
            }
            return format!("{} of {}", self.entries.len(), pages.len());
        }
        if let Some(list) = &self.fixed {
            let total = list.rows.len();
            if self.query.is_empty() {
                return format!("{total} {}", list.noun);
            }
            return format!("{} of {total}", self.entries.len());
        }
        let total = if self.scope == PickerScope::RecentOnly {
            self.recent.len()
        } else {
            self.files.len()
        };
        if !self.query.is_empty() {
            return format!(
                "{} match{} of {} file{}",
                self.entries.len(),
                if self.entries.len() == 1 { "" } else { "es" },
                total,
                if total == 1 { "" } else { "s" }
            );
        }
        match self.scope {
            PickerScope::RecentOnly => format!("{} recent", self.recent.len()),
            PickerScope::All if self.files_rx.is_some() => "searching".to_owned(),
            PickerScope::All => format!("{} files", self.files.len()),
            PickerScope::RecentFirst if self.recent.is_empty() && self.files_rx.is_some() => {
                "searching".to_owned()
            }
            PickerScope::RecentFirst if self.recent.is_empty() => {
                format!("{} files", self.files.len())
            }
            PickerScope::RecentFirst => format!("{} recent", self.recent.len()),
        }
    }

    /// The picker's heading: recents when it lists them, else the generic
    /// open prompt.
    fn heading(&self) -> &str {
        if let Some(list) = &self.fixed {
            return &list.heading;
        }
        if self.unsent.is_some() {
            return "Unsent feedback";
        }
        match self.scope {
            PickerScope::RecentOnly => "Recents",
            PickerScope::RecentFirst if !self.recent.is_empty() => "Recents",
            _ => "Open a page",
        }
    }

    /// What the list area says when no row shows.
    fn empty_message(&self) -> &'static str {
        if !self.query.is_empty() {
            return "No matches.";
        }
        if self.fixed.is_some() {
            return "Nothing to list.";
        }
        if self.unsent.is_some() {
            return "No unsent feedback.";
        }
        match self.scope {
            PickerScope::RecentOnly => "No recent files.",
            PickerScope::All if self.files_rx.is_some() => "Looking for files…",
            PickerScope::All => "No files.",
            PickerScope::RecentFirst if self.recent.is_empty() && self.files_rx.is_some() => {
                "Looking for files…"
            }
            PickerScope::RecentFirst => "No recent files. Type to search this directory.",
        }
    }

    fn finish(&mut self, picked: Picked) {
        self.finished = true;
        (self.done)(picked);
    }

    fn paint_row(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        entry: &Entry,
        selected: bool,
        scale: f32,
    ) {
        match &entry.info {
            Some(info) => self.paint_page_row(canvas, rect, entry, info, selected, scale),
            None => self.paint_file_row(canvas, rect, entry, selected, scale),
        }
    }

    /// An agent page: its title in sans, left, and its project muted on the
    /// right. The session and branch show in the footer when it is selected.
    fn paint_page_row(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        entry: &Entry,
        info: &PageInfo,
        selected: bool,
        scale: f32,
    ) {
        let mut fonts = self.fonts.borrow_mut();
        let size = (self.theme.font_size * 0.92 * scale).max(11.0 * scale);
        let line = size * 1.35;
        let pad = 12.0 * scale;
        let (base, accent) = if selected {
            (self.theme.strong, self.theme.teal)
        } else {
            (self.theme.ink, self.theme.amber)
        };
        let y = rect.y + (rect.h - line) / 2.0;
        let mut project_width = 0.0;
        if let Some(project) = info.project.as_deref() {
            let mut block = TextBlock::new(&mut fonts, size * 0.82, line);
            block.set_text(
                &mut fonts,
                project,
                TextStyle::sans(self.theme.muted),
                &self.theme.families,
            );
            block.set_width(&mut fonts, None);
            project_width = block
                .glyphs()
                .map(|glyph| glyph.x + glyph.width)
                .fold(0.0, f32::max);
            canvas.draw_text(
                &mut fonts,
                &block,
                rect.right() - project_width - pad,
                y,
                self.theme.muted,
            );
        }
        let gap = 10.0 * scale;
        let mark = delivery_mark(info.delivery.as_ref(), turns::unix_now()).map(|(text, tone)| {
            let color = match tone {
                MarkTone::Accent => self.theme.teal,
                MarkTone::Error => error_color(&self.theme),
                MarkTone::Muted => self.theme.muted,
            };
            let mut block = TextBlock::new(&mut fonts, size * 0.82, line);
            block.set_text(
                &mut fonts,
                &text,
                TextStyle::sans(color),
                &self.theme.families,
            );
            block.set_width(&mut fonts, None);
            (block, color)
        });
        let mark_width = mark.as_ref().map_or(0.0, |(block, _)| extent(block) + gap);
        let available = rect.w - pad * 2.0 - project_width - mark_width - 16.0 * scale;
        let max_chars = (available / (size * 0.55)).max(4.0) as usize;
        let title = page_meta::shorten(&entry.label, max_chars);
        let marked: BTreeSet<usize> = entry.positions.iter().copied().collect();
        let spans: Vec<(String, TextStyle)> = runs(&title, &marked)
            .into_iter()
            .map(|(text, matched)| {
                let color = if matched { accent } else { base };
                (text, TextStyle::sans(color))
            })
            .collect();
        let spans: Vec<Span> = spans
            .iter()
            .map(|(text, style)| Span {
                text,
                style: *style,
            })
            .collect();
        let mut block = TextBlock::new(&mut fonts, size, line);
        block.set_spans(
            &mut fonts,
            &spans,
            TextStyle::sans(base),
            &self.theme.families,
        );
        block.set_width(&mut fonts, None);
        canvas.draw_text(&mut fonts, &block, rect.x + pad, y, base);
        let Some((mark, color)) = mark else {
            return;
        };
        // Smaller than the title: drop it to share the title's baseline.
        let baseline_shift = size * (1.0 - 0.82) * 0.8;
        canvas.draw_text(
            &mut fonts,
            &mark,
            rect.x + pad + extent(&block) + gap,
            y + baseline_shift,
            color,
        );
    }

    fn paint_file_row(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        entry: &Entry,
        selected: bool,
        scale: f32,
    ) {
        let mut fonts = self.fonts.borrow_mut();
        let size = (self.theme.font_size * 0.92 * scale).max(11.0 * scale);
        let line = size * 1.35;
        let label_width = rect.w - 72.0 * scale;
        let max_chars = (label_width / (size * 0.62)).max(4.0) as usize;
        let fitted = fit(&entry.label, max_chars);
        let highlighted = fitted == entry.label && !entry.positions.is_empty();
        let base = if selected {
            self.theme.strong
        } else {
            self.theme.ink
        };
        let accent = if selected {
            self.theme.teal
        } else {
            self.theme.amber
        };
        let y = rect.y + (rect.h - line) / 2.0;
        if highlighted {
            let chars: Vec<char> = entry.label.chars().collect();
            let matches: std::collections::BTreeSet<usize> =
                entry.positions.iter().copied().collect();
            let mut pieces: Vec<(String, TextStyle)> = Vec::new();
            let mut current = String::new();
            let mut in_match = false;
            for (at, character) in chars.iter().enumerate() {
                let matched = matches.contains(&at);
                if matched != in_match && !current.is_empty() {
                    pieces.push((
                        std::mem::take(&mut current),
                        TextStyle::mono(if in_match { accent } else { base }),
                    ));
                }
                in_match = matched;
                current.push(*character);
            }
            if !current.is_empty() {
                pieces.push((
                    current,
                    TextStyle::mono(if in_match { accent } else { base }),
                ));
            }
            let spans: Vec<Span> = pieces
                .iter()
                .map(|(text, style)| Span {
                    text,
                    style: *style,
                })
                .collect();
            let mut block = TextBlock::new(&mut fonts, size, line);
            block.set_spans(
                &mut fonts,
                &spans,
                TextStyle::mono(base),
                &self.theme.families,
            );
            block.set_width(&mut fonts, None);
            canvas.draw_text(&mut fonts, &block, rect.x + 12.0 * scale, y, base);
        } else {
            let mut block = TextBlock::new(&mut fonts, size, line);
            block.set_text(
                &mut fonts,
                &fitted,
                TextStyle::mono(base),
                &self.theme.families,
            );
            block.set_width(&mut fonts, None);
            canvas.draw_text(&mut fonts, &block, rect.x + 12.0 * scale, y, base);
        }
        // In the plain recent list every row is recent; the tag only helps
        // once recent files mix with the rest.
        if entry.recent && !self.query.text().trim().is_empty() {
            let tag = "recent";
            let mut block = TextBlock::new(&mut fonts, size * 0.82, line);
            block.set_text(
                &mut fonts,
                tag,
                TextStyle::sans(self.theme.muted),
                &self.theme.families,
            );
            block.set_width(&mut fonts, None);
            let width = block
                .glyphs()
                .map(|glyph| glyph.x + glyph.width)
                .fold(0.0, f32::max);
            canvas.draw_text(
                &mut fonts,
                &block,
                rect.right() - width - 12.0 * scale,
                y,
                self.theme.muted,
            );
        }
    }
}

impl Page for PickerPage {
    fn title(&self) -> String {
        "Limpid".into()
    }

    fn paint(&mut self, canvas: &mut Canvas, scale: f32) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let width = canvas.width() as f32;
        let height = canvas.height() as f32;
        if self.overlay {
            let scrim = Color {
                a: 200,
                ..self.theme.bg
            };
            canvas.fill_rect(Rect::new(0.0, 0.0, width, height), scrim);
        } else {
            canvas.clear(self.theme.bg);
        }
        let panel_width = (width - 2.0 * PANEL_MARGIN * scale).max(240.0 * scale);
        let panel_height = (height - 2.0 * PANEL_MARGIN * scale).max(160.0 * scale);
        let panel = Rect::new(
            ((width - panel_width) / 2.0).max(0.0),
            ((height - panel_height) / 2.0).max(0.0),
            panel_width,
            panel_height,
        );
        canvas.fill_rounded_rect(panel, 10.0 * scale, self.theme.surface);
        canvas.stroke_rounded_rect(panel, 10.0 * scale, 1.0 * scale, self.theme.rule);

        let pad = 24.0 * scale;
        let title_size = self.theme.font_size * 1.2 * scale;
        let title_line = title_size * 1.25;
        let mut fonts = self.fonts.borrow_mut();
        let mut title = TextBlock::new(&mut fonts, title_size, title_line);
        title.set_text(
            &mut fonts,
            self.heading(),
            TextStyle::sans(self.theme.strong).bold(),
            &self.theme.families,
        );
        title.set_width(&mut fonts, None);
        canvas.draw_text(
            &mut fonts,
            &title,
            panel.x + pad,
            panel.y + pad * 0.75,
            self.theme.strong,
        );

        drop(fonts);

        let search_size = self.theme.font_size * 1.02 * scale;
        let search_line = search_size * 1.35;
        let search = Rect::new(
            panel.x + pad,
            panel.y + pad * 0.75 + title_line + 18.0 * scale,
            panel.w - 2.0 * pad,
            (search_line + 16.0 * scale).max(44.0 * scale),
        );
        canvas.fill_rounded_rect(search, 7.0 * scale, self.theme.raised);
        canvas.stroke_rounded_rect(search, 7.0 * scale, 1.0 * scale, self.theme.rule);
        let search_y = search.y + (search.h - search_line) / 2.0;
        let mut fonts = self.fonts.borrow_mut();
        let mut prompt = TextBlock::new(&mut fonts, search_size, search_line);
        prompt.set_text(
            &mut fonts,
            "› ",
            TextStyle::mono(if self.mode == PickerMode::Search {
                self.theme.teal
            } else {
                self.theme.faint
            })
            .bold(),
            &self.theme.families,
        );
        prompt.set_width(&mut fonts, None);
        canvas.draw_text(
            &mut fonts,
            &prompt,
            search.x + 12.0 * scale,
            search_y,
            if self.mode == PickerMode::Search {
                self.theme.teal
            } else {
                self.theme.faint
            },
        );
        let prompt_width = prompt
            .glyphs()
            .map(|glyph| glyph.x + glyph.width)
            .fold(0.0, f32::max);
        let query_x = search.x + 12.0 * scale + prompt_width;
        let mut status =
            TextBlock::new(&mut fonts, self.theme.font_size * 0.8 * scale, search_line);
        status.set_text(
            &mut fonts,
            &self.status_text(),
            TextStyle::sans(self.theme.muted),
            &self.theme.families,
        );
        status.set_width(&mut fonts, None);
        let status_width = extent(&status);
        canvas.draw_text(
            &mut fonts,
            &status,
            search.right() - 12.0 * scale - status_width,
            search_y,
            self.theme.muted,
        );
        let room = (search.right() - 12.0 * scale - status_width - 16.0 * scale - query_x).max(0.0);
        let text = self.query.text();
        if text.is_empty() {
            let hint = shaped(
                &mut fonts,
                &self.theme,
                search_size,
                search_line,
                "Type to search…",
                self.theme.faint,
            );
            canvas.draw_text(&mut fonts, &hint, query_x, search_y, self.theme.faint);
            let caret = Rect::new(
                query_x,
                search_y + search_line * 0.12,
                2.0 * scale,
                search_line * 0.8,
            );
            if self.mode == PickerMode::Search {
                canvas.fill_rect(caret, self.theme.teal);
            }
        } else {
            let cursor = self.query.cursor();
            let mut before = &text[..cursor];
            let mut before_block = shaped(
                &mut fonts,
                &self.theme,
                search_size,
                search_line,
                before,
                self.theme.ink,
            );
            while extent(&before_block) > room && !before.is_empty() {
                let at = before
                    .char_indices()
                    .nth(1)
                    .map_or(before.len(), |(at, _)| at);
                before = &before[at..];
                before_block = shaped(
                    &mut fonts,
                    &self.theme,
                    search_size,
                    search_line,
                    before,
                    self.theme.ink,
                );
            }
            canvas.draw_text(&mut fonts, &before_block, query_x, search_y, self.theme.ink);
            let caret_x = query_x + extent(&before_block);
            let after_room = (room - extent(&before_block) - 2.0 * scale).max(0.0);
            let mut after = &text[cursor..];
            let mut after_block = shaped(
                &mut fonts,
                &self.theme,
                search_size,
                search_line,
                after,
                self.theme.ink,
            );
            while extent(&after_block) > after_room && !after.is_empty() {
                let at = after.char_indices().next_back().map_or(0, |(at, _)| at);
                after = &after[..at];
                after_block = shaped(
                    &mut fonts,
                    &self.theme,
                    search_size,
                    search_line,
                    after,
                    self.theme.ink,
                );
            }
            if !after.is_empty() {
                canvas.draw_text(
                    &mut fonts,
                    &after_block,
                    caret_x + 2.0 * scale,
                    search_y,
                    self.theme.ink,
                );
            }
            let caret = Rect::new(
                caret_x,
                search_y + search_line * 0.12,
                2.0 * scale,
                search_line * 0.8,
            );
            if self.mode == PickerMode::Search {
                canvas.fill_rect(caret, self.theme.teal);
            }
        }
        drop(fonts);

        let area = Rect::new(
            search.x,
            search.bottom() + 12.0 * scale,
            search.w,
            (panel.bottom() - pad - 12.0 * scale - search.bottom()).max(0.0),
        );
        let (list, preview_rect) = if self.preview.is_some() {
            let (rows, preview) = split_rows_and_preview(area, width / scale, scale);
            (rows, Some(preview))
        } else {
            (area, None)
        };
        if let (Some(rect), Some(preview)) = (preview_rect, self.preview.as_mut()) {
            preview.paint(canvas, rect, scale);
        }
        let row_height = if self.preview.is_some() {
            (self.theme.font_size * 3.1 * scale).max(40.0 * scale)
        } else {
            (self.theme.font_size * 1.8 * scale).max(22.0 * scale)
        };
        let visible = ((list.h / row_height).floor() as usize).max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        }
        if self.selected >= self.scroll + visible {
            self.scroll = self.selected + 1 - visible;
        }
        self.rows.clear();
        if self.entries.is_empty() {
            let message = self.empty_message();
            let mut fonts = self.fonts.borrow_mut();
            let size = self.theme.font_size * 0.95 * scale;
            let mut block = TextBlock::new(&mut fonts, size, size * 1.4);
            block.set_text(
                &mut fonts,
                message,
                TextStyle::sans(self.theme.muted),
                &self.theme.families,
            );
            block.set_width(&mut fonts, None);
            canvas.draw_text(
                &mut fonts,
                &block,
                list.x + 12.0 * scale,
                list.y + row_height * 0.4,
                self.theme.muted,
            );
        } else {
            for (visible_at, entry) in self
                .entries
                .iter()
                .enumerate()
                .skip(self.scroll)
                .take(visible)
            {
                let row = Rect::new(
                    list.x,
                    list.y + (visible_at - self.scroll) as f32 * row_height,
                    list.w,
                    row_height - 2.0 * scale,
                );
                let selected = visible_at == self.selected;
                if selected {
                    canvas.fill_rounded_rect(row, 5.0 * scale, self.theme.selection);
                    canvas.fill_rect(
                        Rect::new(row.x, row.y + 3.0 * scale, 3.0 * scale, row.h - 6.0 * scale),
                        self.theme.teal,
                    );
                } else if self.hover == Some(visible_at) {
                    canvas.fill_rounded_rect(row, 5.0 * scale, self.theme.raised);
                }
                match (self.preview.as_ref(), entry.row) {
                    (Some(preview), Some(at)) => {
                        preview.paint_row(canvas, row, at, &entry.positions, selected, scale);
                    }
                    _ => self.paint_row(canvas, row, entry, selected, scale),
                }
                self.rows.push((row, visible_at));
            }
        }

        if self.mode == PickerMode::Command {
            let mut fonts = self.fonts.borrow_mut();
            command::paint_bar_at(
                canvas,
                &mut fonts,
                &self.theme,
                scale,
                0.0,
                (self.line.text(), self.line.cursor()),
            );
            if let Some(popup) = self.completer.popup(self.line.text()) {
                complete::popup::paint(canvas, &mut fonts, &self.theme, scale, 0.0, popup);
            }
        }
    }

    fn key(&mut self, event: &KeyEvent) -> bool {
        if event.state != ElementState::Pressed {
            return false;
        }
        let Some(input) = KeyInput::from_winit(&event.logical_key, self.modifiers) else {
            return false;
        };
        self.key_input(&input)
    }

    fn modifiers_changed(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
    }

    fn pointer(&mut self, event: PointerEvent) -> bool {
        self.pointer_event(event)
    }

    fn wants_ticks(&self) -> bool {
        self.files_rx.is_some() || self.completer.tick_period().is_some()
    }

    fn tick(&mut self) -> bool {
        let changed = self.completer.tick(&mut self.line);
        self.tick_files() || changed
    }

    fn tick_period(&self) -> Duration {
        match self.completer.tick_period() {
            Some(period) if self.files_rx.is_none() => period,
            Some(period) => period.min(SCAN_POLL_INTERVAL),
            None => SCAN_POLL_INTERVAL,
        }
    }
}

impl PickerPage {
    /// A key press, already read from winit: what [`Page::key`] does.
    pub fn key_input(&mut self, input: &KeyInput) -> bool {
        let had_notice = self.notice.take().is_some();
        if let Some(step) = self.zoom_step_for(input) {
            self.zoom_by(step);
            return true;
        }
        let handled = match self.mode {
            PickerMode::Search => self.search_key(input),
            PickerMode::Normal => self.normal_key(input),
            PickerMode::Command => self.command_key(input),
        };
        handled || had_notice
    }

    fn pointer_event(&mut self, event: PointerEvent) -> bool {
        match event {
            PointerEvent::Moved { x, y } => {
                self.pointer = Some((x, y));
                let hover = self
                    .rows
                    .iter()
                    .find(|(rect, _)| {
                        x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom()
                    })
                    .map(|(_, index)| *index);
                if hover != self.hover {
                    self.hover = hover;
                    true
                } else {
                    false
                }
            }
            PointerEvent::Wheel { lines } => self.move_by(if lines > 0.0 { 1 } else { -1 }),
            PointerEvent::Button {
                button: MouseButton::Left,
                state: ElementState::Pressed,
            } => {
                let Some((x, y)) = self.pointer else {
                    return false;
                };
                let Some((_, index)) = self.rows.iter().find(|(rect, _)| {
                    x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom()
                }) else {
                    return false;
                };
                self.selected = *index;
                self.sync_preview();
                self.choose()
            }
            PointerEvent::Cancel => {
                let changed = self.hover.is_some();
                self.pointer = None;
                self.hover = None;
                changed
            }
            _ => false,
        }
    }

    fn tick_files(&mut self) -> bool {
        let Some(receiver) = &self.files_rx else {
            return false;
        };
        match receiver.try_recv() {
            Ok(files) => {
                self.files = files;
                self.files_rx = None;
                self.rebuild();
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.files_rx = None;
                self.rebuild();
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use limpid_core::replies::FeedbackPage;

    #[test]
    fn should_match_a_query_as_a_subsequence() {
        let (_, positions) = fuzzy_score("rdme", "README.md").unwrap();
        assert_eq!(positions, vec![0, 3, 4, 5]);
        assert!(fuzzy_score("xyz", "README.md").is_none());
    }

    #[test]
    fn should_prefer_consecutive_and_boundary_matches() {
        let (good, _) = fuzzy_score("src", "src/main.rs").unwrap();
        let (scattered, _) = fuzzy_score("src", "some-random-code.rs").unwrap();
        assert!(good > scattered, "{good} <= {scattered}");
    }

    #[test]
    fn should_match_without_case() {
        assert!(fuzzy_score("README", "readme.md").is_some());
        assert!(fuzzy_score("readme", "README.md").is_some());
    }

    fn tier(query: &str, label: &str) -> Option<MatchTier> {
        rank(query, label, None, true).map(|((tier, _), _)| tier)
    }

    #[test]
    fn should_tier_a_file_by_how_closely_its_name_matches() {
        let label = "docs/plan/Zoom Notes.md";
        for query in ["zoom notes.md", "Zoom Notes", "docs/plan/zoom notes.md"] {
            assert_eq!(tier(query, label), Some(MatchTier::Exact), "{query}");
        }
        for query in ["zoom", "otes.m"] {
            assert_eq!(tier(query, label), Some(MatchTier::Title), "{query}");
        }
        for query in ["plan", "plan/zoom"] {
            assert_eq!(tier(query, label), Some(MatchTier::Text), "{query}");
        }
        assert_eq!(tier("dpzn", label), Some(MatchTier::Scattered));
        assert_eq!(tier("xyz", label), None);
        assert_eq!(
            tier("a much longer query than the label itself", label),
            None
        );
    }

    #[test]
    fn should_rank_a_title_hit_above_a_project_hit_for_an_agent_page() {
        let info = PageInfo {
            project: Some("limpid".into()),
            ..PageInfo::default()
        };
        let of =
            |query: &str| rank(query, "Max / zoom", Some(&info), false).map(|((tier, _), _)| tier);
        assert_eq!(of("MAX / ZOOM"), Some(MatchTier::Exact));
        assert_eq!(of("max"), Some(MatchTier::Title));
        assert_eq!(of("limpid"), Some(MatchTier::Text));
    }

    #[test]
    fn should_mark_the_whole_match_when_its_letters_also_appear_scattered_earlier() {
        let label = "zebra of omens zoom.md";
        let ((tier, _), positions) = rank("zoom", label, None, true).unwrap();
        assert_eq!(tier, MatchTier::Title);
        assert_eq!(positions, vec![15, 16, 17, 18]);
    }

    #[test]
    fn should_rank_characters_safely_when_text_is_not_ascii() {
        assert_eq!(tier("ÉTÉ", "café/été.md"), Some(MatchTier::Exact));
        assert_eq!(tier("é", "日本/é語.md"), Some(MatchTier::Title));
    }

    #[test]
    fn should_put_an_exact_file_name_above_looser_recent_files_when_searching() {
        let mut page = page_with_agent_rows();
        page.scope = PickerScope::RecentFirst;
        let recent = page.root.join("notes about a plan.md");
        let loose = page.root.join("pl/a/n.md");
        let exact = page.root.join("deep/er/plan.md");
        page.recent = vec![loose.clone(), recent.clone()];
        page.files = vec![loose.clone(), recent.clone(), exact.clone()];
        for query in ["plan", "plan.md"] {
            page.query = QueryLine::default();
            page.query.insert(query);
            page.rebuild();
            assert_eq!(page.entries[0].path, exact, "{query}");
            assert_eq!(page.entries[1].path, recent, "{query}");
            assert_eq!(page.entries[2].path, loose, "{query}");
        }
    }

    #[test]
    fn should_shorten_a_long_label_from_the_left() {
        assert_eq!(fit("short.md", 20), "short.md");
        assert_eq!(fit("a/very/long/path/file.md", 12), "…ath/file.md");
    }

    #[test]
    fn should_prefer_a_path_inside_the_root_over_one_inside_home() {
        let root = Path::new("/home/me/project");
        let home = Path::new("/home/me");
        assert_eq!(
            relative_label(Path::new("/home/me/project/notes.md"), root, Some(home)),
            "notes.md"
        );
        assert_eq!(
            relative_label(Path::new("/home/me/other/notes.md"), root, Some(home)),
            "~/other/notes.md"
        );
    }

    fn test_page(done: Box<dyn FnMut(Option<PathBuf>)>) -> PickerPage {
        let mut page = PickerPage {
            root: PathBuf::from("/tmp"),
            home: None,
            theme: Theme::dark(),
            fonts: Rc::new(RefCell::new(Fonts::new())),
            scope: PickerScope::RecentFirst,
            query: QueryLine::default(),
            recent: vec![PathBuf::from("/tmp/b.md"), PathBuf::from("/tmp/a.md")],
            infos: HashMap::new(),
            files: Vec::new(),
            files_rx: None,
            entries: Vec::new(),
            selected: 0,
            scroll: 0,
            rows: Vec::new(),
            pointer: None,
            hover: None,
            modifiers: ModifiersState::empty(),
            done: path_only(done),
            finished: false,
            fixed: None,
            mode: PickerMode::Search,
            line: LineEditor::default(),
            completer: completer_for(Path::new("/tmp")),
            notice: None,
            overlay: false,
            preview: None,
            aside: None,
            paths: Paths::default(),
            unsent: None,
            zoom: 1.0,
            base_font_size: Theme::dark().font_size,
        };
        page.rebuild();
        page
    }

    #[test]
    fn should_filter_the_recent_list_when_typing() {
        let mut page = test_page(Box::new(|_| {}));
        assert_eq!(page.entries.len(), 2);
        page.query.insert("a");
        page.rebuild();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].label, "a.md");
    }

    #[test]
    fn should_leave_out_recent_files_outside_the_root_when_listing_all() {
        let mut page = test_page(Box::new(|_| {}));
        page.root = PathBuf::from("/tmp/plans");
        page.scope = PickerScope::All;
        page.recent = vec![
            PathBuf::from("/tmp/plans/sprint.md"),
            PathBuf::from("/tmp/plansaside/sprint.md"),
            PathBuf::from("/elsewhere/sprint.md"),
        ];
        page.files = vec![PathBuf::from("/tmp/plans/retro.md")];
        page.query.insert("r");
        page.rebuild();
        let paths: Vec<_> = page
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/tmp/plans/sprint.md"),
                PathBuf::from("/tmp/plans/retro.md")
            ],
            "a sibling directory sharing the prefix is outside too"
        );
    }

    #[test]
    fn should_keep_recent_files_from_anywhere_when_listing_recent_first() {
        let mut page = test_page(Box::new(|_| {}));
        page.root = PathBuf::from("/tmp/plans");
        page.recent = vec![PathBuf::from("/elsewhere/sprint.md")];
        page.query.insert("s");
        page.rebuild();
        assert_eq!(page.entries.len(), 1);
    }

    #[test]
    fn should_open_the_selected_recent_file() {
        let chosen = Rc::new(RefCell::new(None));
        let selected = chosen.clone();
        let mut page = test_page(Box::new(move |path| *selected.borrow_mut() = path));
        page.move_by(1);
        page.choose();
        assert_eq!(*chosen.borrow(), Some(PathBuf::from("/tmp/a.md")));
    }

    fn page_info(title: &str, project: &str) -> PageInfo {
        PageInfo {
            title: title.into(),
            project: Some(project.into()),
            branch: Some("main".into()),
            session: Some("2e5492e9-a078-46b8".into()),
            delivery: None,
        }
    }

    fn page_with_agent_rows() -> PickerPage {
        let mut page = test_page(Box::new(|_| {}));
        page.infos.insert(
            PathBuf::from("/tmp/b.md"),
            page_info("Versioning hurts", "functionary"),
        );
        page.rebuild();
        page
    }

    #[test]
    fn should_label_an_agent_page_by_its_title_when_it_has_meta() {
        let page = page_with_agent_rows();
        assert_eq!(page.entries[0].label, "Versioning hurts");
        assert!(page.entries[0].info.is_some());
        assert_eq!(page.entries[1].label, "a.md");
        assert!(page.entries[1].info.is_none());
    }

    #[test]
    fn should_match_an_agent_page_by_project_when_typing_the_project() {
        let mut page = page_with_agent_rows();
        page.query.insert("functionary");
        page.rebuild();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].path, PathBuf::from("/tmp/b.md"));
    }

    #[test]
    fn should_not_match_the_path_of_an_agent_page_when_it_has_a_title() {
        let mut page = page_with_agent_rows();
        page.query.insert("b.md");
        page.rebuild();
        assert!(page.entries.is_empty());
    }

    #[test]
    fn should_count_recents_in_the_status_and_name_the_heading_recents() {
        let mut page = page_with_agent_rows();
        assert_eq!(page.status_text(), "2 recent");
        assert_eq!(page.heading(), "Recents");
        page.query.insert("zzz");
        page.rebuild();
        assert_eq!(page.status_text(), "0 matches of 0 files");
    }

    #[test]
    fn should_group_matched_characters_into_runs() {
        let marked: BTreeSet<usize> = [1, 2].into_iter().collect();
        assert_eq!(
            runs("abcd", &marked),
            vec![
                ("a".into(), false),
                ("bc".into(), true),
                ("d".into(), false)
            ]
        );
        assert!(runs("", &marked).is_empty());
    }

    fn key(name: &str) -> KeyInput {
        KeyInput::named(name)
    }

    #[test]
    fn should_zoom_with_plain_keys_in_normal_mode_and_ctrl_keys_while_searching() {
        let mut page = page_with_agent_rows();
        let base = page.theme.font_size;
        let ctrl = |name: &str| {
            let mut input = KeyInput::named(name);
            input.chord.ctrl = true;
            input
        };
        page.key_input(&key("+"));
        assert_eq!(page.theme.font_size, base);
        page.key_input(&ctrl("="));
        assert!((page.theme.font_size - base * 1.1).abs() < 0.01);
        page.key_input(&key("escape"));
        page.key_input(&key("+"));
        assert!((page.theme.font_size - base * 1.2).abs() < 0.01);
        page.key_input(&key("-"));
        page.key_input(&key("-"));
        assert!((page.theme.font_size - base).abs() < 0.01);
        for _ in 0..40 {
            page.key_input(&key("+"));
        }
        assert!((page.theme.font_size - base * 3.0).abs() < 0.01);
        page.key_input(&key("0"));
        assert!((page.theme.font_size - base).abs() < 0.01);
    }

    fn paint_at(page: &mut PickerPage, width: u32, height: u32, scale: f32) {
        let mut pixels = vec![0; width as usize * height as usize];
        page.paint(&mut Canvas::new(&mut pixels, width, height), scale);
    }

    #[test]
    fn should_fill_the_window_width_less_a_small_margin_when_painted() {
        for (width, scale) in [(600, 1.0), (1400, 1.0), (3400, 1.0), (3400, 2.0)] {
            let mut page = page_with_agent_rows();
            paint_at(&mut page, width, 400, scale);
            let row = page.rows[0].0;
            let inset = 40.0 * scale;
            assert!((row.x - inset).abs() < 0.01, "{width} at {scale}: {row:?}");
            assert!(
                (row.right() - (width as f32 - inset)).abs() < 0.01,
                "{width} at {scale}: {row:?}"
            );
        }
    }

    #[test]
    fn should_paint_without_panicking_when_zoomed_fully_in_a_tiny_window() {
        let mut page = page_with_agent_rows();
        page.key_input(&key("escape"));
        for _ in 0..40 {
            page.key_input(&key("+"));
        }
        paint_at(&mut page, 40, 40, 1.0);
    }

    fn run_typed(page: &mut PickerPage, line: &str) {
        page.normal_key(&key(":"));
        for character in line.chars() {
            page.command_key(&key(&character.to_string()));
        }
        page.command_key(&key("enter"));
    }

    fn closing_page() -> (PickerPage, Rc<RefCell<Option<Option<PathBuf>>>>) {
        let closed = Rc::new(RefCell::new(None));
        let sink = closed.clone();
        let page = test_page(Box::new(move |path| *sink.borrow_mut() = Some(path)));
        (page, closed)
    }

    #[test]
    fn should_enter_normal_mode_instead_of_closing_when_escape_is_pressed_while_searching() {
        let (mut page, closed) = closing_page();
        assert!(page.search_key(&key("escape")));
        assert_eq!(page.mode, PickerMode::Normal);
        assert!(closed.borrow().is_none());
    }

    #[test]
    fn should_close_when_q_is_pressed_in_normal_mode() {
        let (mut page, closed) = closing_page();
        page.search_key(&key("escape"));
        page.normal_key(&key("q"));
        assert_eq!(*closed.borrow(), Some(None));
    }

    #[test]
    fn should_stay_open_when_escape_is_pressed_in_normal_mode() {
        let (mut page, closed) = closing_page();
        page.search_key(&key("escape"));
        page.normal_key(&key("escape"));
        assert_eq!(page.mode, PickerMode::Normal);
        assert!(closed.borrow().is_none());
    }

    #[test]
    fn should_return_to_searching_when_i_is_pressed_in_normal_mode() {
        let (mut page, _) = closing_page();
        page.search_key(&key("escape"));
        page.normal_key(&key("i"));
        assert_eq!(page.mode, PickerMode::Search);
    }

    #[test]
    fn should_move_the_selection_with_j_k_and_g_in_normal_mode() {
        let (mut page, _) = closing_page();
        page.search_key(&key("escape"));
        page.normal_key(&key("j"));
        assert_eq!(page.selected, 1);
        page.normal_key(&key("k"));
        assert_eq!(page.selected, 0);
        let mut bottom = key("g");
        bottom.chord.shift = true;
        page.normal_key(&bottom);
        assert_eq!(page.selected, 1);
        page.normal_key(&key("g"));
        assert_eq!(page.selected, 0);
    }

    #[test]
    fn should_open_the_command_line_when_colon_is_pressed_in_normal_mode() {
        let (mut page, _) = closing_page();
        page.search_key(&key("escape"));
        page.normal_key(&key(":"));
        assert_eq!(page.mode, PickerMode::Command);
    }

    #[test]
    fn should_close_when_the_quit_command_is_run() {
        let (mut page, closed) = closing_page();
        page.search_key(&key("escape"));
        run_typed(&mut page, "q");
        assert_eq!(*closed.borrow(), Some(None));
    }

    #[test]
    fn should_switch_to_the_recent_list_and_search_when_recent_is_run() {
        let (mut page, _) = closing_page();
        page.scope = PickerScope::All;
        page.search_key(&key("escape"));
        run_typed(&mut page, "recent");
        assert_eq!(page.scope, PickerScope::RecentOnly);
        assert_eq!(page.mode, PickerMode::Search);
        assert_eq!(page.heading(), "Recents");
    }

    #[test]
    fn should_switch_to_all_files_and_start_scanning_when_open_is_run() {
        let (mut page, _) = closing_page();
        page.scope = PickerScope::RecentOnly;
        page.search_key(&key("escape"));
        run_typed(&mut page, "open");
        assert_eq!(page.scope, PickerScope::All);
        assert_eq!(page.mode, PickerMode::Search);
        assert!(page.files_rx.is_some());
        assert_eq!(page.heading(), "Open a page");
    }

    #[test]
    fn should_report_an_unknown_command_in_the_status_when_it_is_run() {
        let (mut page, closed) = closing_page();
        page.search_key(&key("escape"));
        run_typed(&mut page, "frobnicate");
        assert_eq!(page.mode, PickerMode::Normal);
        assert_eq!(page.status_text(), "Not a command: frobnicate");
        assert!(closed.borrow().is_none());
    }

    #[test]
    fn should_leave_the_command_line_when_escape_or_backspace_on_an_empty_line() {
        let (mut page, _) = closing_page();
        page.search_key(&key("escape"));
        page.normal_key(&key(":"));
        page.command_key(&key("x"));
        page.command_key(&key("escape"));
        assert_eq!(page.mode, PickerMode::Normal);
        assert!(page.line.is_empty());
        page.normal_key(&key(":"));
        page.command_key(&key("backspace"));
        assert_eq!(page.mode, PickerMode::Normal);
    }

    #[test]
    fn should_complete_paths_on_the_command_line_when_tab_is_pressed() {
        let dir = std::env::temp_dir().join(format!("limpid-picker-tab-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("plans")).unwrap();
        let (mut page, _) = closing_page();
        page.set_path_base(PathBase::new(&dir, None));
        page.search_key(&key("escape"));
        page.normal_key(&key(":"));
        page.line.insert("cd p");
        assert!(page.command_key(&key("tab")));
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while page.completer.tick_period().is_some() {
            assert!(page.wants_ticks());
            assert!(page.tick_period() <= SCAN_POLL_INTERVAL);
            assert!(std::time::Instant::now() < deadline);
            page.tick();
            std::thread::yield_now();
        }
        assert!(!page.wants_ticks());
        assert_eq!(page.line.text(), "cd plans/");
        page.command_key(&key("/"));
        assert_eq!(page.line.text(), "cd plans/", "`/` accepts the directory");
        page.command_key(&key("/"));
        assert_eq!(page.line.text(), "cd plans//");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_complete_the_pickers_own_command_and_forget_when_the_line_closes() {
        let (mut page, _) = closing_page();
        page.search_key(&key("escape"));
        page.normal_key(&key(":"));
        page.command_key(&key("u"));
        page.command_key(&key("tab"));
        assert_eq!(page.line.text(), UNSENT_COMMAND);
        page.command_key(&key("escape"));
        page.normal_key(&key(":"));
        page.command_key(&key("tab"));
        assert!(page.completer.popup(page.line.text()).is_some());
        page.command_key(&key("shift+tab"));
        assert_eq!(page.line.text(), "");
        page.command_key(&key("escape"));
        assert!(page.completer.popup("").is_none());
        assert_eq!(page.mode, PickerMode::Normal);
    }

    #[test]
    fn should_edit_the_query_at_the_cursor() {
        let mut line = QueryLine::default();
        line.insert("foo bar");
        assert_eq!(line.cursor(), 7);
        assert_eq!(line.edit(&key("home")), Edit::Cursor);
        assert_eq!(line.cursor(), 0);
        assert_eq!(line.edit(&key("ctrl+e")), Edit::Cursor);
        assert_eq!(line.cursor(), 7);
        assert_eq!(line.edit(&key("alt+b")), Edit::Cursor);
        assert_eq!(line.cursor(), 4);
        assert!(line.insert("!"));
        assert_eq!(line.text(), "foo !bar");
        assert_eq!(line.edit(&key("ctrl+backspace")), Edit::Text);
        assert_eq!(line.text(), "foo bar");
        assert_eq!(line.cursor(), 4);
        assert_eq!(line.edit(&key("ctrl+w")), Edit::Text);
        assert_eq!(line.text(), "bar");
        assert_eq!(line.cursor(), 0);
    }

    #[test]
    fn should_move_and_delete_by_words_in_the_query() {
        let mut line = QueryLine::default();
        line.insert("one two three");
        assert_eq!(line.edit(&key("ctrl+left")), Edit::Cursor);
        assert_eq!(line.cursor(), 8);
        assert_eq!(line.edit(&key("ctrl+left")), Edit::Cursor);
        assert_eq!(line.cursor(), 4);
        assert_eq!(line.edit(&key("ctrl+right")), Edit::Cursor);
        assert_eq!(line.cursor(), 7);
        assert_eq!(line.edit(&key("ctrl+k")), Edit::Text);
        assert_eq!(line.text(), "one two");
        assert_eq!(line.edit(&key("ctrl+u")), Edit::Text);
        assert_eq!(line.text(), "");
        assert_eq!(line.cursor(), 0);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("limpid-picker-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Directories for one test: recents, the cache and the delivery cutoff
    /// all live under `dir`, never in the user's own.
    fn isolated_paths(dir: &Path) -> Paths {
        Paths {
            home: None,
            config: Some(dir.join("config")),
            cache: Some(dir.join("cache")),
            data: Some(dir.join("data")),
        }
    }

    /// Delivery recording started `days` ago.
    fn set_cutoff(paths: &Paths, days: u64) -> std::time::SystemTime {
        let at = std::time::SystemTime::now() - Duration::from_secs(days * 86_400);
        let since = delivery_log::since_path(paths).unwrap();
        std::fs::create_dir_all(since.parent().unwrap()).unwrap();
        std::fs::write(&since, delivery_log::utc_timestamp(at) + "\n").unwrap();
        delivery_log::parse_utc_timestamp(&delivery_log::utc_timestamp(at)).unwrap()
    }

    /// An agent page `stem` in the cache, with `feedback` saved beside it.
    /// Returns its path and the page its feedback is for.
    fn cached_page(paths: &Paths, stem: &str, feedback: Option<&str>) -> (PathBuf, FeedbackPage) {
        let cache = paths.cache_dir().unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        let markdown = cache.join(format!("{stem}.md"));
        std::fs::write(&markdown, "# Answer\n").unwrap();
        std::fs::write(
            cache.join(format!("{stem}.meta.json")),
            format!(r#"{{"agent":"claude","session_id":"s","title":"Title of {stem}"}}"#),
        )
        .unwrap();
        if let Some(text) = feedback {
            let mut saved = limpid_core::replies::AgentReplies::default();
            saved.replies.insert("q1".into(), text.into());
            saved
                .save(&limpid_core::replies::sidecar_path(&markdown))
                .unwrap();
        }
        let request = FeedbackPage::with_sidecar(markdown.clone());
        (markdown, request)
    }

    fn age_feedback(request: &FeedbackPage, days: u64) {
        std::fs::File::options()
            .write(true)
            .open(limpid_core::replies::sidecar_path(&request.path))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(days * 86_400))
            .unwrap();
    }

    fn record_attempt(request: &FeedbackPage, via: limpid_core::replies::DeliveryVia, ago: u64) {
        let at = std::time::SystemTime::now() - Duration::from_secs(ago);
        delivery_log::write_last_delivery(
            request,
            &delivery_log::LastDelivery {
                at: delivery_log::utc_timestamp(at),
                via,
                error: (via == limpid_core::replies::DeliveryVia::None)
                    .then(|| "socket gone".to_owned()),
            },
        )
        .unwrap();
    }

    /// A picker over `recent`, reading everything from `paths`.
    fn recents_picker(paths: &Paths, recent: Vec<PathBuf>) -> PickerPage {
        let mut page = test_page(Box::new(|_| {}));
        page.paths = paths.clone();
        page.infos = page_infos(&recent, paths);
        page.recent = recent;
        page.rebuild();
        page
    }

    fn mark_of(page: &PickerPage, path: &Path) -> Option<(String, MarkTone)> {
        let entry = page
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .expect("the page has a row");
        delivery_mark(entry.info.as_ref()?.delivery.as_ref(), turns::unix_now())
    }

    #[test]
    fn should_mark_a_recents_row_unsent_when_its_feedback_was_never_delivered() {
        let dir = scratch("mark-unsent");
        let paths = isolated_paths(&dir);
        set_cutoff(&paths, 3);
        let (page_path, _) = cached_page(&paths, "claude-a", Some("yes"));

        let page = recents_picker(&paths, vec![page_path.clone()]);

        assert_eq!(
            mark_of(&page, &page_path),
            Some(("unsent".into(), MarkTone::Accent))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_mark_a_recents_row_failed_when_the_last_delivery_reached_no_agent() {
        let dir = scratch("mark-failed");
        let paths = isolated_paths(&dir);
        set_cutoff(&paths, 3);
        let (page_path, request) = cached_page(&paths, "claude-a", Some("yes"));
        record_attempt(&request, limpid_core::replies::DeliveryVia::None, 60);
        // A failed attempt shows even when the feedback predates the cutoff.
        age_feedback(&request, 30);

        let page = recents_picker(&paths, vec![page_path.clone()]);

        assert_eq!(
            mark_of(&page, &page_path),
            Some(("failed".into(), MarkTone::Error))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_show_sent_with_a_relative_time_after_a_successful_delivery() {
        let dir = scratch("mark-sent");
        let paths = isolated_paths(&dir);
        set_cutoff(&paths, 3);
        let (page_path, request) = cached_page(&paths, "claude-a", Some("yes"));
        limpid_core::replies::record_delivered(&request).unwrap();
        record_attempt(&request, limpid_core::replies::DeliveryVia::Socket, 4 * 60);

        let page = recents_picker(&paths, vec![page_path.clone()]);

        assert_eq!(
            mark_of(&page, &page_path),
            Some(("sent 4m ago".into(), MarkTone::Muted))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_show_no_mark_for_a_page_older_than_the_cutoff_with_no_delivery_attempt() {
        let dir = scratch("mark-historical");
        let paths = isolated_paths(&dir);
        set_cutoff(&paths, 3);
        let (page_path, request) = cached_page(&paths, "claude-a", Some("old"));
        age_feedback(&request, 30);

        let page = recents_picker(&paths, vec![page_path.clone()]);

        assert_eq!(mark_of(&page, &page_path), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_show_no_mark_for_a_page_without_feedback() {
        let dir = scratch("mark-none");
        let paths = isolated_paths(&dir);
        set_cutoff(&paths, 3);
        let (page_path, _) = cached_page(&paths, "claude-a", None);
        let plain = dir.join("notes.md");
        std::fs::write(&plain, "# Notes\n").unwrap();

        let page = recents_picker(&paths, vec![page_path.clone(), plain.clone()]);

        assert_eq!(mark_of(&page, &page_path), None);
        assert_eq!(mark_of(&page, &plain), None, "a plain file has no info");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_word_the_sent_mark_without_a_time_when_no_attempt_was_recorded() {
        assert_eq!(
            delivery_mark(Some(&DeliveryState::Sent { at: None }), 0),
            Some(("sent".into(), MarkTone::Muted))
        );
        assert_eq!(delivery_mark(None, 0), None);
        let now = turns::unix_now();
        let yesterday = std::time::UNIX_EPOCH + Duration::from_secs((now - 30 * 3600) as u64);
        assert_eq!(
            delivery_mark(
                Some(&DeliveryState::Sent {
                    at: Some(yesterday)
                }),
                now
            ),
            Some(("sent yesterday".into(), MarkTone::Muted))
        );
    }

    #[test]
    fn should_list_unsent_pages_older_than_the_recents_limit_under_unsent() {
        let dir = scratch("unsent-command");
        let paths = isolated_paths(&dir);
        set_cutoff(&paths, 3);
        let (failed, failed_request) = cached_page(&paths, "claude-failed", Some("no"));
        record_attempt(
            &failed_request,
            limpid_core::replies::DeliveryVia::None,
            600,
        );
        age_feedback(&failed_request, 10);
        let (fresh, _) = cached_page(&paths, "claude-fresh", Some("yes"));
        let (_, historical) = cached_page(&paths, "claude-historical", Some("old"));
        age_feedback(&historical, 30);
        let (_, delivered) = cached_page(&paths, "claude-delivered", Some("sent"));
        limpid_core::replies::record_delivered(&delivered).unwrap();
        cached_page(&paths, "claude-quiet", None);
        // Recents hold none of them: they fell off long ago.
        let chosen = Rc::new(RefCell::new(None));
        let sink = chosen.clone();
        let mut page = test_page(Box::new(move |path| *sink.borrow_mut() = Some(path)));
        page.paths = paths.clone();
        page.search_key(&key("escape"));

        run_typed(&mut page, "unsent");

        let listed: Vec<PathBuf> = page
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        assert_eq!(
            listed,
            vec![fresh.clone(), failed.clone()],
            "newest feedback first"
        );
        let cli: Vec<PathBuf> = delivery_log::unsent_pages(
            &paths.cache_dir().unwrap(),
            page_meta::delivery_cutoff(&paths),
        )
        .unwrap()
        .into_iter()
        .map(|unsent| unsent.page)
        .collect();
        assert_eq!(listed, cli, "exactly what limpid-core unsent lists");
        assert_eq!(page.heading(), "Unsent feedback");
        assert_eq!(page.status_text(), "2 unsent");
        assert_eq!(mark_of(&page, &fresh).unwrap().0, "unsent");
        assert_eq!(mark_of(&page, &failed).unwrap().0, "failed");
        assert_eq!(page.entries[1].label, "Title of claude-failed");

        page.normal_key(&key("j"));
        page.normal_key(&key("enter"));
        assert_eq!(
            *chosen.borrow(),
            Some(Some(failed)),
            "opens like a recents row"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_say_no_unsent_feedback_when_unsent_finds_nothing() {
        let dir = scratch("unsent-empty");
        let paths = isolated_paths(&dir);
        set_cutoff(&paths, 3);
        cached_page(&paths, "claude-quiet", None);
        let mut page = test_page(Box::new(|_| {}));
        page.paths = paths;
        page.search_key(&key("escape"));

        run_typed(&mut page, "unsent");

        assert!(page.entries.is_empty());
        assert_eq!(page.empty_message(), "No unsent feedback.");
        assert_eq!(page.status_text(), "0 unsent");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_say_no_unsent_feedback_when_the_cache_does_not_exist() {
        let dir = scratch("unsent-no-cache");
        let mut page = test_page(Box::new(|_| {}));
        page.paths = isolated_paths(&dir);
        page.search_key(&key("escape"));

        run_typed(&mut page, "unsent");

        assert_eq!(page.empty_message(), "No unsent feedback.");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_report_why_when_unsent_has_no_cache_directory() {
        let mut page = test_page(Box::new(|_| {}));
        page.search_key(&key("escape"));

        run_typed(&mut page, "unsent");

        assert!(page.unsent.is_none(), "the recents stay");
        assert!(
            page.status_text().contains("cache directory"),
            "{}",
            page.status_text()
        );
    }

    #[test]
    fn should_return_to_recents_when_escape_or_backspace_on_an_empty_query_leaves_unsent() {
        let dir = scratch("unsent-leave");
        let paths = isolated_paths(&dir);
        set_cutoff(&paths, 3);
        cached_page(&paths, "claude-fresh", Some("yes"));
        let mut page = test_page(Box::new(|_| {}));
        page.paths = paths;
        page.search_key(&key("escape"));
        let recents: Vec<PathBuf> = page
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();

        run_typed(&mut page, "unsent");
        assert_eq!(page.entries.len(), 1);
        page.normal_key(&key("escape"));
        let shown: Vec<PathBuf> = page
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        assert_eq!(shown, recents, "escape returns to the normal list");
        assert_eq!(page.heading(), "Recents");

        run_typed(&mut page, "unsent");
        page.normal_key(&key("/"));
        page.search_key(&key("t"));
        assert_eq!(page.entries.len(), 1, "the query searches the unsent pages");
        page.search_key(&key("backspace"));
        assert!(page.unsent.is_some(), "emptying the query stays");
        page.search_key(&key("backspace"));
        assert!(page.unsent.is_none(), "backspace on an empty query leaves");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_search_unsent_pages_by_title_when_typing() {
        let dir = scratch("unsent-search");
        let paths = isolated_paths(&dir);
        set_cutoff(&paths, 3);
        let (alpha, _) = cached_page(&paths, "claude-alpha", Some("a"));
        cached_page(&paths, "claude-beta", Some("b"));
        let mut page = test_page(Box::new(|_| {}));
        page.paths = paths;
        page.search_key(&key("escape"));
        run_typed(&mut page, "unsent");
        page.normal_key(&key("/"));
        for character in "alpha".chars() {
            page.search_key(&key(&character.to_string()));
        }

        let listed: Vec<PathBuf> = page
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        assert_eq!(listed, vec![alpha]);
        assert_eq!(page.status_text(), "1 of 2");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_make_a_markdown_file_its_own_source_when_building_the_handoff() {
        let dir = scratch("markdown");
        let file = dir.join("notes.md");
        std::fs::write(&file, "# Notes\n").unwrap();
        let handoff = handoff_for(&file, Scheme::Light).unwrap();
        let canonical = limpid_platform::files::canonical(file).unwrap();
        assert_eq!(handoff.path, canonical);
        assert_eq!(handoff.source, Some(canonical));
        assert!(handoff.source_hash.is_some());
        assert!(handoff.source_backed);
        assert_eq!(handoff.theme, Scheme::Light);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_keep_feedback_beside_the_page_when_it_is_an_agent_page() {
        let dir = scratch("agent");
        let page = dir.join("claude-1.md");
        std::fs::write(&page, "x\n").unwrap();
        std::fs::write(dir.join("claude-1.meta.json"), r#"{"agent":"claude"}"#).unwrap();
        let handoff = handoff_for(&page, Scheme::Dark).unwrap();
        assert_eq!(handoff.path, limpid_platform::files::canonical(page).unwrap());
        assert_eq!(handoff.source, None);
        assert!(!handoff.source_backed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_point_at_a_browser_when_the_file_is_html_even_beside_an_agent_page() {
        let dir = scratch("plain-html");
        for name in ["page.html", "page.htm", "PAGE.HTML"] {
            let path = dir.join(name);
            std::fs::write(&path, "<p>x</p>").unwrap();
            std::fs::write(path.with_extension("md"), "x\n").unwrap();
            std::fs::write(path.with_extension("meta.json"), r#"{"agent":"pi"}"#).unwrap();
            let error = handoff_for(&path, Scheme::Dark).unwrap_err();
            assert!(error.contains(name), "{error}");
            assert!(error.ends_with(PLAIN_HTML), "{error}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_stack_the_preview_under_the_rows_when_the_window_is_narrower_than_900_px() {
        let area = Rect::new(10.0, 100.0, 1000.0, 600.0);
        let (rows, preview) = split_rows_and_preview(area, 1200.0, 1.0);
        assert_eq!(rows.y, preview.y, "side by side");
        assert!(preview.x > rows.right());
        assert!((rows.w - (1000.0 - 12.0) * 0.38).abs() < 0.01, "{}", rows.w);
        assert!((preview.right() - area.right()).abs() < 0.01);

        // 1600 device pixels at scale 2 is 800 logical: narrower than 900.
        let wide_device = Rect::new(0.0, 0.0, 1600.0, 1200.0);
        let (rows, preview) = split_rows_and_preview(wide_device, 800.0, 2.0);
        assert_eq!(rows.x, preview.x, "stacked");
        assert_eq!(rows.w, preview.w);
        assert!(preview.y > rows.bottom());
        assert!((preview.bottom() - wide_device.bottom()).abs() < 0.01);
        assert_eq!(
            split_rows_and_preview(area, 899.9, 1.0).0.w,
            area.w,
            "899.9 logical px stacks"
        );
        assert_ne!(split_rows_and_preview(area, 900.0, 1.0).0.w, area.w);
    }

    #[test]
    fn should_report_an_error_when_the_file_cannot_be_read() {
        let error = handoff_for(Path::new("/no/such/notes.md"), Scheme::Dark).unwrap_err();
        assert!(error.contains("/no/such/notes.md"), "{error}");
    }
}
