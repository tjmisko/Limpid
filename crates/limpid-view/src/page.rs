//! The document page: parses Markdown into a [`Doc`], lays it out lazily and
//! paints the visible part. Owns the scroll position and re-lays out on
//! resize and scale changes, keeping the block at the top of the window. Keys
//! go to [`Nav`], which moves the cursor, searches, yanks and runs commands.

use self::load::{Input, Loader, Waker};
pub mod empty;
mod mouse;
pub mod overlay;
mod responses;
mod special_yank;
mod top_bar;
use self::{
    overlay::{Overlay, OverlayDone},
    responses::ResponseSearch,
};
use crate::{
    feedback::{
        Feedback, FeedbackHandle, Focus,
        review::{self, ReviewKey},
    },
    goto_file::{self, FileRefsFinder, Opener, SpawnOpener, TargetFinder},
    layout::{Layout, LayoutOptions, boxes::default_env, lay_out_in, rail::RailFollow},
    nav::{
        self, ActionResult, Bands, CloseKind, Io, Nav, NavOptions, NoActions, PageActions,
        Position, Request, ZoomStep,
        command::{BufferCommand, ListKind, PickScope},
        complete::{self, PathBase},
        cursor::{self, Env, StopKind},
        help,
        keymap::{KeyInput, Keymap},
        path_bar::{self, PathLabel},
        search, selection_tint, status,
        yank::{Clipboard, NoClipboard, Paste, SystemClipboard},
    },
    paint::Canvas,
    picker::{self, FixedList},
    shell::{self, Shell},
    text::Fonts,
    theme::Theme,
    window::{Page, PointerEvent, TICK_INTERVAL, WindowRequest},
};
use limpid_core::{
    doc::{Block, BlockKind, Doc, Mode, parse},
    file_refs::Target,
    page_meta,
    settings::{RailMode, Settings, ViewTheme},
    transport::{Handoff, Scheme},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use winit::{
    event::{ElementState, Ime, KeyEvent},
    keyboard::{Key, ModifiersState},
};

pub type SharedFonts = Rc<RefCell<Fonts>>;

/// The theme for `scheme` with the `[view]` and `[style]` settings applied.
/// `view.theme` other than `auto` overrides `scheme`.
pub fn theme_for(settings: &Settings, scheme: Scheme) -> Theme {
    let view = &settings.view;
    let scheme = match view.theme {
        ViewTheme::Auto => scheme,
        ViewTheme::Dark => Scheme::Dark,
        ViewTheme::Light => Scheme::Light,
    };
    let mut theme = Theme::from_settings(settings, scheme);
    if settings.style.line_height.is_none()
        && view.line_height.is_finite()
        && view.line_height > 0.0
    {
        theme.line_height = view.line_height;
    }
    if settings.style.content_width.is_none() && view.content_width > 0 {
        theme.content_width = view.content_width as f32;
    }
    if view.rail_width > 0 {
        theme.rail_width = view.rail_width as f32;
    }
    if view.scroll_fraction.is_finite() && view.scroll_fraction > 0.0 {
        theme.scroll_fraction = view.scroll_fraction.min(1.0);
    }
    if !view.font.trim().is_empty() {
        theme.families.sans = view.font.trim().to_owned();
    }
    if !view.mono_font.trim().is_empty() {
        theme.families.mono = view.mono_font.trim().to_owned();
    }
    theme
}

pub fn options_for(settings: &Settings) -> LayoutOptions {
    LayoutOptions {
        code_wrap: settings.view.code_wrap,
        rail: settings.view.rail,
        contents_open: false,
    }
}

/// Whether the sidecar meta of the page at `path` marks it as imported over
/// the bridge.
fn is_remote_page(path: &Path) -> bool {
    remote_meta(path).is_some()
}

/// The `remote` entry of the sidecar meta of the page at `path`.
fn remote_meta(path: &Path) -> Option<serde_json::Value> {
    let bytes = std::fs::read(path.with_extension("meta.json")).ok()?;
    let meta = serde_json::from_slice::<serde_json::Value>(&bytes).ok()?;
    meta.get("remote")
        .filter(|remote| !remote.is_null())
        .cloned()
}

/// What the path bar says of the page at `path`: the file itself, after the
/// title and project of an agent page, except for a page imported over the
/// bridge, whose file is on another machine.
fn path_label_of(path: &Path) -> PathLabel {
    let Some(remote) = remote_meta(path) else {
        let home = limpid_platform::dirs::home();
        let label = PathLabel::of_file(path, home.as_deref());
        return match page_meta::page_info(path, home.as_deref()) {
            Some(info) => label.with_about(&info.title, info.project.as_deref()),
            None => label,
        };
    };
    let text = |key: &str| remote.get(key).and_then(serde_json::Value::as_str);
    PathLabel::of_remote(text("instance"), text("page_id"))
}

/// How the page named by `handoff` is parsed. An agent page (see
/// [`page_meta::is_agent_page`]) has no source file
/// of its own, and its raw HTML is the agent's output, shown as text. Anything
/// else is a user's file.
pub fn mode_for(handoff: &Handoff) -> Mode {
    if handoff.source.is_some() {
        return Mode::File;
    }
    if page_meta::is_agent_page(&handoff.path) {
        Mode::Agent
    } else {
        Mode::File
    }
}

/// The document's own title, else `fallback`.
fn title_of(doc: &Doc, fallback: &str) -> String {
    doc.title
        .clone()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

/// How often a page that waits for its parse looks for the result when
/// nothing wakes the event loop.
const LOAD_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// How often a page with a `:!` command running looks for its output.
const SHELL_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Names each `:!` output page, so two that finish together do not collide.
static SHELL_PAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// One wheel notch scrolls this many body lines.
const WHEEL_LINES: f32 = 3.0;

/// Inputs the layout was built for; a change throws it away.
#[derive(Debug, Clone, Copy, PartialEq)]
struct LayoutKey {
    width: f32,
    scale: f32,
}

/// Closes windows on the page's behalf. The window owner implements it; a page
/// without one cannot close itself.
pub trait Closer {
    /// Returns false when the request cannot be honoured.
    fn close(&self, kind: CloseKind) -> bool;
    /// Show `handoff` in a new window. Returns false when unsupported.
    fn open(&self, _handoff: &Handoff) -> bool {
        false
    }
    /// Whether this window was asked to close.
    fn closing(&self) -> bool {
        false
    }
}

/// Keeps the zoom a page settles on for windows opened later.
pub trait ZoomMemory {
    fn remember(&self, _zoom: f32) {}
}

/// Remembers nothing; the default for pages that do not persist zoom.
pub struct NoZoomMemory;

impl ZoomMemory for NoZoomMemory {}

/// Where a reload keeps the top of the viewport: the block that was there,
/// found again by its text, and how far below its top the viewport sat (CSS
/// px).
#[derive(Debug, Clone, PartialEq)]
struct SourceAnchor {
    index: usize,
    text: String,
    offset_css: f32,
}

/// The trimmed source of top-level block `index`.
fn block_text(doc: &Doc, index: usize) -> Option<&str> {
    let block = doc.blocks.get(index)?;
    Some(doc.source.get(block.src.clone())?.trim())
}

/// The block of `doc` with the same text as `text`, nearest to `near`; else
/// `near` itself (clamped), for a block that was edited.
fn find_block_like(doc: &Doc, text: &str, near: usize) -> Option<usize> {
    let last = doc.blocks.len().checked_sub(1)?;
    let near = near.min(last);
    for distance in 0..=last {
        let below = near.checked_sub(distance);
        let above = near + distance;
        for candidate in [below, (above <= last).then_some(above)]
            .into_iter()
            .flatten()
        {
            if block_text(doc, candidate) == Some(text) {
                return Some(candidate);
            }
        }
    }
    Some(near)
}

/// A sideways scroll offset kept across a rebuild of the layout, for the
/// block that was scrolled: found again by its text, its place among the
/// blocks with the same text, and how many there are. A block whose text
/// changed, or one of several identical blocks when the count changed, is not
/// found, so an offset never lands on the wrong block.
#[derive(Debug, Clone, PartialEq)]
struct KeptScroll {
    text: String,
    occurrence: usize,
    of: usize,
    em: f32,
}

/// The source ranges of every code block and table of `blocks`, at any depth,
/// in document order.
fn scroller_sources(blocks: &[Block], out: &mut Vec<Range<usize>>) {
    for block in blocks {
        match &block.kind {
            BlockKind::Code { .. } | BlockKind::Table { .. } => out.push(block.src.clone()),
            BlockKind::Quote { blocks, .. } | BlockKind::FootnoteDef { blocks, .. } => {
                scroller_sources(blocks, out)
            }
            BlockKind::List { items, .. } => {
                for item in items {
                    scroller_sources(&item.blocks, out);
                }
            }
            _ => {}
        }
    }
}

/// Name the blocks of `doc` that `offsets` (ems, by source range) belong to.
fn keep_scrolls(doc: &Doc, offsets: Vec<(Range<usize>, f32)>) -> Vec<KeptScroll> {
    if offsets.is_empty() {
        return Vec::new();
    }
    let mut sources = Vec::new();
    scroller_sources(&doc.blocks, &mut sources);
    let text_of = |src: &Range<usize>| doc.source.get(src.clone()).map(str::trim);
    offsets
        .into_iter()
        .filter_map(|(src, em)| {
            let text = text_of(&src)?;
            let same = |other: &&Range<usize>| text_of(other) == Some(text);
            let at = sources.iter().position(|other| *other == src)?;
            Some(KeptScroll {
                text: text.to_owned(),
                occurrence: sources[..at].iter().filter(same).count(),
                of: sources.iter().filter(same).count(),
                em,
            })
        })
        .collect()
}

/// Where each of `kept` is in `doc`, by source range.
fn find_kept_scrolls(doc: &Doc, kept: &[KeptScroll]) -> HashMap<Range<usize>, f32> {
    if kept.is_empty() {
        return HashMap::new();
    }
    let mut sources = Vec::new();
    scroller_sources(&doc.blocks, &mut sources);
    let mut found = HashMap::new();
    for entry in kept {
        let same: Vec<&Range<usize>> = sources
            .iter()
            .filter(|src| {
                doc.source.get((*src).clone()).map(str::trim) == Some(entry.text.as_str())
            })
            .collect();
        if same.len() == entry.of
            && let Some(src) = same.get(entry.occurrence)
        {
            found.insert((*src).clone(), entry.em);
        }
    }
    found
}

/// Which kind of input moved last: a key press or the pointer. The rail
/// follows the focused block after a key and the scroll position after the
/// pointer, and the focus look quiets down while the pointer leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMode {
    #[default]
    Keyboard,
    Mouse,
}

/// The file `:e` names: `~` is the home directory, and a relative path is
/// found from the window's working directory `cwd`, else beside the page
/// shown.
fn expand_path(typed: &str, cwd: &Path, beside: Option<&Path>) -> PathBuf {
    let home = limpid_platform::dirs::home();
    let path = crate::paths::expand_home(typed.trim(), home.as_deref());
    if path.is_absolute() {
        return path;
    }
    let from_cwd = cwd.join(&path);
    if from_cwd.exists() {
        return from_cwd;
    }
    match beside.and_then(Path::parent) {
        Some(dir) if dir.join(&path).exists() => dir.join(&path),
        _ => from_cwd,
    }
}

pub struct DocPage {
    title: String,
    /// The window title when the document has no title of its own.
    fallback_title: String,
    mode: Mode,
    doc: Doc,
    theme: Theme,
    /// The colour scheme the page was opened in. `view.theme` can override it.
    opened_scheme: Scheme,
    base_font_size: f32,
    zoom: f32,
    options: LayoutOptions,
    /// The page was imported over the bridge; images may not read local files.
    remote_page: bool,
    input_mode: InputMode,
    mouse: mouse::Mouse,
    // The right-click menu, when one is open.
    menu: Option<mouse::ContextMenu>,
    /// The `ctrl+y` menu, if it is open.
    special_yank: Option<nav::special_yank::Menu>,
    settings: Settings,
    path: Option<PathBuf>,
    /// Whether the bar along the top names the file; the window decides,
    /// and every page of it is told.
    path_bar: bool,
    /// What the bar says, for a page that is a file.
    path_label: Option<PathLabel>,
    /// Rows the path bar took at the last paint; the pointer is measured
    /// from below them.
    top_rows: u32,
    /// The bar was just shown or hidden: the next paint moves the document
    /// so that the same text stays where it is on screen.
    path_bar_shifting: bool,
    /// The window's working directory, where `:e`, `:open` and `:!` start.
    working_dir: PathBuf,
    fonts: SharedFonts,
    layout: Option<Layout>,
    laid_for: Option<LayoutKey>,
    /// The percentage the status bar shows, steadied against the layout
    /// settling as the reader scrolls.
    progress: crate::nav::progress::Steady,
    scale: f32,
    scroll: f32,
    viewport_width: f32,
    /// Height of the area the document shows in, device pixels (the canvas
    /// less the status bar).
    viewport_height: f32,
    modifiers: ModifiersState,
    nav: Nav,
    actions: Box<dyn PageActions>,
    clipboard: Box<dyn Clipboard>,
    mouse_clipboard: Box<dyn Clipboard>,
    /// What Ctrl-v on the `:` and `/` prompts reads.
    paste: Box<dyn Paste>,
    /// The `:` line's earlier lines.
    command_history: Box<dyn crate::nav::history::CommandHistory>,
    closer: Option<Rc<dyn Closer>>,
    zoom_memory: Box<dyn ZoomMemory>,
    /// Paint the focus band, search highlights and status bar.
    chrome: bool,
    pending_anchor: Option<SourceAnchor>,
    /// Sideways scroll offsets waiting for the layout to be built again.
    kept_scrolls: Vec<KeptScroll>,
    clock: Instant,
    /// Replies, comments and the editor box, when the page takes feedback.
    feedback: Option<Rc<RefCell<Feedback>>>,
    /// The blocks parsed from the source, before feedback is spliced in.
    base_blocks: Vec<Block>,
    /// Scroll the cursor into view at the next paint.
    reveal_cursor: bool,
    /// Parses Markdown off the UI thread.
    loader: Loader,
    /// `:!` commands running in the user's shell.
    shell: Shell,
    /// `:open`, `:recent` and `:ls`: the picker, drawn over this document.
    overlay: Overlay,
    /// The search for the session's responses that `?` starts.
    responses: ResponseSearch,
    /// `gf`: how targets are found and external files opened.
    finder: Box<dyn TargetFinder>,
    opener: Box<dyn Opener>,
    /// The files the `gf` picker is showing, by row.
    goto_targets: Vec<Target>,
    /// What the page asks of its window; taken with [`Page::take_requests`].
    outbox: Vec<WindowRequest>,
    /// The last status message, carried to the next buffer when this one
    /// closes.
    last_message: Option<String>,
    /// Where `ctrl+o` or `ctrl+i` put the cursor, applied at the next paint
    /// once the document is laid out.
    pending_position: Option<Position>,
    /// The first document has not arrived yet; the page shows its background.
    loading: bool,
    /// Parses made on the calling thread (the loader counts the others).
    sync_parses: usize,
}

/// The outlines of focus: code, diagrams and tables in `edge`, a question
/// in teal, and everything special inside a visual selection in teal.
fn paint_outlines(
    canvas: &mut Canvas,
    layout: &Layout,
    theme: &Theme,
    bands: &Bands,
    visual: bool,
    mouse: bool,
    scroll: f32,
) {
    let teal = theme.teal;
    if visual {
        for (kind, rect) in &bands.outlined {
            cursor::paint_outline(canvas, layout, *kind, *rect, scroll, teal);
        }
        return;
    }
    let Some(focus) = bands.focus else {
        return;
    };
    let edge = if mouse {
        theme.focus_edge_faint
    } else {
        theme.focus_edge
    };
    match bands.focus_kind {
        StopKind::Special | StopKind::Note => {
            cursor::paint_outline(canvas, layout, bands.focus_kind, focus, scroll, edge)
        }
        StopKind::Question => {
            cursor::paint_outline(canvas, layout, bands.focus_kind, focus, scroll, teal)
        }
        StopKind::Text | StopKind::Heading => {}
    }
}

/// Write a finished `:!` command's output as a Markdown page.
fn write_shell_page(run: &shell::Run) -> Option<PathBuf> {
    let serial = SHELL_PAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("limpid-shell-{}-{serial}.md", std::process::id()));
    let mut page = format!("# `!{}`\n\n", run.command);
    if !run.success {
        page.push_str("Command failed.\n\n");
    }
    let output = if run.output.trim().is_empty() {
        "(no output)\n"
    } else {
        &run.output
    };
    page.push_str(&fence(output));
    std::fs::write(&path, page).ok()?;
    Some(path)
}

/// Wrap `text` in a backtick fence longer than any run of backticks in it.
fn fence(text: &str) -> String {
    let longest = text
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let marker = "`".repeat(longest.max(2) + 1);
    let mut fenced = String::new();
    fenced.push_str(&marker);
    fenced.push_str("text\n");
    fenced.push_str(text);
    if !text.ends_with('\n') {
        fenced.push('\n');
    }
    fenced.push_str(&marker);
    fenced.push('\n');
    fenced
}

impl DocPage {
    pub fn open(
        path: &Path,
        settings: &Settings,
        scheme: Scheme,
        fonts: SharedFonts,
    ) -> Result<Self, String> {
        Self::open_as(path, settings, scheme, fonts, Mode::File)
    }

    /// [`DocPage::open`], parsing in `mode`.
    pub fn open_as(
        path: &Path,
        settings: &Settings,
        scheme: Scheme,
        fonts: SharedFonts,
        mode: Mode,
    ) -> Result<Self, String> {
        Keymap::new(&settings.view.keys)?;
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "limpid".to_owned());
        let page = Self::from_source(
            &String::from_utf8_lossy(&bytes),
            stem,
            settings,
            scheme,
            fonts,
        );
        Ok(page.with_mode(mode).interactive(Some(path.to_path_buf())))
    }

    /// Open `path` without reading it here: the page starts empty, the file is
    /// read and parsed on a worker thread, and `waker` is called when the
    /// document is ready. What a window uses; [`DocPage::open`] is the
    /// synchronous twin that snapshots and tests use.
    pub fn open_async(
        path: &Path,
        settings: &Settings,
        scheme: Scheme,
        fonts: SharedFonts,
        mode: Mode,
        waker: Option<Waker>,
    ) -> Result<Self, String> {
        let loader = Loader::new(mode, settings).with_waker(waker);
        Self::open_async_with(path, settings, scheme, fonts, loader)
    }

    /// [`DocPage::open_async`] with a prepared [`Loader`] (its mode is the
    /// page's mode), so tests can slow the parser down.
    pub fn open_async_with(
        path: &Path,
        settings: &Settings,
        scheme: Scheme,
        fonts: SharedFonts,
        mut loader: Loader,
    ) -> Result<Self, String> {
        Keymap::new(&settings.view.keys)?;
        // A missing file is an error now, not a blank window.
        std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "limpid".to_owned());
        let mut page = Self::from_source("", stem, settings, scheme, fonts);
        page.mode = loader.mode();
        page.loading = true;
        loader.start(Input::File(path.to_path_buf()));
        page.loader = loader;
        Ok(page.interactive(Some(path.to_path_buf())))
    }

    /// Parse in `mode` from now on, and parse the current text again if that
    /// changes what it means.
    pub fn with_mode(mut self, mode: Mode) -> Self {
        if mode == self.mode {
            return self;
        }
        self.mode = mode;
        self.loader.set_mode(mode);
        self.sync_parses += 1;
        let source = std::mem::take(&mut self.doc.source);
        self.doc = parse(&source, mode, &self.settings);
        self.title = title_of(&self.doc, &self.fallback_title);
        self.adopt_document();
        self
    }

    /// The mode the page parses in.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// `fallback_title` names the window when the document has no title. The
    /// page has no status bar, focus band or clipboard until
    /// [`DocPage::interactive`] adds them.
    pub fn from_source(
        source: &str,
        fallback_title: String,
        settings: &Settings,
        scheme: Scheme,
        fonts: SharedFonts,
    ) -> Self {
        let mut page = Self::with_theme(
            source,
            fallback_title,
            settings,
            theme_for(settings, scheme),
            options_for(settings),
            fonts,
        );
        page.opened_scheme = scheme;
        page
    }

    /// Apply the `[style]` and `[view]` settings, keeping the zoom and the reading
    /// position. If the reader has resized or toggled the contents rail, it stays
    /// that way unless its own setting changed. Key bindings and the other config
    /// sections only apply to new windows. Returns whether anything changed.
    pub fn restyle(&mut self, settings: &Settings) -> bool {
        let mut theme = theme_for(settings, self.opened_scheme);
        let base_font_size = theme.font_size;
        theme.font_size = base_font_size * self.zoom;
        let old = &self.settings.view;
        if settings.view.rail_width == old.rail_width {
            theme.rail_width = self.theme.rail_width;
        }
        let mut options = self.options;
        if settings.view.rail != old.rail {
            options.rail = settings.view.rail;
        }
        options.code_wrap = settings.view.code_wrap;
        self.settings.style = settings.style.clone();
        self.settings.view = settings.view.clone();
        if theme == self.theme && options == self.options {
            return false;
        }
        self.theme = theme;
        self.base_font_size = base_font_size;
        self.options = options;
        self.laid_for = None;
        true
    }

    pub fn with_theme(
        source: &str,
        fallback_title: String,
        settings: &Settings,
        theme: Theme,
        options: LayoutOptions,
        fonts: SharedFonts,
    ) -> Self {
        let doc = parse(source, Mode::File, settings);
        let title = title_of(&doc, &fallback_title);
        let (nav, key_error) = match Nav::new(&settings.view.keys, NavOptions::default()) {
            Ok(nav) => (nav, None),
            Err(error) => (
                Nav::with_keymap(Keymap::defaults(), NavOptions::default()),
                Some(error),
            ),
        };
        let mut page = Self {
            title,
            fallback_title,
            mode: Mode::File,
            doc,
            opened_scheme: theme.scheme,
            base_font_size: theme.font_size,
            zoom: 1.0,
            theme,
            options,
            remote_page: false,
            input_mode: InputMode::default(),
            mouse: mouse::Mouse::default(),
            menu: None,
            special_yank: None,
            settings: settings.clone(),
            path: None,
            path_bar: settings.view.path_bar,
            path_label: None,
            top_rows: 0,
            path_bar_shifting: false,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            fonts,
            layout: None,
            laid_for: None,
            progress: crate::nav::progress::Steady::default(),
            scale: 1.0,
            scroll: 0.0,
            viewport_width: 0.0,
            viewport_height: 0.0,
            modifiers: ModifiersState::empty(),
            nav,
            actions: Box::new(NoActions),
            clipboard: Box::new(NoClipboard),
            mouse_clipboard: Box::new(NoClipboard),
            paste: Box::new(NoClipboard),
            command_history: Box::new(crate::nav::history::NoHistory),
            closer: None,
            zoom_memory: Box::new(NoZoomMemory),
            chrome: false,
            pending_anchor: None,
            kept_scrolls: Vec::new(),
            clock: Instant::now(),
            feedback: None,
            base_blocks: Vec::new(),
            reveal_cursor: false,
            loader: Loader::new(Mode::File, settings),
            shell: Shell::default(),
            overlay: Overlay::default(),
            responses: ResponseSearch::default(),
            finder: Box::new(FileRefsFinder),
            opener: Box::new(SpawnOpener),
            goto_targets: Vec::new(),
            outbox: Vec::new(),
            last_message: None,
            pending_position: None,
            loading: false,
            sync_parses: 1,
        };
        if let Some(error) = key_error {
            eprintln!("limpid-view: {error}");
            page.flash(format!("keys: {error}"));
        }
        page
    }

    /// Turn the page into what a window shows: the status bar, focus band and
    /// search highlights, and yanks that reach the system clipboard. `path` is
    /// the file `r` reloads.
    pub fn interactive(mut self, path: Option<PathBuf>) -> Self {
        self.chrome = true;
        self.clipboard = Box::new(SystemClipboard);
        self.mouse_clipboard = Box::new(SystemClipboard);
        self.paste = Box::new(SystemClipboard);
        // Tests that open pages this way must not touch the real file.
        #[cfg(not(test))]
        {
            self.command_history = Box::new(crate::nav::history::FileHistory::default());
        }
        self.remote_page = path.as_deref().is_some_and(is_remote_page);
        self.path_label = path.as_deref().map(path_label_of);
        self.path = path;
        self
    }

    pub fn with_chrome(mut self, chrome: bool) -> Self {
        self.chrome = chrome;
        self
    }

    pub fn with_actions(mut self, actions: Box<dyn PageActions>) -> Self {
        self.actions = actions;
        self
    }

    pub fn with_clipboard(mut self, clipboard: Box<dyn Clipboard>) -> Self {
        self.clipboard = clipboard;
        self
    }

    pub fn with_zoom_memory(mut self, memory: Box<dyn ZoomMemory>) -> Self {
        self.zoom_memory = memory;
        self
    }

    /// Start at `zoom`, clamped to the zoom range, without a flash or a
    /// call to the zoom memory.
    pub fn with_zoom(mut self, zoom: f32) -> Self {
        let (low, high) = self.nav.options.zoom_range;
        if !zoom.is_finite() {
            return self;
        }
        self.zoom = (zoom.clamp(low.min(high), high.max(low)) * 100.0).round() / 100.0;
        self.theme.font_size = self.base_font_size * self.zoom;
        self.laid_for = None;
        self
    }

    pub fn with_closer(mut self, closer: Box<dyn Closer>) -> Self {
        self.closer = Some(Rc::from(closer));
        self
    }

    /// Let the page take feedback: replies to questions and comments on
    /// blocks, written in the embedded editor and saved through `feedback`.
    /// Replies are subjects named after the document, so feedback follows the
    /// title as the heading arrives or changes.
    fn sync_feedback_title(&self) {
        if let Some(feedback) = &self.feedback {
            feedback.borrow_mut().set_title(self.title.clone());
        }
    }

    pub fn with_feedback(mut self, feedback: Feedback) -> Self {
        let shared = Rc::new(RefCell::new(feedback));
        self.actions = Box::new(FeedbackHandle(shared.clone()));
        self.feedback = Some(shared);
        self.sync_feedback_title();
        self.adopt_document();
        self
    }

    pub fn feedback(&self) -> Option<std::cell::Ref<'_, Feedback>> {
        self.feedback.as_ref().map(|feedback| feedback.borrow())
    }

    pub fn with_nav_options(mut self, options: NavOptions) -> Self {
        self.nav.options = options;
        self
    }

    pub fn nav(&self) -> &Nav {
        &self.nav
    }

    /// Whether the keyboard or the mouse moved last.
    pub fn input_mode(&self) -> InputMode {
        self.input_mode
    }

    pub fn doc(&self) -> &Doc {
        &self.doc
    }

    pub fn layout(&self) -> Option<&Layout> {
        self.layout.as_ref()
    }

    pub fn scroll(&self) -> f32 {
        self.scroll
    }

    pub fn set_input_mode(&mut self, mode: InputMode) {
        self.input_mode = mode;
        if mode == InputMode::Keyboard {
            self.mouse.interrupt();
        }
    }

    /// A wheel turn of `lines`, positive for a scroll down.
    fn wheel(&mut self, lines: f32) -> bool {
        self.scroll_by(lines * self.line_height() * WHEEL_LINES)
    }

    fn line_height(&self) -> f32 {
        self.theme.font_size * self.theme.line_height * self.scale
    }

    /// Scroll the viewport by `dy` device pixels, then move focus to a visible
    /// stop when the scroll pushed it off screen.
    fn scroll_by(&mut self, dy: f32) -> bool {
        self.with_nav(|nav, env, _| {
            let moved = env.set_scroll(*env.scroll + dy);
            let focused = nav.focus_visible(env);
            moved || focused
        })
        .unwrap_or(false)
    }

    /// Open or close the compact contents block shown in narrow windows.
    pub fn toggle_contents(&mut self) {
        self.options.contents_open = !self.options.contents_open;
        self.laid_for = None;
    }

    /// The font size after zoom, CSS px.
    pub fn font_size(&self) -> f32 {
        self.theme.font_size
    }

    /// How many top-level blocks have been laid out so far.
    pub fn laid_out_blocks(&self) -> usize {
        self.layout.as_ref().map_or(0, |layout| layout.blocks.len())
    }

    /// Milliseconds since the page was made, the clock status flashes use.
    pub fn elapsed_ms(&self) -> u64 {
        self.now_ms()
    }

    fn now_ms(&self) -> u64 {
        self.clock.elapsed().as_millis() as u64
    }

    pub fn flash(&mut self, text: impl Into<String>) {
        let now = self.now_ms();
        let text = text.into();
        self.last_message = Some(text.clone());
        self.nav.flash(text, now);
    }

    /// Run `body` with the navigation state and the view it works on. `None`
    /// before the first paint, when there is no layout yet.
    fn with_nav<R>(&mut self, body: impl FnOnce(&mut Nav, &mut Env, &mut Io) -> R) -> Option<R> {
        let layout = self.layout.as_mut()?;
        let mut fonts = self.fonts.borrow_mut();
        let mut env = Env {
            doc: &self.doc,
            layout,
            fonts: &mut fonts,
            scroll: &mut self.scroll,
            viewport: self.viewport_height,
        };
        let mut io = Io {
            actions: &mut *self.actions,
            clipboard: &mut *self.clipboard,
            paste: &mut *self.paste,
            history: &mut *self.command_history,
        };
        Some(body(&mut self.nav, &mut env, &mut io))
    }

    fn ensure_to(&mut self, y: f32) {
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        layout.ensure_to(y, &self.doc, &mut self.fonts.borrow_mut());
    }

    fn scroll_to(&mut self, target: f32) {
        let mut target = if target.is_finite() {
            target.max(0.0)
        } else {
            0.0
        };
        let max = self.layout.as_ref().and_then(|layout| layout.max_scroll());
        if let Some(max) = max {
            target = target.min(max);
        }
        self.scroll = target;
    }

    /// Lay the document out for a window `width` device pixels wide, keeping
    /// the block at the top of the viewport in place.
    fn relayout(&mut self, key: LayoutKey, old_scale: f32) {
        self.keep_scrolls();
        let from_layout = self.layout.as_ref().and_then(|layout| {
            let index = layout.block_at(self.scroll)?;
            let rect = layout.blocks[index].rect;
            Some((index, (self.scroll - rect.y) / old_scale.max(f32::EPSILON)))
        });
        let from_source = self.pending_anchor.take().and_then(|anchor| {
            let index = find_block_like(&self.doc, &anchor.text, anchor.index)?;
            Some((index, anchor.offset_css))
        });
        let anchor = from_source.or(from_layout);
        let mut fonts = self.fonts.borrow_mut();
        let mut env = default_env();
        env.remote_page = self.remote_page;
        let mut layout = lay_out_in(
            &self.doc,
            key.width,
            &self.theme,
            key.scale,
            &mut fonts,
            self.options,
            env,
        );
        if let Some((index, offset)) = anchor {
            layout.ensure_block(index, &self.doc, &mut fonts);
            if let Some(block) = layout.blocks.get(index) {
                self.scroll = block.rect.y + offset * key.scale;
            }
        }
        drop(fonts);
        layout.restore_side_scroll(find_kept_scrolls(
            &self.doc,
            &std::mem::take(&mut self.kept_scrolls),
        ));
        self.layout = Some(layout);
        self.laid_for = Some(key);
    }

    /// Take the sideways scroll of the layout about to be dropped, so that
    /// the next one starts the same blocks at the same text. A no-op without
    /// a layout: what was kept earlier stays kept. Call it before the
    /// document changes.
    fn keep_scrolls(&mut self) {
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        self.kept_scrolls = keep_scrolls(&self.doc, layout.side_scrolls());
    }

    /// Replace the document with `source`, keeping the viewport on the same
    /// part of the text. The cursor and search follow by source position.
    pub fn replace_source(&mut self, source: &str) {
        self.sync_parses += 1;
        let doc = parse(source, self.mode, &self.settings);
        self.install_doc(doc);
    }

    /// Show `new_doc` in place of the current document, keeping the viewport
    /// on the same part of the text. The window title follows the document.
    fn install_doc(&mut self, new_doc: Doc) {
        self.mouse.interrupt();
        self.keep_scrolls();
        self.pending_anchor = self.layout.as_ref().and_then(|layout| {
            let index = layout.block_at(self.scroll)?;
            let block = layout.blocks.get(index)?;
            Some(SourceAnchor {
                index,
                text: block_text(&self.doc, index)?.to_owned(),
                offset_css: (self.scroll - block.rect.y) / self.scale.max(f32::EPSILON),
            })
        });
        // The cursor follows its block by text, since offsets shift when text
        // above it changes.
        let cursor_block = self.layout.as_ref().and_then(|layout| {
            let stop = self.nav.cursor().stop(layout)?;
            let block = self.doc.blocks.get(stop.top)?.src.clone();
            // If the cursor is on something inside the block, remember its offset.
            let within = (stop.src != block && stop.src.start >= block.start)
                .then(|| stop.src.start - block.start..stop.src.end - block.start);
            let text = block_text(&self.doc, stop.top)?.to_owned();
            Some((stop.top, text, within))
        });
        self.doc = new_doc;
        self.title = title_of(&self.doc, &self.fallback_title);
        self.sync_feedback_title();
        let retargeted = cursor_block.and_then(|(top, text, within)| {
            let index = find_block_like(&self.doc, &text, top)?;
            let src = self.doc.blocks.get(index)?.src.clone();
            let same = block_text(&self.doc, index) == Some(text.as_str());
            match within.filter(|_| same) {
                Some(within) => Some(src.start + within.start..src.start + within.end),
                None => Some(src),
            }
        });
        self.nav.retarget_cursor(retargeted);
        self.adopt_document();
        self.nav.document_changed(&self.doc);
        self.layout = None;
        self.laid_for = None;
    }

    /// The document was just parsed: hand it to the feedback layer and show
    /// it with the pending feedback spliced in.
    fn adopt_document(&mut self) {
        let Some(feedback) = self.feedback.clone() else {
            return;
        };
        self.base_blocks = self.doc.blocks.clone();
        let mut feedback = feedback.borrow_mut();
        feedback.index_document(&self.base_blocks, &self.doc.source);
        self.doc.blocks = feedback.overlay(&self.base_blocks);
        self.layout = None;
        self.laid_for = None;
    }

    /// The feedback changed (a reply was picked, a box opened): show the
    /// blocks again, keeping the viewport and the cursor where they were.
    fn rebuild_overlay(&mut self) {
        let Some(feedback) = self.feedback.clone() else {
            return;
        };
        self.keep_scrolls();
        self.pending_anchor = self.layout.as_ref().and_then(|layout| {
            let index = layout.block_at(self.scroll)?;
            let block = layout.blocks.get(index)?;
            Some(SourceAnchor {
                index,
                text: block_text(&self.doc, index)?.to_owned(),
                offset_css: (self.scroll - block.rect.y) / self.scale.max(f32::EPSILON),
            })
        });
        let mut feedback = feedback.borrow_mut();
        let cursor = self
            .nav
            .cursor()
            .src
            .as_ref()
            .map(|src| feedback.identify(src));
        self.doc.blocks = feedback.overlay(&self.base_blocks);
        if let Some(src) = cursor.and_then(|focus| feedback.resolve_focus(&focus)) {
            self.nav.retarget_cursor(Some(src));
        }
        drop(feedback);
        self.nav.document_changed(&self.doc);
        self.layout = None;
        self.laid_for = None;
    }

    /// Math output for `hashes` reached the cache: draw it from the
    /// first block that shows one. Returns whether the page needs a repaint.
    pub fn refresh_pending(&mut self, hashes: &[String]) -> bool {
        self.layout
            .as_mut()
            .is_some_and(|layout| layout.refresh_pending(hashes))
    }

    /// Take in what the feedback layer did since the last look: messages,
    /// a file to read again, blocks to rebuild, a place for the cursor.
    /// Returns whether anything changed on screen.
    fn sync_feedback(&mut self) -> bool {
        let Some(feedback) = self.feedback.clone() else {
            return false;
        };
        let mut changed = false;
        let flashes = feedback.borrow_mut().take_flashes();
        for message in flashes {
            if !message.is_empty() {
                self.flash(message);
            }
            changed = true;
        }
        let reload = feedback.borrow_mut().take_reload();
        if reload {
            self.reload_quietly();
            changed = true;
        }
        // The agent session accepted the feedback a remote :wq sent.
        let done = feedback.borrow_mut().take_close();
        if done {
            self.perform(Request::Close(CloseKind::Window));
            changed = true;
        }
        let stale = feedback.borrow_mut().take_stale();
        if stale {
            self.rebuild_overlay();
            // Growing an editor moves its bottom edge without moving the
            // document cursor. Reveal it again after the new layout is ready.
            if feedback.borrow().box_open() {
                self.reveal_cursor = true;
            }
            changed = true;
        }
        let focus = feedback.borrow_mut().take_focus();
        if let Some(focus) = focus {
            changed |= self.focus_on(&feedback, &focus);
        }
        changed
    }

    fn focus_on(&mut self, feedback: &Rc<RefCell<Feedback>>, focus: &Focus) -> bool {
        let Some(src) = feedback.borrow().resolve_focus(focus) else {
            return false;
        };
        self.nav.retarget_cursor(Some(src));
        self.reveal_cursor = true;
        true
    }

    /// Show `bytes`, just read from the file, in place of the document. The
    /// text is parsed on the worker thread; the old document stays on screen
    /// until the new one arrives. The caller read the file, so nothing here
    /// reads it a second time.
    pub fn reload_from_bytes(&mut self, bytes: &[u8]) {
        if let Some(feedback) = &self.feedback {
            feedback.borrow_mut().source_reloaded(bytes);
        }
        self.loader
            .start(Input::Source(String::from_utf8_lossy(bytes).into_owned()));
    }

    /// Whether a parse on the worker thread is still running.
    pub fn parsing(&self) -> bool {
        self.loader.busy()
    }

    /// Whether the first document has not arrived yet.
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// How many times this page has parsed Markdown, on any thread.
    pub fn parse_count(&self) -> usize {
        self.sync_parses + self.loader.started()
    }

    /// Take in a document the worker finished. Returns whether the page
    /// changed.
    fn poll_loaded(&mut self) -> bool {
        let Some(result) = self.loader.poll() else {
            return false;
        };
        self.loading = false;
        match result {
            Ok(doc) => self.install_doc(doc),
            Err(error) => {
                eprintln!("limpid-view: {error}");
                self.flash(format!("could not load: {error}"));
            }
        }
        true
    }

    /// Read the file again after a save, without announcing it.
    pub fn reload_quietly(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        if let Some(feedback) = &self.feedback {
            feedback.borrow_mut().source_reloaded(&bytes);
        }
        self.replace_source(&String::from_utf8_lossy(&bytes));
    }

    fn reload(&mut self) {
        let Some(path) = self.path.clone() else {
            self.flash("nothing to reload");
            return;
        };
        match std::fs::read(&path) {
            Ok(bytes) => {
                if let Some(feedback) = &self.feedback {
                    feedback.borrow_mut().source_reloaded(&bytes);
                }
                self.replace_source(&String::from_utf8_lossy(&bytes));
                self.flash("Reloaded");
            }
            Err(error) => self.flash(format!("reload failed: {error}")),
        }
    }

    fn zoom_by(&mut self, step: ZoomStep) {
        let options = self.nav.options;
        let (low, high) = options.zoom_range;
        let step_size = if options.zoom_step.is_finite() && options.zoom_step > 0.0 {
            options.zoom_step
        } else {
            0.1
        };
        let before = self.zoom;
        self.zoom = match step {
            ZoomStep::In => self.zoom + step_size,
            ZoomStep::Out => self.zoom - step_size,
            ZoomStep::Reset => 1.0,
        }
        .clamp(low.min(high), high.max(low));
        self.zoom = (self.zoom * 100.0).round() / 100.0;
        self.theme.font_size = self.base_font_size * self.zoom;
        self.laid_for = None;
        self.flash(format!("Zoom {}%", (self.zoom * 100.0).round()));
        if self.zoom != before {
            self.zoom_memory.remember(self.zoom);
        }
    }

    fn toggle_rail(&mut self) {
        let compact = self
            .layout
            .as_ref()
            .is_some_and(|layout| layout.compact.is_some());
        if compact {
            self.toggle_contents();
            return;
        }
        let showing = self
            .layout
            .as_ref()
            .is_some_and(|layout| layout.rail.is_some());
        self.options.rail = if showing { RailMode::Off } else { RailMode::On };
        self.laid_for = None;
    }

    fn perform(&mut self, request: Request) {
        match request {
            Request::Close(kind) => {
                let closed = self
                    .closer
                    .as_ref()
                    .is_some_and(|closer| closer.close(kind));
                if !closed {
                    self.flash("this page cannot close itself");
                }
            }
            Request::Reload => self.reload(),
            Request::Zoom(step) => self.zoom_by(step),
            Request::ToggleRail => self.toggle_rail(),
            Request::TogglePathBar => {
                self.show_path_bar(!self.path_bar);
                // The window carries it to its other pages.
                let command = BufferCommand::PathBar(self.path_bar);
                self.outbox.push(WindowRequest::Command(command));
            }
            Request::GotoFile(range) => self.goto_file(range),
            Request::SpecialYank(stops) => self.open_special_yank(&stops),
            Request::Shell(command) => self.start_shell(&command),
            Request::Pick(scope) => self.start_picker(scope),
            Request::Responses => self.find_responses(),
            Request::Buffer(command) => self.buffer_command(command),
        }
    }

    /// Where a path typed here starts: what [`expand_path`] is given.
    fn path_base(&self) -> PathBase {
        PathBase::new(&self.working_dir, self.path.as_deref())
    }

    /// Pass a buffer command up to the window. `:e PATH` is read here, so the
    /// window gets the page to open.
    fn buffer_command(&mut self, command: BufferCommand) {
        let beside = self.path.clone();
        let working_dir = self.working_dir.clone();
        let expand = |typed: &str| {
            expand_path(typed, &working_dir, beside.as_deref())
                .to_string_lossy()
                .into_owned()
        };
        let command = match command {
            BufferCommand::Edit(path) => {
                let path = expand_path(&path, &self.working_dir, self.path.as_deref());
                // `:e .`, `:e ~/Projects`: pick a file under the directory.
                if path.is_dir() {
                    let root = limpid_platform::files::canonical(&path).unwrap_or(path);
                    return self.start_picker_in(PickScope::All, root);
                }
                return self.open_here(&path);
            }
            BufferCommand::ArgAdd(path) => BufferCommand::ArgAdd(expand(&path)),
            BufferCommand::ArgDelete(path) => BufferCommand::ArgDelete(expand(&path)),
            other => other,
        };
        self.outbox.push(WindowRequest::Command(command));
    }

    /// `gf`: open the file named in `range`, or list the candidates.
    fn goto_file(&mut self, range: std::ops::Range<usize>) {
        if self.remote_page {
            self.flash("gf: paths on a remote page are not on this machine");
            return;
        }
        let found = self
            .finder
            .find(&self.doc, range, self.path.as_deref(), self.mode);
        match found.targets.len() {
            0 => match found.first_mention {
                Some(mention) => self.flash(format!("E447: Can't find file \"{mention}\"")),
                None => self.flash("gf: no file path here"),
            },
            1 => self.open_target(&found.targets[0]),
            _ => {
                if self.overlay.is_open() {
                    return;
                }
                let list = FixedList {
                    heading: "Files".into(),
                    rows: found.targets.iter().map(goto_file::row_for).collect(),
                    selected: 0,
                    noun: "files".into(),
                };
                self.goto_targets = found.targets;
                self.show_list(ListKind::Files, list);
            }
        }
    }

    /// A file limpid renders opens as a buffer here; anything else goes to
    /// `view.open_command`.
    fn open_target(&mut self, target: &Target) {
        if limpid_core::recent::is_openable(&target.path) {
            self.open_here(&target.path);
            return;
        }
        let argv = goto_file::expand_command(
            self.settings.view.open_command.as_deref(),
            target,
            goto_file::current_os(),
        );
        match self.opener.open(&argv) {
            Ok(()) => self.flash(format!("Opened {}", target.label)),
            Err(error) => self.flash(error),
        }
    }

    /// `:!cmd`: run `cmd` in the user's shell; the output opens in a fleeting buffer.
    fn start_shell(&mut self, command: &str) {
        self.shell.start(command, &self.working_dir);
        self.flash(format!("!{command}"));
    }

    fn start_picker(&mut self, scope: PickScope) {
        self.start_picker_in(scope, self.working_dir.clone());
    }

    /// The picker searching `root`, which need not be the working directory.
    fn start_picker_in(&mut self, scope: PickScope, root: PathBuf) {
        if self.overlay.is_open() {
            return;
        }
        self.overlay.start_picker(
            scope,
            root,
            self.path_base(),
            self.theme.clone(),
            self.fonts.clone(),
            self.modifiers,
        );
    }

    /// Take what the overlay chose, if it has finished: close it, and pass
    /// the choice to the window.
    fn poll_overlay(&mut self) -> bool {
        let Some(done) = self.overlay.poll() else {
            return false;
        };
        match done {
            OverlayDone::Dismissed => {}
            OverlayDone::Open(path) => self.open_here(&path),
            OverlayDone::Page(handoff) => self.outbox.push(WindowRequest::Open(handoff)),
            OverlayDone::Row(ListKind::Files, row) => {
                let targets = std::mem::take(&mut self.goto_targets);
                if let Some(target) = targets.get(row) {
                    self.open_target(target);
                }
            }
            OverlayDone::Row(kind, row) => self.outbox.push(WindowRequest::Chose(kind, row)),
            OverlayDone::Command(command) => self.buffer_command(command),
        }
        true
    }

    /// Ask the window to show `path`, as a new buffer or the one that has it.
    /// This page stays open, hidden, with its feedback unsent.
    fn open_here(&mut self, path: &Path) {
        match picker::handoff_for(path, self.theme.scheme) {
            Ok(handoff) => self.outbox.push(WindowRequest::Open(handoff)),
            Err(error) => self.flash(error),
        }
    }

    /// Show a fleeting buffer for every shell command that has finished.
    fn poll_shell(&mut self) -> bool {
        let runs = self.shell.poll();
        let mut opened = false;
        for run in &runs {
            let Some(path) = write_shell_page(run) else {
                continue;
            };
            let handoff = Handoff {
                path,
                theme: self.theme.scheme,
                source: None,
                source_hash: None,
                source_backed: false,
                args: Vec::new(),
                cwd: None,
            };
            self.outbox.push(WindowRequest::Fleeting(handoff));
            opened = true;
        }
        opened
    }

    /// Handle one key press. Returns true when the page changed and needs a
    /// repaint.
    pub fn handle_input(&mut self, input: &KeyInput) -> bool {
        if self.menu.is_some() {
            return self.menu_key(input) || self.keyboard_mode();
        }
        let switched = self.keyboard_mode();
        if self.special_yank.is_some() {
            return self.special_yank_key(input) || switched;
        }
        if self.box_open() {
            // Every key belongs to the editor; they arrive through
            // [`DocPage::editor_key`].
            return switched;
        }
        if self.review_open() {
            return self.review_input(input) || switched;
        }
        if !self.nav.in_prompt()
            && input.chord.ctrl
            && !input.chord.alt
            && !input.chord.shift
            && input.chord.key == "c"
        {
            let copied = self.copy_under_pointer(self.now_ms());
            return copied || switched;
        }
        if self.nav.command_box().is_some() {
            let base = self.path_base();
            self.nav.set_path_base(base);
        }
        let now = self.now_ms();
        let Some(outcome) = self.with_nav(|nav, env, io| nav.handle(input, now, env, io)) else {
            return switched;
        };
        if !outcome.requests.contains(&Request::Responses) {
            self.responses.cancel();
        }
        let mut changed = outcome.redraw;
        for request in outcome.requests {
            self.perform(request);
            changed = true;
        }
        changed |= self.sync_feedback();
        changed || switched
    }

    /// Whether a reply or comment box is open.
    pub fn box_open(&self) -> bool {
        self.feedback
            .as_ref()
            .is_some_and(|feedback| feedback.borrow().box_open())
    }

    /// Whether the review overlay is showing.
    pub fn review_open(&self) -> bool {
        self.feedback
            .as_ref()
            .is_some_and(|feedback| feedback.borrow().review().is_some())
    }

    fn review_input(&mut self, input: &KeyInput) -> bool {
        let Some(feedback) = self.feedback.clone() else {
            return false;
        };
        let outcome = feedback
            .borrow_mut()
            .review_mut()
            .map_or(ReviewKey::Ignored, |review| review.handle(input));
        match outcome {
            ReviewKey::Ignored => false,
            ReviewKey::Moved => true,
            ReviewKey::Dismiss => {
                feedback.borrow_mut().close_review();
                true
            }
            ReviewKey::Send => {
                feedback.borrow_mut().close_review();
                let result = feedback.borrow_mut().write_and_send();
                let sent = matches!(
                    result,
                    crate::nav::ActionResult::Done(_) | crate::nav::ActionResult::Nothing(_)
                );
                let message = match result {
                    crate::nav::ActionResult::Done(message)
                    | crate::nav::ActionResult::Nothing(message)
                    | crate::nav::ActionResult::Pending(message)
                    | crate::nav::ActionResult::Failed(message) => message,
                    crate::nav::ActionResult::Unsupported => "cannot send".to_owned(),
                };
                self.flash(message);
                if sent {
                    self.perform(Request::Close(CloseKind::Window));
                }
                self.sync_feedback();
                true
            }
        }
    }

    /// One key for the open editor box, in winit terms. `Ctrl-Shift-q`
    /// closes the box and throws its buffer away; anything else goes to nvim.
    /// Returns whether the page needs a repaint.
    pub fn editor_key(&mut self, key: &Key, text: Option<&str>, modifiers: ModifiersState) -> bool {
        let Some(feedback) = self.feedback.clone() else {
            return false;
        };
        if !feedback.borrow().box_open() {
            return false;
        }
        let force_close = modifiers.control_key()
            && modifiers.shift_key()
            && matches!(key, Key::Character(typed) if typed.eq_ignore_ascii_case("q"));
        if force_close {
            feedback.borrow_mut().force_close();
        } else {
            feedback.borrow_mut().input_key(key, text, modifiers);
        }
        self.sync_feedback();
        true
    }

    /// [`DocPage::handle_input`] for a winit key and whether Control is held.
    pub fn handle_key(&mut self, key: &Key, ctrl: bool) -> bool {
        let modifiers = if ctrl {
            ModifiersState::CONTROL
        } else {
            ModifiersState::empty()
        };
        KeyInput::from_winit(key, modifiers).is_some_and(|input| self.handle_input(&input))
    }
}

impl Page for DocPage {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn paint(&mut self, canvas: &mut Canvas, scale: f32) {
        self.paint_document(canvas, scale);
        self.overlay.paint(canvas, scale);
    }

    fn key(&mut self, event: &KeyEvent) -> bool {
        if self.overlay.key(event) {
            self.poll_overlay();
            return true;
        }
        self.document_key(event)
    }

    fn modifiers_changed(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
        self.overlay.modifiers_changed(modifiers);
    }

    fn pointer(&mut self, event: PointerEvent) -> bool {
        if self.overlay.is_open() {
            let changed = self.overlay.pointer(event);
            return self.poll_overlay() || changed;
        }
        let event = self.below_path_bar(event);
        if self.pressed_on_path_bar(&event) {
            return false;
        }
        self.pointer_at(event, self.now_ms())
    }

    fn set_path_bar(&mut self, shown: bool) {
        self.show_path_bar(shown);
    }

    fn set_fleeting(&mut self, fleeting: bool) {
        self.nav.set_fleeting(fleeting);
    }

    fn take_requests(&mut self) -> Vec<WindowRequest> {
        std::mem::take(&mut self.outbox)
    }

    fn show_message(&mut self, message: String) {
        self.flash(message);
    }

    fn take_message(&mut self) -> Option<String> {
        self.last_message.take()
    }

    fn show_list(&mut self, kind: ListKind, list: FixedList) {
        self.overlay.show_list(
            kind,
            list,
            self.path_base(),
            self.theme.clone(),
            self.fonts.clone(),
            self.modifiers,
        );
    }

    fn modified(&self) -> bool {
        self.feedback
            .as_ref()
            .is_some_and(|feedback| feedback.borrow().has_unsaved())
    }

    fn buffer_path(&self) -> Option<PathBuf> {
        self.path.clone()
    }

    fn buffer_label(&self) -> (String, Option<String>) {
        let project = self.path.as_deref().and_then(|path| {
            limpid_core::page_meta::page_info(path, None).and_then(|info| info.project)
        });
        (self.title.clone(), project)
    }

    fn take_jumps(&mut self) -> Vec<Position> {
        self.nav.take_jumps()
    }

    fn position(&self) -> Option<Position> {
        if let Some(position) = self.pending_position {
            return Some(position);
        }
        let layout = self.layout.as_ref()?;
        Some(self.nav.position(layout, self.scroll))
    }

    fn restore(&mut self, position: Position) {
        self.pending_position = Some(position);
    }

    fn set_arg_position(&mut self, position: Option<(usize, usize)>) {
        self.nav.set_arg_position(position);
    }

    fn set_working_dir(&mut self, dir: &Path) {
        self.working_dir = dir.to_path_buf();
        let base = self.path_base();
        self.overlay.set_path_base(base);
    }

    fn write(&mut self) -> Result<(), String> {
        let Some(feedback) = self.feedback.clone() else {
            return Ok(());
        };
        let result = feedback.borrow_mut().write();
        self.sync_feedback();
        match result {
            ActionResult::Failed(error) => Err(error),
            ActionResult::Done(_)
            | ActionResult::Nothing(_)
            | ActionResult::Pending(_)
            | ActionResult::Unsupported => Ok(()),
        }
    }

    fn discard_unsaved(&mut self) {
        let Some(feedback) = self.feedback.clone() else {
            return;
        };
        if feedback.borrow_mut().discard_unsaved() {
            self.flash("Unsaved changes discarded; autosaved drafts stay on disk");
        }
        self.sync_feedback();
    }

    fn cursor_icon(&self) -> winit::window::CursorIcon {
        self.overlay
            .cursor_icon()
            .unwrap_or_else(|| self.mouse_cursor())
    }

    fn ime(&mut self, event: &Ime) -> bool {
        if self.overlay.is_open() {
            return false;
        }
        self.document_ime(event)
    }

    fn focus_lost(&mut self) {
        if let Some(feedback) = self.feedback.clone() {
            feedback.borrow_mut().focus_lost();
            self.sync_feedback();
        }
    }

    fn close_requested(&mut self) {
        self.close_document(false);
    }

    fn write_and_close_requested(&mut self) {
        self.close_document(true);
    }

    fn closing(&self) -> bool {
        self.closer.as_ref().is_some_and(|closer| closer.closing())
    }

    fn wants_ticks(&self) -> bool {
        self.document_wants_ticks() || self.overlay.wants_ticks()
    }

    fn tick_period(&self) -> Duration {
        let own = self.document_tick_period();
        match self.overlay.tick_period() {
            Some(period) => own.min(period),
            None => own,
        }
    }

    fn tick(&mut self) -> bool {
        let mut changed = self.document_tick();
        changed |= self.overlay.tick();
        changed |= self.poll_overlay();
        changed
    }
}

impl DocPage {
    fn paint_document(&mut self, canvas: &mut Canvas, scale: f32) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let top = self.path_bar_rows(canvas.height(), scale);
        if std::mem::take(&mut self.path_bar_shifting) {
            // The bar came or went: the document moves with it, so the text
            // stays where it was on screen.
            let grew = top as f32 - self.top_rows as f32;
            // A page at its top stays there: the first line is not hidden.
            if self.scroll > 0.0 {
                self.scroll = (self.scroll + grew).max(0.0);
            }
            self.path_bar_grew(grew);
        }
        self.top_rows = top;
        self.paint_below_path_bar(&mut canvas.below(top), scale);
        if top == 0 {
            return;
        }
        let Some(label) = &self.path_label else {
            return;
        };
        let mut fonts = self.fonts.borrow_mut();
        path_bar::paint(canvas, &mut fonts, &self.theme, scale, top, label);
    }

    /// Everything but the path bar, painted in the canvas below it, whose
    /// top is where the document starts.
    fn paint_below_path_bar(&mut self, canvas: &mut Canvas, scale: f32) {
        self.viewport_width = canvas.width() as f32;
        let total_height = canvas.height() as f32;
        let bar = if self.chrome {
            status::height(&self.theme, scale)
        } else {
            0.0
        };
        let bar = if bar < total_height { bar } else { 0.0 };
        self.viewport_height = total_height - bar;
        let key = LayoutKey {
            width: canvas.width() as f32,
            scale,
        };
        if self.laid_for != Some(key) {
            self.relayout(key, self.scale);
        }
        self.scale = scale;
        self.ensure_to(self.scroll + self.viewport_height * 2.0);
        self.scroll_to(self.scroll);
        self.with_nav(|nav, env, _| nav.init(env));
        if !self.loading
            && let Some(position) = self.pending_position.take()
        {
            self.with_nav(|nav, env, _| nav.restore(env, position));
        }
        if std::mem::take(&mut self.reveal_cursor) {
            self.with_nav(|nav, env, _| nav.reveal_cursor(env));
            self.ensure_to(self.scroll + self.viewport_height * 2.0);
        }

        canvas.clear(self.theme.bg);
        let scroll = self.scroll;
        let now = self.now_ms();
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        let focused = match self.input_mode {
            InputMode::Keyboard => self
                .nav
                .cursor()
                .src
                .as_ref()
                .and_then(|src| layout.block_for_src(src.start)),
            InputMode::Mouse => None,
        };
        layout.rail_visible = self.viewport_height;
        layout.rail_follow = match focused {
            Some(block) => RailFollow::Block(block),
            None => RailFollow::Scroll {
                viewport: self.viewport_height,
            },
        };
        let bands = if self.chrome {
            self.nav.bands(layout)
        } else {
            Bands::default()
        };
        let mouse = self.input_mode == InputMode::Mouse;
        let visual = bands.selection.is_some() || !bands.outlined.is_empty();
        if let Some(selection) = bands.selection {
            let tint = selection_tint(&self.theme);
            cursor::paint_band(canvas, layout, selection, scroll, tint);
            for (kind, rect) in bands
                .outlined
                .iter()
                .filter(|(kind, _)| *kind == StopKind::Special)
            {
                let block = crate::paint::Rect::new(
                    layout.column_x + rect.x,
                    rect.y - scroll,
                    rect.w,
                    rect.h,
                );
                let radius = cursor::block_radius(*kind, layout.scale());
                canvas.fill_rounded_rect(block, radius, self.theme.bg);
            }
        } else if let (Some(focus), false, StopKind::Text) = (bands.focus, visual, bands.focus_kind)
        {
            let tint = if mouse {
                self.theme.focus_faint
            } else {
                self.theme.focus_soft
            };
            cursor::paint_band(canvas, layout, focus, scroll, tint);
        }
        layout.heading_tint = bands.heading.clone();
        layout.paint(canvas, &mut self.fonts.borrow_mut(), scroll);
        if self.chrome {
            paint_outlines(canvas, layout, &self.theme, &bands, visual, mouse, scroll);
        }
        if let Some(feedback) = &self.feedback {
            feedback.borrow_mut().paint_box(
                canvas,
                layout,
                scroll,
                &self.theme,
                &mut self.fonts.borrow_mut(),
            );
        }
        if !self.chrome {
            return;
        }
        if let Some((query, current)) = self.nav.highlight() {
            search::paint_highlights(canvas, layout, &query, current, scroll);
        }
        let mut view = self.nav.status_view(now);
        if let Some(feedback) = &self.feedback {
            let feedback = feedback.borrow();
            view.notice = feedback.notice();
            if feedback.has_edits() {
                view.right = if view.right.is_empty() {
                    "EDITED".into()
                } else {
                    format!("{} · EDITED", view.right)
                };
            }
            if let Some(open_review) = feedback.review() {
                view.state = status::StateName::Review;
                review::paint(
                    canvas,
                    &mut self.fonts.borrow_mut(),
                    &self.theme,
                    scale,
                    bar,
                    open_review,
                );
            } else if let Some(open) = feedback.open_box() {
                view.state = status::StateName::Editor;
                // The command line and messages show in the box's footer.
                view.right = open.mode_label().to_owned();
            }
        }
        let reading = matches!(
            view.state,
            status::StateName::Page
                | status::StateName::Visual
                | status::StateName::Search
                | status::StateName::Command
        );
        let raw = crate::nav::progress::place(layout, &self.doc, scroll, self.viewport_height)
            .filter(|_| reading);
        view.progress = match raw {
            Some(raw) => {
                let key = [
                    self.viewport_height.to_bits(),
                    layout.column_width.to_bits(),
                    scale.to_bits(),
                    self.theme.font_size.to_bits(),
                    self.doc.source.len() as u32,
                ];
                Some(self.progress.settle(key, scroll, raw))
            }
            None => {
                self.progress.forget();
                None
            }
        };
        view.input = Some(match self.input_mode {
            InputMode::Keyboard => status::InputIcon::Keys,
            InputMode::Mouse => status::InputIcon::Mouse,
        });
        if let Some(text) = self.nav.search_box() {
            let mut fonts = self.fonts.borrow_mut();
            search::paint_box_at(
                canvas,
                &mut fonts,
                &self.theme,
                scale,
                bar,
                (text, self.nav.line_cursor()),
            );
        }
        if let Some(text) = self.nav.command_box() {
            let mut fonts = self.fonts.borrow_mut();
            crate::nav::command::paint_bar_at(
                canvas,
                &mut fonts,
                &self.theme,
                scale,
                bar,
                (text, self.nav.line_cursor()),
            );
            if let Some(popup) = self.nav.completion_popup() {
                complete::popup::paint(canvas, &mut fonts, &self.theme, scale, bar, popup);
            }
        }
        if let Some((rows, scroll)) = self.nav.help_view() {
            let mut fonts = self.fonts.borrow_mut();
            let hint = self.nav.help_hint();
            let view = help::View {
                rows: &rows,
                scroll,
                hint: &hint,
            };
            let shown = help::paint(canvas, &mut fonts, &self.theme, scale, bar, &view);
            self.nav.help_painted(shown);
        }
        self.paint_menu(canvas, scale);
        self.paint_special_yank(canvas, scale);
        status::paint(
            canvas,
            &mut self.fonts.borrow_mut(),
            &self.theme,
            scale,
            &view,
        );
    }

    fn document_key(&mut self, event: &KeyEvent) -> bool {
        if event.state != ElementState::Pressed {
            return false;
        }
        let left_mouse_mode = self.keyboard_mode();
        if self.box_open() {
            return self.editor_key(&event.logical_key, event.text.as_deref(), self.modifiers)
                || left_mouse_mode;
        }
        KeyInput::from_winit(&event.logical_key, self.modifiers)
            .is_some_and(|input| self.handle_input(&input))
            || left_mouse_mode
    }

    fn document_ime(&mut self, event: &Ime) -> bool {
        let switched = if matches!(event, Ime::Commit(_) | Ime::Preedit(_, _)) {
            self.keyboard_mode()
        } else {
            false
        };
        let Some(feedback) = self.feedback.clone() else {
            return switched;
        };
        let mut feedback = feedback.borrow_mut();
        match event {
            Ime::Commit(text) => {
                feedback.ime_commit(text);
                feedback.ime_preedit(None);
                true
            }
            Ime::Preedit(text, _) => feedback.ime_preedit(Some(text)) || switched,
            Ime::Enabled => false,
            Ime::Disabled => feedback.ime_preedit(None),
        }
    }

    /// Close the page, sending its saved feedback. `write` is `:wq`, which
    /// sends even after a failed send; a plain close then keeps it on disk.
    fn close_document(&mut self, write: bool) {
        // Only what closing says is carried to the buffer shown next.
        self.last_message = None;
        let Some(feedback) = self.feedback.clone() else {
            self.perform(Request::Close(CloseKind::Window));
            return;
        };
        let result = if write {
            feedback.borrow_mut().write_and_send()
        } else {
            feedback.borrow_mut().close()
        };
        let done = matches!(result, ActionResult::Done(_) | ActionResult::Nothing(_));
        let message = match result {
            ActionResult::Done(message)
            | ActionResult::Nothing(message)
            | ActionResult::Pending(message)
            | ActionResult::Failed(message) => message,
            ActionResult::Unsupported => "cannot close this page".to_owned(),
        };
        if !message.is_empty() {
            self.flash(message);
        }
        if done {
            self.perform(Request::Close(CloseKind::Window));
        }
        self.sync_feedback();
    }

    fn document_wants_ticks(&self) -> bool {
        self.drag_scroll_delta() != 0.0
            || self.nav.completion_period().is_some()
            || self.background_busy()
    }

    fn document_tick_period(&self) -> Duration {
        if self.drag_scroll_delta() != 0.0 {
            return TICK_INTERVAL;
        }
        let others = self.background_tick_period();
        match self.nav.completion_period() {
            Some(period) if self.background_busy() => period.min(others),
            Some(period) => period,
            None => others,
        }
    }

    /// Whether anything but a drag or a completion wants ticks.
    fn background_busy(&self) -> bool {
        self.loader.busy()
            || self.shell.busy()
            || self.responses.busy()
            || self
                .feedback
                .as_ref()
                .is_some_and(|feedback| feedback.borrow().wants_ticks())
    }

    fn background_tick_period(&self) -> Duration {
        let feedback_period = match self.feedback.as_ref() {
            Some(feedback) if feedback.borrow().wants_ticks() => {
                feedback.borrow().tick_period(Instant::now())
            }
            _ => TICK_INTERVAL,
        };
        if self.loader.busy() {
            // The worker wakes the loop when it finishes; this only backs
            // that up, and serves where nobody wakes the loop.
            return feedback_period.min(LOAD_POLL_INTERVAL);
        }
        if self.shell.busy() || self.responses.busy() {
            return feedback_period.min(SHELL_POLL_INTERVAL);
        }
        feedback_period
    }

    fn document_tick(&mut self) -> bool {
        let mut changed = self.poll_loaded();
        changed |= self.poll_shell();
        changed |= self.poll_responses();
        changed |= self.nav.tick_completion();
        let delta = self.drag_scroll_delta();
        if delta != 0.0 {
            changed |= self.scroll_by(delta);
            changed |= self.move_mouse();
        }
        let Some(feedback) = self.feedback.clone() else {
            return changed;
        };
        changed |= feedback.borrow_mut().tick(Instant::now());
        changed |= self.sync_feedback();
        changed
    }
}

pub mod load {
    //! Parsing on a worker thread, so a window can open before its text is read.
    //!
    //! [`Loader::start`] returns at once; the parsed [`Doc`] comes back through a
    //! channel that the page polls from its tick. Each request carries a
    //! generation: when a newer request exists, an older result is dropped, so a
    //! slow parse of stale text never replaces a fresher document.

    use limpid_core::{
        doc::{Doc, Mode, parse},
        settings::Settings,
    };
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        path::PathBuf,
        sync::{
            Arc,
            mpsc::{Receiver, Sender, channel},
        },
        thread,
    };

    /// Called from the worker when a result is ready, to wake the event loop.
    pub type Waker = Arc<dyn Fn() + Send + Sync>;

    /// How text becomes a document; tests slow it down.
    pub type Parser = Arc<dyn Fn(&str, Mode, &Settings) -> Doc + Send + Sync>;

    /// What to parse.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Input {
        /// Read the file on the worker, then parse it.
        File(PathBuf),
        /// Text the caller already has.
        Source(String),
    }

    struct Parsed {
        generation: u64,
        result: Result<Doc, String>,
    }

    pub struct Loader {
        mode: Mode,
        settings: Settings,
        waker: Option<Waker>,
        parser: Parser,
        sender: Sender<Parsed>,
        receiver: Receiver<Parsed>,
        generation: u64,
        in_flight: usize,
        started: usize,
    }

    impl Loader {
        pub fn new(mode: Mode, settings: &Settings) -> Self {
            let (sender, receiver) = channel();
            Self {
                mode,
                settings: settings.clone(),
                waker: None,
                parser: Arc::new(parse),
                sender,
                receiver,
                generation: 0,
                in_flight: 0,
                started: 0,
            }
        }

        pub fn with_waker(mut self, waker: Option<Waker>) -> Self {
            self.waker = waker;
            self
        }

        pub fn waker(&self) -> Option<Waker> {
            self.waker.clone()
        }

        pub fn with_parser(mut self, parser: Parser) -> Self {
            self.parser = parser;
            self
        }

        pub fn mode(&self) -> Mode {
            self.mode
        }

        /// Parse later requests in `mode`. Requests already running keep theirs.
        pub fn set_mode(&mut self, mode: Mode) {
            self.mode = mode;
        }

        /// Whether a request is still running (including one whose result will be
        /// dropped as stale).
        pub fn busy(&self) -> bool {
            self.in_flight > 0
        }

        /// How many requests this loader has started.
        pub fn started(&self) -> usize {
            self.started
        }

        /// Begin parsing `input` on a new thread and return immediately.
        pub fn start(&mut self, input: Input) {
            self.generation += 1;
            self.in_flight += 1;
            self.started += 1;
            let generation = self.generation;
            let sender = self.sender.clone();
            let waker = self.waker.clone();
            let parser = self.parser.clone();
            let settings = self.settings.clone();
            let mode = self.mode;
            let spawned = thread::Builder::new()
                .name("limpid-parse".into())
                .spawn(move || {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        let source = match input {
                            Input::Source(source) => source,
                            Input::File(path) => {
                                let bytes = std::fs::read(&path)
                                    .map_err(|error| format!("{}: {error}", path.display()))?;
                                String::from_utf8_lossy(&bytes).into_owned()
                            }
                        };
                        Ok(parser(&source, mode, &settings))
                    }))
                    .unwrap_or_else(|_| Err("the parser stopped unexpectedly".to_owned()));
                    // The page may be gone by now; nobody is left to tell.
                    let _ = sender.send(Parsed { generation, result });
                    if let Some(waker) = waker {
                        waker();
                    }
                });
            if let Err(error) = spawned {
                // No thread: report the failure through the same channel.
                let _ = self.sender.send(Parsed {
                    generation,
                    result: Err(format!("could not start the parser: {error}")),
                });
            }
        }

        /// The newest finished request, if its result has arrived. Results of
        /// requests that a later one replaced are discarded.
        pub fn poll(&mut self) -> Option<Result<Doc, String>> {
            let mut latest = None;
            while let Ok(parsed) = self.receiver.try_recv() {
                self.in_flight = self.in_flight.saturating_sub(1);
                if parsed.generation == self.generation {
                    latest = Some(parsed.result);
                }
            }
            latest
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::{Duration, Instant};

        fn wait(loader: &mut Loader) -> Result<Doc, String> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(result) = loader.poll() {
                    return result;
                }
                assert!(Instant::now() < deadline, "no result");
                thread::sleep(Duration::from_millis(2));
            }
        }

        fn slow(delay: Duration) -> Parser {
            Arc::new(move |source, mode, settings| {
                thread::sleep(delay);
                parse(source, mode, settings)
            })
        }

        #[test]
        fn should_return_at_once_when_the_parse_is_slow() {
            let mut loader = Loader::new(Mode::File, &Settings::default())
                .with_parser(slow(Duration::from_millis(400)));
            let begun = Instant::now();
            loader.start(Input::Source("# Slow\n".into()));
            assert!(begun.elapsed() < Duration::from_millis(200));
            assert!(loader.busy());
            assert!(loader.poll().is_none(), "the parse is still running");
            let doc = wait(&mut loader).unwrap();
            assert_eq!(doc.title.as_deref(), Some("Slow"));
            assert!(!loader.busy());
        }

        #[test]
        fn should_read_the_file_on_the_worker_when_given_a_path() {
            let path = std::env::temp_dir().join(format!("limpid-load-{}.md", std::process::id()));
            std::fs::write(&path, "# From disk\n").unwrap();
            let mut loader = Loader::new(Mode::File, &Settings::default());
            loader.start(Input::File(path.clone()));
            assert_eq!(
                wait(&mut loader).unwrap().title.as_deref(),
                Some("From disk")
            );
            std::fs::remove_file(path).unwrap();
        }

        #[test]
        fn should_report_the_path_when_the_file_cannot_be_read() {
            let mut loader = Loader::new(Mode::File, &Settings::default());
            loader.start(Input::File("/nonexistent-dir/none.md".into()));
            let error = wait(&mut loader).unwrap_err();
            assert!(error.contains("/nonexistent-dir/none.md"), "{error}");
        }

        #[test]
        fn should_drop_the_older_result_when_a_newer_request_replaced_it() {
            let mut loader = Loader::new(Mode::File, &Settings::default()).with_parser(Arc::new(
                |source, mode, settings| {
                    if source.contains("old") {
                        thread::sleep(Duration::from_millis(150));
                    }
                    parse(source, mode, settings)
                },
            ));
            loader.start(Input::Source("# old\n".into()));
            loader.start(Input::Source("# new\n".into()));
            let doc = wait(&mut loader).unwrap();
            assert_eq!(doc.title.as_deref(), Some("new"));
            // Let the stale one land; it must neither surface nor leave the loader busy.
            let deadline = Instant::now() + Duration::from_secs(5);
            while loader.busy() {
                assert!(Instant::now() < deadline);
                assert!(loader.poll().is_none(), "a stale result surfaced");
                thread::sleep(Duration::from_millis(5));
            }
        }

        #[test]
        fn should_report_an_error_when_the_parser_panics() {
            let mut loader = Loader::new(Mode::File, &Settings::default())
                .with_parser(Arc::new(|_, _, _| panic!("boom")));
            loader.start(Input::Source("x".into()));
            let error = wait(&mut loader).unwrap_err();
            assert!(error.contains("stopped"), "{error}");
            assert!(!loader.busy());
        }

        #[test]
        fn should_call_the_waker_when_a_result_is_ready() {
            let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = woken.clone();
            let mut loader = Loader::new(Mode::File, &Settings::default()).with_waker(Some(
                Arc::new(move || {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }),
            ));
            loader.start(Input::Source("text".into()));
            wait(&mut loader).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while woken.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn should_parse_in_agent_mode_when_the_loader_says_so() {
            let mut loader = Loader::new(Mode::Agent, &Settings::default());
            loader.start(Input::Source("<div>raw</div>\n\ntext\n".into()));
            let doc = wait(&mut loader).unwrap();
            assert!(matches!(
                doc.blocks[0].kind,
                limpid_core::doc::BlockKind::Html(ref text) if text.contains("<div>raw</div>")
            ));
        }

        #[test]
        fn should_count_every_request_when_starting_several() {
            let mut loader = Loader::new(Mode::File, &Settings::default());
            loader.start(Input::Source("a".into()));
            loader.start(Input::Source("b".into()));
            assert_eq!(loader.started(), 2);
            wait(&mut loader).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::load::Loader;
    use super::*;

    limpid_testkit::stub!();
    use crate::nav::{ActionResult, FeedbackAction, keymap::Chord};
    use crate::picker::Picked;
    use std::{cell::Cell, ops::Range};
    use winit::keyboard::NamedKey;

    fn page(source: &str) -> DocPage {
        DocPage::from_source(
            source,
            "t".into(),
            &Settings::default(),
            Scheme::Dark,
            Rc::new(RefCell::new(Fonts::new())),
        )
    }

    fn paint(page: &mut DocPage, width: u32, height: u32, scale: f32) -> Vec<u32> {
        let mut pixels = vec![0; (width * height) as usize];
        page.paint(&mut Canvas::new(&mut pixels, width, height), scale);
        pixels
    }

    fn numbered(count: usize) -> String {
        (0..count).map(|n| format!("line {n}\n\n")).collect()
    }

    fn press(page: &mut DocPage, key: &str) -> bool {
        page.handle_input(&KeyInput::named(key))
    }

    fn type_line(page: &mut DocPage, text: &str) {
        for character in text.chars() {
            let name = if character == ' ' {
                "space".to_owned()
            } else {
                character.to_string()
            };
            press(page, &name);
        }
    }

    fn focused(page: &DocPage) -> String {
        let stop = page.nav().cursor().stop(page.layout().unwrap()).unwrap();
        page.doc().source[stop.src].trim().to_owned()
    }

    #[test]
    fn should_paint_background_in_the_corner_and_ink_somewhere_when_painting() {
        let mut page = page("# Hello\n\nsome body text\n");
        let pixels = paint(&mut page, 400, 300, 1.0);
        assert_eq!(pixels[0], Theme::dark().bg.to_pixel());
        assert!(pixels.iter().any(|&p| p != Theme::dark().bg.to_pixel()));
    }

    #[test]
    fn should_move_the_cursor_not_the_scroll_when_pressing_j_and_k_on_screen() {
        let mut page = page(&numbered(200));
        paint(&mut page, 400, 300, 1.0);
        assert!(page.handle_key(&Key::Character("j".into()), false));
        assert_eq!(focused(&page), "line 1");
        assert_eq!(page.scroll(), 0.0, "the block is still on screen");
        page.handle_key(&Key::Character("k".into()), false);
        assert_eq!(focused(&page), "line 0");
        assert!(!page.handle_key(&Key::Character("k".into()), false));
        assert_eq!(page.scroll(), 0.0);
    }

    #[test]
    fn should_scroll_to_follow_the_cursor_when_it_leaves_the_window() {
        let mut page = page(&numbered(200));
        paint(&mut page, 400, 300, 1.0);
        for _ in 0..40 {
            page.handle_key(&Key::Character("j".into()), false);
        }
        assert!(page.scroll() > 0.0);
        paint(&mut page, 400, 300, 1.0);
        assert_eq!(focused(&page), "line 40");
    }

    #[test]
    fn should_scroll_half_a_viewport_when_pressing_ctrl_d_and_ctrl_u() {
        let mut page = page(&numbered(200));
        paint(&mut page, 400, 300, 1.0);
        assert!(page.handle_key(&Key::Character("d".into()), true));
        assert_scrolled_a_fraction_then_centred(&page, 0.5);
        assert!(page.handle_key(&Key::Character("u".into()), true));
        assert!(page.scroll() < 30.0, "{}", page.scroll());
    }

    #[test]
    fn should_use_the_configured_fraction_when_scrolling_a_half_page() {
        let settings = Settings::parse("[view]\nscroll_fraction = 0.25\n").unwrap();
        let mut page = DocPage::from_source(
            &numbered(200),
            "t".into(),
            &settings,
            Scheme::Dark,
            Rc::new(RefCell::new(Fonts::new())),
        );
        paint(&mut page, 400, 400, 1.0);
        page.handle_key(&Key::Character("d".into()), true);
        assert_scrolled_a_fraction_then_centred(&page, 0.25);
    }

    /// A half-page scroll moves `fraction` of the viewport and then centres
    /// the stop at the new viewport centre, so it lands within half a block
    /// pitch of the plain scroll, wherever the font size puts the blocks.
    fn assert_scrolled_a_fraction_then_centred(page: &DocPage, fraction: f32) {
        let layout = page.layout().unwrap();
        let viewport = page.viewport_height;
        let focused = page.nav().cursor().stop(layout).unwrap();
        let stops = cursor::collect_stops(layout);
        let at = stops
            .iter()
            .position(|stop| stop.src == focused.src)
            .unwrap();
        let pitch = stops[at + 1].rect.y - stops[at].rect.y;
        let centre = focused.rect.y + focused.rect.h / 2.0 - page.scroll();
        assert!(
            (centre - viewport / 2.0).abs() < 1.0,
            "focused stop centre {centre} in a {viewport} viewport"
        );
        let plain = viewport * fraction;
        assert!(
            (page.scroll() - plain).abs() <= pitch / 2.0,
            "scroll {} is more than half a pitch ({pitch}) from {plain}",
            page.scroll()
        );
    }

    #[test]
    fn should_ignore_keys_when_they_are_not_bound() {
        let mut page = page("text");
        paint(&mut page, 200, 100, 1.0);
        assert!(!page.handle_key(&Key::Character("w".into()), false));
        assert!(!page.handle_key(&Key::Named(NamedKey::Escape), false));
        assert!(!page.handle_key(&Key::Named(NamedKey::Shift), false));
    }

    #[test]
    fn should_ignore_keys_when_nothing_has_been_painted_yet() {
        let mut page = page("text");
        assert!(!page.handle_key(&Key::Character("j".into()), false));
    }

    #[test]
    fn should_not_scroll_past_the_scroll_space_when_the_document_is_short() {
        let mut page = page("short\n");
        paint(&mut page, 400, 300, 1.0);
        page.handle_key(&Key::Character("d".into()), true);
        page.handle_key(&Key::Named(NamedKey::PageDown), false);
        assert!(page.scroll() <= page.layout().unwrap().height);
    }

    #[test]
    fn should_stop_at_the_bottom_when_scrolling_far_past_a_long_document() {
        let mut page = page(&numbered(60));
        paint(&mut page, 400, 300, 1.0);
        for _ in 0..500 {
            page.handle_key(&Key::Named(NamedKey::PageDown), false);
        }
        paint(&mut page, 400, 300, 1.0);
        let layout = page.layout().unwrap();
        let max = layout.height;
        assert_eq!(page.scroll(), max);
        assert!(max > 0.0);
    }

    #[test]
    fn should_lay_out_lazily_when_the_document_is_large() {
        let mut page = page(&"paragraph of text\n\n".repeat(20_000));
        paint(&mut page, 800, 600, 1.0);
        assert_eq!(page.doc().blocks.len(), 20_000);
        assert!(page.laid_out_blocks() < 200, "{}", page.laid_out_blocks());
    }

    #[test]
    fn should_relayout_when_the_scale_changes() {
        let mut page = page("# Title\n\nbody\n");
        paint(&mut page, 400, 300, 1.0);
        let one = page.layout().unwrap().height;
        paint(&mut page, 800, 600, 2.0);
        assert!(page.layout().unwrap().height > one * 1.5);
    }

    #[test]
    fn should_keep_the_top_block_in_place_when_the_window_is_resized() {
        let mut page = page(&numbered(300));
        paint(&mut page, 600, 400, 1.0);
        page.handle_key(&Key::Character("d".into()), true);
        page.handle_key(&Key::Character("d".into()), true);
        paint(&mut page, 600, 400, 1.0);
        let before = {
            let layout = page.layout().unwrap();
            layout.block_at(page.scroll()).unwrap()
        };
        paint(&mut page, 900, 400, 1.0);
        let layout = page.layout().unwrap();
        let after = layout.block_at(page.scroll()).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn should_survive_a_zero_sized_canvas_and_a_bad_scale() {
        let mut page = page("text\n\nmore");
        paint(&mut page, 0, 0, 1.0);
        paint(&mut page, 10, 10, f32::NAN);
        paint(&mut page, 10, 10, -2.0);
        let mut chrome = self::page("text\n\nmore").with_chrome(true);
        paint(&mut chrome, 0, 0, 1.0);
        paint(&mut chrome, 10, 10, 1.0);
        paint(&mut chrome, 300, 20, 2.0);
    }

    #[test]
    fn should_use_the_document_title_when_it_has_one_else_the_fallback() {
        assert_eq!(page("# My Doc\n\nbody").title(), "My Doc");
        assert_eq!(page("no heading here").title(), "t");
        assert_eq!(page("").title(), "t");
    }

    #[test]
    fn should_report_the_file_stem_when_opening_a_path() {
        let dir = std::env::temp_dir().join(format!("limpid-view-page-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.md");
        std::fs::write(&path, b"plain\n\xff\xfe bad utf8\n").unwrap();
        let fonts = Rc::new(RefCell::new(Fonts::new()));
        let page = DocPage::open(&path, &Settings::default(), Scheme::Dark, fonts.clone()).unwrap();
        assert_eq!(page.title(), "notes");
        assert_eq!(page.doc().blocks.len(), 1);
        assert!(
            DocPage::open(
                &dir.join("missing.md"),
                &Settings::default(),
                Scheme::Dark,
                fonts
            )
            .is_err()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_refuse_to_open_when_a_key_override_is_wrong() {
        let dir = std::env::temp_dir().join(format!("limpid-view-keys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.md");
        std::fs::write(&path, "text").unwrap();
        let settings = Settings::parse("[view.keys]\nnext_blok = \"j\"\n").unwrap();
        let fonts = Rc::new(RefCell::new(Fonts::new()));
        let error = DocPage::open(&path, &settings, Scheme::Dark, fonts)
            .err()
            .unwrap();
        assert!(error.contains("next_blok"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_apply_view_settings_when_building_the_theme() {
        let settings = Settings::parse(
            "[view]\nfont = \"Inter\"\nmono_font = \"Hack\"\nfont_size = 20\nline_height = 1.4\n\
             content_width = 700\nrail_width = 180\nscroll_fraction = 0.25\ntheme = \"light\"\n",
        )
        .unwrap();
        let theme = theme_for(&settings, Scheme::Dark);
        assert_eq!(theme.scheme, Scheme::Light);
        assert_eq!(theme.font_size, 20.0);
        assert_eq!(theme.line_height, 1.4);
        assert_eq!(theme.content_width, 700.0);
        assert_eq!(theme.rail_width, 180.0);
        assert_eq!(theme.scroll_fraction, 0.25);
        assert_eq!(theme.families.sans, "Inter");
        assert_eq!(theme.families.mono, "Hack");
    }

    #[test]
    fn should_follow_the_cli_scheme_when_view_theme_is_auto() {
        let theme = theme_for(&Settings::default(), Scheme::Light);
        assert_eq!(theme.scheme, Scheme::Light);
    }

    #[test]
    fn should_let_view_font_size_win_when_it_equals_the_default() {
        let settings =
            Settings::parse("[view]\nfont_size = 20\n[style]\nfont_size = 17\n").unwrap();
        assert_eq!(theme_for(&settings, Scheme::Dark).font_size, 20.0);
    }

    #[test]
    fn should_let_view_font_size_win_when_style_font_size_is_set() {
        let settings =
            Settings::parse("[view]\nfont_size = 22\n[style]\nfont_size = 17\n").unwrap();
        assert_eq!(theme_for(&settings, Scheme::Dark).font_size, 22.0);
    }

    #[test]
    fn should_keep_the_style_font_size_when_view_font_size_is_untouched() {
        let settings = Settings::parse("[style]\nfont_size = 22\n").unwrap();
        assert_eq!(theme_for(&settings, Scheme::Dark).font_size, 22.0);
    }

    #[test]
    fn should_ignore_nonsense_view_values_when_building_the_theme() {
        // `Settings::parse` rejects these; the theme must still cope with a
        // hand-built `Settings`.
        let mut settings = Settings::default();
        settings.view.line_height = -1.0;
        settings.view.scroll_fraction = 0.0;
        settings.view.font = "  ".into();
        settings.view.content_width = 0;
        let theme = theme_for(&settings, Scheme::Dark);
        assert_eq!(theme.line_height, 1.65);
        assert_eq!(theme.scroll_fraction, 0.5);
        assert_eq!(theme.families.sans, "sans-serif");
        assert_eq!(theme.content_width, 860.0);
    }

    #[test]
    fn should_pass_view_layout_settings_through_when_building_options() {
        let settings = Settings::parse("[view]\ncode_wrap = true\nrail = \"off\"\n").unwrap();
        let options = options_for(&settings);
        assert!(options.code_wrap);
        assert_eq!(options.rail, limpid_core::settings::RailMode::Off);
    }

    #[test]
    fn should_scroll_a_wide_code_block_sideways_when_pressing_l_and_h() {
        let source = format!("```\n{}\n```\n", "w".repeat(500));
        let mut page = page(&source);
        paint(&mut page, 600, 400, 1.0);
        assert!(
            !page.handle_key(&Key::Character("h".into()), false),
            "already at the left edge"
        );
        assert!(page.handle_key(&Key::Character("l".into()), false));
        assert!(page.handle_key(&Key::Character("h".into()), false));
        for _ in 0..100 {
            page.handle_key(&Key::Character("l".into()), false);
        }
        assert!(
            !page.handle_key(&Key::Character("l".into()), false),
            "already at the right edge"
        );
    }

    // Chrome: the band, highlights and status bar.

    fn chrome_page(source: &str) -> DocPage {
        page(source).with_chrome(true)
    }

    #[test]
    fn should_paint_the_focus_band_behind_the_focused_block_only() {
        let mut page = chrome_page("one\n\ntwo\n\nthree\n\nfour\n");
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "j");
        press(&mut page, "j");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let layout = page.layout().unwrap();
        let gutter = (layout.column_x + layout.column_width - 14.0) as usize;
        let at = |block: usize| {
            let rect = layout.blocks[block].rect;
            pixels[(rect.y + rect.h / 2.0) as usize * 800 + gutter]
        };
        let bg = Theme::dark().bg.to_pixel();
        assert_eq!(at(1), bg, "second block is not focused");
        assert_ne!(at(2), bg, "third block carries the band");
        assert_eq!(at(3), bg);
    }

    #[test]
    fn should_leave_the_page_bare_when_chrome_is_off() {
        let mut bare = page("one\n\ntwo\n");
        let pixels = paint(&mut bare, 800, 600, 1.0);
        let bg = Theme::dark().bg.to_pixel();
        assert!(
            pixels[800 * 599..].iter().all(|&p| p == bg),
            "no status bar"
        );
        let layout = bare.layout().unwrap();
        let gutter = (layout.column_x + layout.column_width - 14.0) as usize;
        let y = (layout.blocks[0].rect.y + 4.0) as usize;
        assert_eq!(pixels[y * 800 + gutter], bg, "no focus band");
    }

    #[test]
    fn should_paint_the_status_bar_with_the_state_name_when_chrome_is_on() {
        let mut page = chrome_page("one\n\ntwo\n");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        assert_eq!(pixels[800 * 599 + 2], theme.surface.to_pixel());
        let bar = status::height(&theme, 1.0) as usize;
        let text_pixels = pixels[800 * (600 - bar)..]
            .iter()
            .filter(|&&p| p != theme.surface.to_pixel())
            .count();
        assert!(text_pixels > 50, "the label is drawn");
        assert_eq!(page.nav().state(), crate::nav::status::StateName::Page);
    }

    #[test]
    fn should_keep_the_document_above_the_status_bar_when_scrolling_to_the_end() {
        let mut page = chrome_page(&numbered(40));
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, "shift+g");
        paint(&mut page, 600, 400, 1.0);
        let bar = status::height(&Theme::dark(), 1.0);
        let layout = page.layout().unwrap();
        let last = layout.blocks.last().unwrap().rect.bottom();
        assert!(page.scroll() + (400.0 - bar) >= last);
        assert!(page.scroll() < layout.height);
    }

    #[test]
    fn should_highlight_matches_and_show_the_prompt_when_searching() {
        let mut page = chrome_page("alpha needle beta\n\nplain\n");
        let before = paint(&mut page, 800, 400, 1.0);
        press(&mut page, "/");
        type_line(&mut page, "needle");
        let typing = paint(&mut page, 800, 400, 1.0);
        assert_ne!(before, typing, "highlight and prompt appear while typing");
        press(&mut page, "enter");
        let after = paint(&mut page, 800, 400, 1.0);
        assert_ne!(typing, after);
        assert_eq!(page.nav().search().position(), Some((1, 1)));
        press(&mut page, "escape");
        let cleared = paint(&mut page, 800, 400, 1.0);
        assert_ne!(after, cleared);
    }

    #[test]
    fn should_draw_the_selection_band_taller_than_the_focus_band_when_in_visual_mode() {
        let mut page = chrome_page("one\n\ntwo\n\nthree\n");
        paint(&mut page, 800, 400, 1.0);
        let plain = paint(&mut page, 800, 400, 1.0);
        press(&mut page, "v");
        press(&mut page, "j");
        let visual = paint(&mut page, 800, 400, 1.0);
        let changed = plain.iter().zip(&visual).filter(|(a, b)| a != b).count();
        assert!(changed > 1000, "{changed}");
    }

    // Focus look.

    fn blend(base: crate::theme::Color, over: crate::theme::Color, alpha: u32) -> u32 {
        let mix = |b: u8, o: u8| (u32::from(o) * alpha + u32::from(b) * (255 - alpha) + 127) / 255;
        (mix(base.r, over.r) << 16) | (mix(base.g, over.g) << 8) | mix(base.b, over.b)
    }

    #[test]
    fn should_paint_a_soft_rounded_band_without_a_bar_when_a_text_block_is_focused() {
        let mut page = chrome_page("one\n\ntwo\n");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        let layout = page.layout().unwrap();
        let rect = layout.blocks[0].rect;
        let y = (rect.y + rect.h / 2.0) as usize;
        let left = (layout.column_x + layout.column_width - 14.0) as usize;
        let soft = blend(theme.bg, theme.teal, 15);
        assert_eq!(pixels[y * 800 + left], soft, "no bar on the left edge");
        let band = crate::nav::cursor::band_rect(layout, rect, 0.0);
        assert!(
            band.x < layout.column_x,
            "the band reaches left of the text"
        );
        let inside = y * 800 + (band.x + 1.0) as usize;
        assert_eq!(pixels[inside], soft, "the band starts at its own edge");
        let corner = (band.y as usize) * 800 + band.x as usize;
        assert_eq!(pixels[corner], theme.bg.to_pixel(), "corner is rounded");
    }

    #[test]
    fn should_drop_the_band_to_faint_when_the_mouse_moves() {
        let mut page = chrome_page("one\n\ntwo\n");
        let moved = PointerEvent::Moved { x: 0.0, y: 0.0 };
        assert!(page.pointer(moved));
        assert!(!page.pointer(moved), "already in mouse mode");
        assert_eq!(page.input_mode(), InputMode::Mouse);
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        let layout = page.layout().unwrap();
        let rect = layout.blocks[0].rect;
        let y = (rect.y + rect.h / 2.0) as usize;
        let left = (layout.column_x + layout.column_width - 14.0) as usize;
        assert_eq!(pixels[y * 800 + left], blend(theme.bg, theme.teal, 5));
    }

    #[test]
    fn should_return_to_keyboard_mode_when_a_key_is_pressed() {
        let mut page = chrome_page("one\n\ntwo\n");
        page.pointer(PointerEvent::Moved { x: 0.0, y: 0.0 });
        press(&mut page, "j");
        assert_eq!(page.input_mode(), InputMode::Keyboard);
    }

    #[test]
    fn should_outline_a_code_block_and_leave_the_gutter_bare_when_it_is_focused() {
        let mut page = chrome_page("```\ncode\n```\n\ntext\n");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        let layout = page.layout().unwrap();
        let rect = layout.blocks[0].rect;
        let mid = (rect.y + rect.h / 2.0) as usize;
        let gutter = (layout.column_x - 5.0) as usize;
        assert_eq!(pixels[mid * 800 + gutter], theme.bg.to_pixel(), "no band");
        let edge = blend(theme.bg, theme.teal, 128);
        let x = (layout.column_x + rect.x + rect.w / 2.0) as usize;
        let above = (rect.y - 3.0) as usize;
        assert_eq!(pixels[above * 800 + x], edge, "outline above the block");
    }

    #[test]
    fn should_paint_the_outline_fainter_when_the_mouse_leads() {
        let mut page = chrome_page("```\ncode\n```\n\ntext\n");
        page.pointer(PointerEvent::Moved { x: 0.0, y: 0.0 });
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        let layout = page.layout().unwrap();
        let rect = layout.blocks[0].rect;
        let x = (layout.column_x + rect.x + rect.w / 2.0) as usize;
        let above = (rect.y - 3.0) as usize;
        assert_eq!(pixels[above * 800 + x], blend(theme.bg, theme.teal, 38));
    }

    #[test]
    fn should_paint_a_heading_teal_when_it_is_focused() {
        let mut page = chrome_page("## Title\n\ntext\n");
        let teal = Theme::dark().teal.to_pixel();
        let focused = paint(&mut page, 800, 600, 1.0);
        assert!(focused.contains(&teal), "heading text is teal");
        press(&mut page, "j");
        let moved = paint(&mut page, 800, 600, 1.0);
        assert!(!moved.contains(&teal), "heading is ink once focus leaves");
    }

    #[test]
    fn should_paint_no_band_behind_a_focused_heading() {
        let mut page = chrome_page("## Title\n\ntext\n");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let layout = page.layout().unwrap();
        let rect = layout.blocks[0].rect;
        let y = (rect.y + rect.h / 2.0) as usize;
        let left = (layout.column_x + layout.column_width - 14.0) as usize;
        assert_eq!(pixels[y * 800 + left], Theme::dark().bg.to_pixel());
    }

    #[test]
    fn should_keep_inline_code_blue_when_the_heading_is_focused() {
        let mut page = chrome_page("## Title `code`\n\ntext\n");
        let blue = Theme::dark().blue.to_pixel();
        let plain = {
            let mut other = chrome_page("## Title `code`\n\ntext\n");
            press(&mut other, "j");
            paint(&mut other, 800, 600, 1.0)
        };
        assert!(
            plain.contains(&blue),
            "code is blue in an unfocused heading"
        );
        let focused = paint(&mut page, 800, 600, 1.0);
        assert!(
            focused.contains(&blue),
            "code stays blue under the teal tint"
        );
    }

    #[test]
    fn should_paint_a_lone_visual_heading_as_text_colour_only() {
        let mut page = chrome_page("## Title\n\ntext\n");
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "v");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        assert!(pixels.contains(&theme.teal.to_pixel()));
        let layout = page.layout().unwrap();
        let rect = layout.blocks[0].rect;
        let y = (rect.y + rect.h / 2.0) as usize;
        let left = (layout.column_x + layout.column_width - 14.0) as usize;
        assert_eq!(pixels[y * 800 + left], theme.bg.to_pixel(), "no band");
    }

    #[test]
    fn should_band_the_heading_when_visual_reaches_the_next_block() {
        let mut page = chrome_page("## Title\n\ntext\n");
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "v");
        press(&mut page, "j");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let layout = page.layout().unwrap();
        let rect = layout.blocks[0].rect;
        let y = (rect.y + rect.h / 2.0) as usize;
        let left = (layout.column_x + layout.column_width - 14.0) as usize;
        assert_ne!(pixels[y * 800 + left], Theme::dark().bg.to_pixel());
    }

    #[test]
    fn should_keep_the_question_ring_teal_when_in_visual_mode() {
        let mut page = chrome_page("## Questions\n\n1. Which?\n   - A\n   - B\n");
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "j");
        press(&mut page, "v");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let layout = page.layout().unwrap();
        let field = layout
            .blocks
            .iter()
            .find(|block| matches!(block.content, crate::layout::Content::Pending(ref p) if p.kind == crate::layout::PendingKind::Field))
            .unwrap()
            .rect;
        let x = (layout.column_x + field.x + field.w / 2.0) as usize;
        let above = (field.y - 1.0) as usize;
        assert_eq!(pixels[above * 800 + x], Theme::dark().teal.to_pixel());
    }

    #[test]
    fn should_outline_a_question_in_solid_teal_when_it_is_focused() {
        let mut page = chrome_page("## Questions\n\n1. Which?\n   - A\n   - B\n");
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "j");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        let layout = page.layout().unwrap();
        let field = layout
            .blocks
            .iter()
            .find(|block| matches!(block.content, crate::layout::Content::Pending(ref p) if p.kind == crate::layout::PendingKind::Field))
            .unwrap()
            .rect;
        let x = (layout.column_x + field.x + field.w / 2.0) as usize;
        let above = (field.y - 1.0) as usize;
        assert_eq!(pixels[above * 800 + x], theme.teal.to_pixel());
        let mid = ((field.y + field.h / 2.0) as usize) * 800;
        assert_eq!(
            pixels[mid + (layout.column_x - 5.0) as usize],
            theme.bg.to_pixel(),
            "no band"
        );
    }

    #[test]
    fn should_paint_the_selection_at_the_plain_tint_when_in_visual_mode() {
        let mut page = chrome_page("one\n\ntwo\n\nthree\n");
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "v");
        press(&mut page, "j");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        let layout = page.layout().unwrap();
        let top = layout.blocks[0].rect;
        let y = (top.y + top.h / 2.0) as usize;
        let left = (layout.column_x + layout.column_width - 14.0) as usize;
        assert_eq!(pixels[y * 800 + left], blend(theme.bg, theme.teal, 31));
        let gap = ((top.bottom() + layout.blocks[1].rect.y) / 2.0) as usize;
        assert_eq!(
            pixels[gap * 800 + left],
            blend(theme.bg, theme.teal, 31),
            "continuous"
        );
    }

    #[test]
    fn should_outline_a_code_block_in_teal_above_the_selection_when_in_visual_mode() {
        let mut page = chrome_page("text\n\n```\ncode\n```\n\nafter\n");
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "v");
        press(&mut page, "j");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        let layout = page.layout().unwrap();
        let rect = layout.blocks[1].rect;
        let x = (layout.column_x + rect.x + rect.w / 2.0) as usize;
        let above = (rect.y - 3.0) as usize;
        assert_eq!(pixels[above * 800 + x], theme.teal.to_pixel());
    }

    #[test]
    fn should_keep_a_table_on_the_page_background_when_inside_a_visual_selection() {
        let mut page =
            chrome_page("text\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n| 5 | 6 |\n\nafter\n");
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "v");
        press(&mut page, "j");
        let pixels = paint(&mut page, 800, 600, 1.0);
        let theme = Theme::dark();
        let layout = page.layout().unwrap();
        let rect = layout.blocks[1].rect;
        let tinted = blend(theme.bg, theme.teal, 31).to_owned();
        // Inset past the rounded corners, where the band may show.
        let (left, right) = (
            (layout.column_x + rect.x + 12.0) as usize,
            (layout.column_x + rect.right() - 12.0) as usize,
        );
        let leaked = (rect.y as usize + 12..rect.bottom() as usize - 12)
            .flat_map(|y| (left..right).map(move |x| (x, y)))
            .filter(|&(x, y)| pixels[y * 800 + x] == tinted)
            .count();
        assert_eq!(leaked, 0, "selection must not show through the table");
    }

    // Zoom, rail, reload.

    #[test]
    fn should_change_the_font_size_and_relayout_when_zooming() {
        let mut page = chrome_page("some text here\n");
        paint(&mut page, 600, 400, 1.0);
        let base = page.font_size();
        let height = page.layout().unwrap().height;
        press(&mut page, "+");
        paint(&mut page, 600, 400, 1.0);
        assert!(page.font_size() > base);
        assert!(page.layout().unwrap().height > height);
        press(&mut page, "-");
        press(&mut page, "-");
        paint(&mut page, 600, 400, 1.0);
        assert!(page.font_size() < base);
        press(&mut page, "0");
        assert_eq!(page.font_size(), base);
    }

    #[test]
    fn should_stop_zooming_at_the_configured_limits() {
        let mut page = chrome_page("text\n");
        paint(&mut page, 600, 400, 1.0);
        let base = page.font_size();
        for _ in 0..200 {
            press(&mut page, "+");
        }
        assert!((page.font_size() / base - 3.0).abs() < 0.01);
        for _ in 0..400 {
            press(&mut page, "-");
        }
        assert!((page.font_size() / base - 0.5).abs() < 0.01);
    }

    #[test]
    fn should_zoom_in_steps_of_a_tenth_when_pressing_plus_and_minus() {
        let mut page = chrome_page("text\n");
        paint(&mut page, 600, 400, 1.0);
        let base = page.font_size();
        for _ in 0..3 {
            press(&mut page, "+");
        }
        assert!((page.font_size() / base - 1.3).abs() < 1e-4);
        press(&mut page, "-");
        assert!((page.font_size() / base - 1.2).abs() < 1e-4);
    }

    #[test]
    fn should_flash_the_zoom_level_when_zooming() {
        let mut page = chrome_page("text\n");
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, "+");
        assert_eq!(page.nav().status_view(page.now_ms()).message, "Zoom 110%");
    }

    struct Remembers(std::rc::Rc<std::cell::RefCell<Vec<f32>>>);

    impl ZoomMemory for Remembers {
        fn remember(&self, zoom: f32) {
            self.0.borrow_mut().push(zoom);
        }
    }

    fn remembering_page() -> (DocPage, std::rc::Rc<std::cell::RefCell<Vec<f32>>>) {
        let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let page = chrome_page("text\n").with_zoom_memory(Box::new(Remembers(log.clone())));
        (page, log)
    }

    #[test]
    fn should_start_at_the_given_zoom_when_one_is_set() {
        let mut page = chrome_page("text\n");
        paint(&mut page, 600, 400, 1.0);
        let base = page.font_size();
        let mut page = chrome_page("text\n").with_zoom(1.4);
        paint(&mut page, 600, 400, 1.0);
        assert!((page.font_size() / base - 1.4).abs() < 1e-4);
        assert_eq!(page.nav().status_view(page.now_ms()).message, "");
    }

    #[test]
    fn should_clamp_the_starting_zoom_when_it_is_out_of_range() {
        let mut page = chrome_page("text\n");
        paint(&mut page, 600, 400, 1.0);
        let base = page.font_size();
        let mut high = chrome_page("text\n").with_zoom(5.0);
        paint(&mut high, 600, 400, 1.0);
        assert!((high.font_size() / base - 3.0).abs() < 1e-4);
        let mut low = chrome_page("text\n").with_zoom(0.1);
        paint(&mut low, 600, 400, 1.0);
        assert!((low.font_size() / base - 0.5).abs() < 1e-4);
        let mut nan = chrome_page("text\n").with_zoom(f32::NAN);
        paint(&mut nan, 600, 400, 1.0);
        assert_eq!(nan.font_size(), base);
    }

    #[test]
    fn should_notify_the_zoom_memory_when_zooming() {
        let (mut page, log) = remembering_page();
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, "+");
        press(&mut page, "+");
        press(&mut page, "-");
        assert_eq!(*log.borrow(), vec![1.1, 1.2, 1.1]);
    }

    #[test]
    fn should_notify_the_zoom_memory_with_one_when_resetting() {
        let (mut page, log) = remembering_page();
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, "+");
        press(&mut page, "0");
        assert_eq!(*log.borrow(), vec![1.1, 1.0]);
    }

    #[test]
    fn should_not_notify_the_zoom_memory_when_the_zoom_is_unchanged() {
        let (mut page, log) = remembering_page();
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, "0");
        assert!(log.borrow().is_empty());
        let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut page = chrome_page("text\n")
            .with_zoom(3.0)
            .with_zoom_memory(Box::new(Remembers(log.clone())));
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, "+");
        assert!(log.borrow().is_empty());
    }

    #[test]
    fn should_toggle_the_rail_when_pressing_t() {
        let mut page = chrome_page("# One\n\ntext\n\n## Two\n\ntext\n");
        paint(&mut page, 1400, 600, 1.0);
        assert!(page.layout().unwrap().rail.is_some());
        press(&mut page, "t");
        paint(&mut page, 1400, 600, 1.0);
        assert!(page.layout().unwrap().rail.is_none());
        press(&mut page, "f1");
        paint(&mut page, 1400, 600, 1.0);
        assert!(page.layout().unwrap().rail.is_some());
    }

    #[test]
    fn should_keep_contents_out_of_block_focus_in_wide_and_narrow_windows() {
        let source = "# One\n\nfirst paragraph\n\n## Two\n\nsecond paragraph\n";
        for width in [700, 1400] {
            let mut page = chrome_page(source);
            paint(&mut page, width, 600, 1.0);
            assert_eq!(focused(&page), "# One");
            if width == 700 {
                page.toggle_contents();
                paint(&mut page, width, 600, 1.0);
                assert!(page.layout().unwrap().compact.as_ref().unwrap().open);
            } else {
                assert!(page.layout().unwrap().rail.is_some());
            }
            assert_eq!(focused(&page), "# One");
            press(&mut page, "j");
            assert_eq!(focused(&page), "first paragraph");
            press(&mut page, "j");
            assert_eq!(focused(&page), "## Two");
            press(&mut page, "k");
            assert_eq!(focused(&page), "first paragraph");
        }
    }

    #[test]
    fn should_toggle_the_compact_contents_when_pressing_t_in_a_narrow_window() {
        let mut page = chrome_page("# One\n\ntext\n\n## Two\n\ntext\n");
        let open = |page: &DocPage| page.layout().unwrap().compact.as_ref().map(|c| c.open);
        paint(&mut page, 700, 600, 1.0);
        assert_eq!(open(&page), Some(false), "closed by default");
        press(&mut page, "t");
        paint(&mut page, 700, 600, 1.0);
        assert_eq!(open(&page), Some(true));
        assert!(page.layout().unwrap().rail.is_none());
        press(&mut page, "f1");
        paint(&mut page, 700, 600, 1.0);
        assert_eq!(open(&page), Some(false));
    }

    #[test]
    fn should_toggle_the_rail_and_not_the_contents_when_pressing_t_in_a_wide_window() {
        let mut page = chrome_page("# One\n\ntext\n\n## Two\n\ntext\n");
        paint(&mut page, 1400, 600, 1.0);
        press(&mut page, "t");
        paint(&mut page, 1400, 600, 1.0);
        assert!(page.layout().unwrap().compact.is_none());
    }

    #[test]
    fn should_follow_the_focused_block_when_the_last_input_was_a_key() {
        let source: String = (0..6).map(|n| format!("## H{n}\n\ntext\n\n")).collect();
        let mut page = chrome_page(&source);
        paint(&mut page, 1400, 600, 1.0);
        assert_eq!(page.input_mode(), InputMode::Keyboard);
        press(&mut page, "G");
        paint(&mut page, 1400, 600, 1.0);
        let layout = page.layout().unwrap();
        assert_eq!(layout.rail_follow, RailFollow::Block(11));
    }

    #[test]
    fn should_follow_the_scroll_position_when_the_last_input_was_the_mouse() {
        let mut page = chrome_page("## One\n\ntext\n\n## Two\n\ntext\n");
        press(&mut page, "G");
        page.set_input_mode(InputMode::Mouse);
        paint(&mut page, 1400, 600, 1.0);
        let follow = page.layout().unwrap().rail_follow;
        assert!(matches!(follow, RailFollow::Scroll { .. }), "{follow:?}");
        press(&mut page, "k");
        assert_eq!(page.input_mode(), InputMode::Keyboard);
    }

    #[test]
    fn should_focus_the_block_under_the_pointer_when_the_mouse_clicks() {
        let mut page = chrome_page("one\n\ntwo\n");
        paint(&mut page, 800, 600, 1.0);
        assert_eq!(focused(&page), "one");
        let layout = page.layout().unwrap();
        let second = layout.blocks[1].rect;
        let x = layout.column_x + 10.0;
        let y = second.y + second.h / 2.0 - page.scroll();
        assert!(page.pointer(PointerEvent::Moved { x, y }));
        assert_eq!(focused(&page), "one", "hover does not move the cursor");
        assert!(page.pointer(PointerEvent::Button {
            button: winit::event::MouseButton::Left,
            state: ElementState::Pressed,
        }));
        assert_eq!(focused(&page), "two");
        assert!(
            !page.pointer(PointerEvent::Moved { x, y }),
            "the same block does not move focus again"
        );
    }

    #[test]
    fn should_keep_focus_in_view_when_the_wheel_scrolls_the_page() {
        let mut page = chrome_page(&numbered(200));
        paint(&mut page, 400, 300, 1.0);
        let before = page.scroll();
        assert!(page.pointer(PointerEvent::Wheel { lines: 3.0 }));
        assert!(page.scroll() > before, "the wheel scrolled the view");
        for _ in 0..20 {
            page.pointer(PointerEvent::Wheel { lines: 3.0 });
        }
        let layout = page.layout().unwrap();
        let stop = page.nav().cursor().stop(layout).unwrap();
        let scroll = page.scroll();
        let viewport = page.viewport_height;
        assert!(
            stop.rect.bottom() > scroll && stop.rect.y < scroll + viewport,
            "focus stays on screen after scrolling down"
        );
        let after_down = page.scroll();
        for _ in 0..80 {
            page.pointer(PointerEvent::Wheel { lines: -3.0 });
        }
        assert!(page.scroll() < after_down, "the wheel scrolled back up");
    }

    /// The page scrolled to the top with the pointer over the middle of the
    /// block at `path` (child indices from a top-level block).
    fn hover_block(page: &mut DocPage, top: usize, path: &[usize]) {
        let layout = page.layout().unwrap();
        let mut block = &layout.blocks[top];
        for at in path {
            block = &block.children()[*at];
        }
        let x = layout.column_x + block.rect.x + block.rect.w / 2.0;
        let y = block.rect.y + block.rect.h / 2.0 - page.scroll();
        page.pointer(PointerEvent::Moved { x, y });
    }

    fn wide_code() -> String {
        format!("intro\n\n```\n{}\n```\n", "w".repeat(400))
    }

    #[test]
    fn should_scroll_code_sideways_when_the_trackpad_scrolls_sideways_over_it() {
        let mut page = chrome_page(&wide_code());
        paint(&mut page, 800, 600, 1.0);
        hover_block(&mut page, 1, &[]);
        assert!(page.pointer(PointerEvent::HScroll { dx: 100.0 }));
        let layout = page.layout().unwrap();
        assert_eq!(layout.blocks[1].scroll_x(), Some(100.0));
        assert_eq!(page.scroll(), 0.0, "the page does not move");
        assert!(page.pointer(PointerEvent::HScroll { dx: -40.0 }));
        assert_eq!(page.layout().unwrap().blocks[1].scroll_x(), Some(60.0));
    }

    #[test]
    fn should_scroll_code_sideways_when_the_wheel_turns_sideways_over_it() {
        let mut page = chrome_page(&wide_code());
        paint(&mut page, 800, 600, 1.0);
        hover_block(&mut page, 1, &[]);
        assert!(page.pointer(PointerEvent::HWheel { columns: 1.0 }));
        assert!(page.layout().unwrap().blocks[1].scroll_x().unwrap() > 0.0);
    }

    #[test]
    fn should_not_scroll_sideways_when_the_pointer_is_not_over_a_wide_block() {
        let mut page = chrome_page(&wide_code());
        paint(&mut page, 800, 600, 1.0);
        hover_block(&mut page, 0, &[]);
        assert!(!page.pointer(PointerEvent::HScroll { dx: 100.0 }));
        assert_eq!(page.layout().unwrap().blocks[1].scroll_x(), Some(0.0));
    }

    #[test]
    fn should_not_scroll_sideways_when_the_pointer_has_not_moved_yet() {
        let mut page = chrome_page(&wide_code());
        paint(&mut page, 800, 600, 1.0);
        page.pointer(PointerEvent::HScroll { dx: 100.0 });
        assert_eq!(page.layout().unwrap().blocks[1].scroll_x(), Some(0.0));
    }

    #[test]
    fn should_stop_exactly_at_the_end_when_scrolling_far_past_the_longest_line() {
        let mut page = chrome_page(&wide_code());
        paint(&mut page, 800, 600, 1.0);
        hover_block(&mut page, 1, &[]);
        page.pointer(PointerEvent::HScroll { dx: 1e7 });
        let block = &page.layout().unwrap().blocks[1];
        let crate::layout::Content::Code {
            text_width,
            gutter,
            border,
            ..
        } = &block.content
        else {
            panic!("not code");
        };
        let visible = block.rect.w - 2.0 * border - 2.0 * gutter;
        assert_eq!(block.scroll_x(), Some(text_width - visible));
        assert!(
            !page.pointer(PointerEvent::HScroll { dx: 1.0 }),
            "no further"
        );
    }

    #[test]
    fn should_still_scroll_the_page_when_the_wheel_turns_vertically_over_wide_code() {
        let source = format!("{}{}", wide_code(), numbered(80));
        let mut page = chrome_page(&source);
        paint(&mut page, 800, 300, 1.0);
        hover_block(&mut page, 1, &[]);
        assert!(page.pointer(PointerEvent::Wheel { lines: 3.0 }));
        assert!(page.scroll() > 0.0);
        assert_eq!(page.layout().unwrap().blocks[1].scroll_x(), Some(0.0));
    }

    #[test]
    fn should_scroll_code_sideways_when_it_is_nested_in_a_list() {
        let source = format!("- item\n\n  ```\n  {}\n  ```\n", "w".repeat(400));
        let mut page = chrome_page(&source);
        paint(&mut page, 800, 600, 1.0);
        fn find(block: &crate::layout::LaidBlock) -> Option<Vec<usize>> {
            if block.scroll_x().is_some() {
                return Some(Vec::new());
            }
            block.children().iter().enumerate().find_map(|(at, child)| {
                let mut path = find(child)?;
                path.insert(0, at);
                Some(path)
            })
        }
        let path = find(&page.layout().unwrap().blocks[0]).expect("a wide block in the list");
        assert!(!path.is_empty(), "the block is nested");
        hover_block(&mut page, 0, &path);
        assert!(page.pointer(PointerEvent::HScroll { dx: 50.0 }));
        let mut block = &page.layout().unwrap().blocks[0];
        for at in &path {
            block = &block.children()[*at];
        }
        assert_eq!(block.scroll_x(), Some(50.0));
    }

    #[test]
    fn should_scroll_a_wide_table_sideways_when_the_trackpad_scrolls_over_it() {
        let source = format!("| a | b |\n|---|---|\n| {} | x |\n", "w".repeat(400));
        let mut page = chrome_page(&source);
        paint(&mut page, 800, 600, 1.0);
        hover_block(&mut page, 0, &[]);
        assert!(page.pointer(PointerEvent::HScroll { dx: 30.0 }));
        assert_eq!(page.layout().unwrap().blocks[0].scroll_x(), Some(30.0));
    }

    #[test]
    fn should_keep_the_offset_within_bounds_when_zooming_a_scrolled_block() {
        let mut page = chrome_page(&wide_code());
        paint(&mut page, 800, 600, 1.0);
        hover_block(&mut page, 1, &[]);
        page.pointer(PointerEvent::HScroll { dx: 1e7 });
        for key in ["+", "+", "+", "-"] {
            press(&mut page, key);
            paint(&mut page, 800, 600, 1.0);
            let block = &page.layout().unwrap().blocks[1];
            let at = block.scroll_x().unwrap_or(0.0);
            assert!((0.0..=block.max_scroll_x()).contains(&at), "{at}");
        }
    }

    #[test]
    fn should_focus_the_last_block_when_the_wheel_scrolls_past_it() {
        let mut page = chrome_page(&numbered(20));
        paint(&mut page, 400, 300, 1.0);
        for _ in 0..100 {
            page.pointer(PointerEvent::Wheel { lines: 3.0 });
        }
        assert_eq!(focused(&page), "line 19");
    }

    #[test]
    fn should_show_the_contents_block_open_when_toggled_in_a_narrow_window() {
        let mut page = chrome_page("## One\n\ntext\n\n## Two\n\ntext\n");
        paint(&mut page, 700, 600, 1.0);
        assert!(
            page.layout()
                .unwrap()
                .compact
                .as_ref()
                .is_some_and(|c| !c.open)
        );
        page.toggle_contents();
        paint(&mut page, 700, 600, 1.0);
        assert!(
            page.layout()
                .unwrap()
                .compact
                .as_ref()
                .is_some_and(|c| c.open)
        );
    }

    #[test]
    fn should_reread_the_file_and_keep_the_place_when_pressing_r() {
        let dir = std::env::temp_dir().join(format!("limpid-view-reload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        std::fs::write(&path, numbered(100)).unwrap();
        let fonts = Rc::new(RefCell::new(Fonts::new()));
        let mut page = DocPage::open(&path, &Settings::default(), Scheme::Dark, fonts).unwrap();
        paint(&mut page, 500, 300, 1.0);
        for _ in 0..30 {
            press(&mut page, "j");
        }
        paint(&mut page, 500, 300, 1.0);
        let top_before = {
            let layout = page.layout().unwrap();
            let index = layout.block_at(page.scroll()).unwrap();
            page.doc().source[page.doc().blocks[index].src.clone()]
                .trim()
                .to_owned()
        };
        // New text above shifts everything down; the viewport stays on the
        // same lines.
        let mut changed = "A new first paragraph.\n\n".to_owned();
        changed.push_str(&numbered(100));
        std::fs::write(&path, changed).unwrap();
        assert!(press(&mut page, "r"));
        paint(&mut page, 500, 300, 1.0);
        assert_eq!(page.doc().blocks.len(), 101);
        let layout = page.layout().unwrap();
        let index = layout.block_at(page.scroll()).unwrap();
        let top_after = page.doc().source[page.doc().blocks[index].src.clone()]
            .trim()
            .to_owned();
        assert_eq!(top_after, top_before);
        assert_eq!(focused(&page), "line 30");
        assert_eq!(page.nav().status_view(page.now_ms()).message, "Reloaded");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_report_no_change_when_refreshing_hashes_no_block_shows() {
        let mut page = chrome_page("plain text\n");
        assert!(
            !page.refresh_pending(&["abcd".to_owned()]),
            "nothing laid out yet"
        );
        paint(&mut page, 500, 300, 1.0);
        assert!(!page.refresh_pending(&["abcd".to_owned()]));
        assert!(!page.refresh_pending(&[]));
    }

    #[test]
    fn should_say_so_when_reloading_a_page_without_a_file() {
        let mut page = chrome_page("text\n");
        paint(&mut page, 500, 300, 1.0);
        press(&mut page, "r");
        assert_eq!(
            page.nav().status_view(page.now_ms()).message,
            "nothing to reload"
        );
    }

    #[test]
    fn should_flash_when_the_file_vanished_before_reloading() {
        let dir = std::env::temp_dir().join(format!("limpid-view-gone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("doc.md");
        std::fs::write(&path, "text\n").unwrap();
        let fonts = Rc::new(RefCell::new(Fonts::new()));
        let mut page = DocPage::open(&path, &Settings::default(), Scheme::Dark, fonts).unwrap();
        paint(&mut page, 500, 300, 1.0);
        std::fs::remove_dir_all(&dir).unwrap();
        press(&mut page, "r");
        let message = page.nav().status_view(page.now_ms()).message;
        assert!(message.starts_with("reload failed"), "{message}");
        assert_eq!(page.doc().blocks.len(), 1, "the old text stays");
    }

    // Closing.

    struct Closed(Rc<Cell<Option<CloseKind>>>, bool);

    impl Closer for Closed {
        fn close(&self, kind: CloseKind) -> bool {
            self.0.set(Some(kind));
            self.1
        }
    }

    #[test]
    fn should_pass_q_and_qa_up_to_the_window_and_close_through_the_closer() {
        let seen = Rc::new(Cell::new(None));
        let mut page = chrome_page("text\n").with_closer(Box::new(Closed(seen.clone(), true)));
        paint(&mut page, 500, 300, 1.0);
        press(&mut page, ":");
        type_line(&mut page, "q");
        press(&mut page, "enter");
        assert_eq!(
            page.take_requests(),
            vec![WindowRequest::Command(BufferCommand::Quit {
                force: false,
                write: false
            })]
        );
        assert_eq!(
            seen.get(),
            None,
            "the window decides, then closes each page"
        );
        press(&mut page, ":");
        type_line(&mut page, "qa");
        press(&mut page, "enter");
        assert_eq!(
            page.take_requests(),
            vec![WindowRequest::Command(BufferCommand::QuitAll {
                force: false
            })]
        );
        page.close_requested();
        assert_eq!(seen.get(), Some(CloseKind::Window));
    }

    #[test]
    fn should_flash_when_the_window_cannot_be_closed() {
        let seen = Rc::new(Cell::new(None));
        let mut page = chrome_page("text\n").with_closer(Box::new(Closed(seen, false)));
        paint(&mut page, 500, 300, 1.0);
        page.close_requested();
        let message = page.nav().status_view(page.now_ms()).message;
        assert_eq!(message, "this page cannot close itself");
        let mut loose = chrome_page("text\n");
        paint(&mut loose, 500, 300, 1.0);
        loose.close_requested();
        assert_eq!(
            loose.nav().status_view(loose.now_ms()).message,
            "this page cannot close itself"
        );
    }

    #[test]
    fn should_write_a_fenced_page_when_a_shell_command_finishes() {
        let run = shell::Run {
            command: "echo hi".into(),
            output: "hi\n".into(),
            success: true,
        };
        let path = write_shell_page(&run).unwrap();
        let page = std::fs::read_to_string(&path).unwrap();
        assert!(page.contains("# `!echo hi`"));
        assert!(page.contains("```text\nhi\n```"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn should_lengthen_the_fence_when_the_output_contains_backticks() {
        let run = shell::Run {
            command: "x".into(),
            output: "```\n".into(),
            success: true,
        };
        let path = write_shell_page(&run).unwrap();
        let page = std::fs::read_to_string(&path).unwrap();
        assert!(page.contains("````text"), "{page}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn should_ask_for_a_fleeting_buffer_when_a_shell_command_finishes() {
        let mut page = chrome_page("text\n");
        paint(&mut page, 500, 300, 1.0);
        page.shell.start("echo hi", Path::new("/"));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut requests = Vec::new();
        while requests.is_empty() && Instant::now() < deadline {
            page.tick();
            requests = page.take_requests();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(&requests[..], [WindowRequest::Fleeting(_)]),
            "{requests:?}"
        );
    }

    #[test]
    fn should_close_only_the_buffer_when_q_or_escape_is_pressed_on_a_fleeting_page() {
        for key in ["q", "escape"] {
            let mut page = chrome_page("text\n");
            page.set_fleeting(true);
            paint(&mut page, 500, 300, 1.0);
            press(&mut page, key);
            let requests = page.take_requests();
            assert!(
                requests.iter().any(|request| matches!(
                    request,
                    WindowRequest::Command(BufferCommand::Delete { target: None, .. })
                )),
                "{key}: {requests:?}"
            );
        }
    }

    // Yank and actions through the page.

    struct Copies(Rc<RefCell<Vec<String>>>);

    impl Clipboard for Copies {
        fn copy(&mut self, text: &str) -> Result<(), String> {
            self.0.borrow_mut().push(text.to_owned());
            Ok(())
        }
    }

    #[test]
    fn should_hand_yanked_text_to_the_clipboard_when_pressing_yy() {
        let copies = Rc::new(RefCell::new(Vec::new()));
        let mut page = chrome_page("first\n\n```\ncode\n```\n")
            .with_clipboard(Box::new(Copies(copies.clone())));
        paint(&mut page, 500, 300, 1.0);
        press(&mut page, "y");
        press(&mut page, "y");
        press(&mut page, "j");
        press(&mut page, "y");
        press(&mut page, "y");
        assert_eq!(*copies.borrow(), vec!["first\n", "code\n"]);
    }

    #[test]
    fn should_not_run_any_command_when_a_bare_page_yanks() {
        let mut page = page("first\n");
        paint(&mut page, 500, 300, 1.0);
        press(&mut page, "y");
        press(&mut page, "y");
        let message = page.nav().status_view(page.now_ms()).message;
        assert!(message.starts_with("Yank failed"), "{message}");
    }

    struct Recording(Rc<RefCell<Vec<FeedbackAction>>>);

    impl PageActions for Recording {
        fn feedback(&mut self, action: FeedbackAction, _: Option<&Range<usize>>) -> ActionResult {
            self.0.borrow_mut().push(action);
            ActionResult::Done("ok".into())
        }
        fn digit_selects_option(&self, _: &Range<usize>) -> bool {
            true
        }
    }

    #[test]
    fn should_route_digits_to_the_page_actions_when_a_question_is_focused() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut page = chrome_page("text\n").with_actions(Box::new(Recording(log.clone())));
        paint(&mut page, 500, 300, 1.0);
        press(&mut page, "2");
        press(&mut page, "c");
        assert_eq!(
            *log.borrow(),
            vec![FeedbackAction::PickOption(2), FeedbackAction::OpenComment]
        );
    }

    #[test]
    fn should_use_remapped_keys_when_the_settings_have_overrides() {
        let settings = Settings::parse("[view.keys]\nnext_block = \"ctrl+n\"\n").unwrap();
        let mut page = DocPage::from_source(
            "one\n\ntwo\n",
            "t".into(),
            &settings,
            Scheme::Dark,
            Rc::new(RefCell::new(Fonts::new())),
        );
        paint(&mut page, 500, 300, 1.0);
        press(&mut page, "j");
        assert_eq!(focused(&page), "one");
        press(&mut page, "ctrl+n");
        assert_eq!(focused(&page), "two");
    }

    #[test]
    fn should_fall_back_to_the_defaults_and_say_why_when_a_bare_page_has_bad_keys() {
        let settings = Settings::parse("[view.keys]\nnope = \"j\"\n").unwrap();
        let mut page = DocPage::from_source(
            "one\n\ntwo\n",
            "t".into(),
            &settings,
            Scheme::Dark,
            Rc::new(RefCell::new(Fonts::new())),
        );
        paint(&mut page, 500, 300, 1.0);
        press(&mut page, "j");
        assert_eq!(focused(&page), "two");
        let message = page.nav().status_view(page.now_ms()).message;
        assert!(message.contains("nope"), "{message}");
    }

    #[test]
    fn should_type_into_the_prompt_instead_of_moving_when_the_command_line_is_open() {
        let mut page = chrome_page("one\n\ntwo\n");
        paint(&mut page, 500, 300, 1.0);
        press(&mut page, ":");
        type_line(&mut page, "jj");
        assert_eq!(focused(&page), "one");
        press(&mut page, "escape");
        press(&mut page, "j");
        assert_eq!(focused(&page), "two");
        let chord = Chord::parse("j").unwrap();
        assert_eq!(chord.key, "j");
    }

    // Opening without waiting for the parse.

    fn scratch_file(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("limpid-page-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}.md"));
        std::fs::write(&path, text).unwrap();
        path
    }

    fn slow_loader(mode: Mode, delay: Duration) -> Loader {
        Loader::new(mode, &Settings::default()).with_parser(std::sync::Arc::new(
            move |source, mode, settings| {
                std::thread::sleep(delay);
                parse(source, mode, settings)
            },
        ))
    }

    fn fonts() -> SharedFonts {
        Rc::new(RefCell::new(Fonts::new()))
    }

    fn tick_until_loaded(page: &mut DocPage) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while page.parsing() {
            assert!(Instant::now() < deadline, "the parse never finished");
            page.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        page.tick();
    }

    #[test]
    fn should_open_and_paint_the_background_when_the_parse_is_slow() {
        let path = scratch_file("slow", "# Heading\n\nbody\n");
        let begun = Instant::now();
        let mut settings = Settings::default();
        settings.view.path_bar = false;
        let mut page = DocPage::open_async_with(
            &path,
            &settings,
            Scheme::Dark,
            fonts(),
            slow_loader(Mode::File, Duration::from_millis(500)),
        )
        .unwrap();
        let pixels = paint(&mut page, 400, 300, 1.0);
        assert!(
            begun.elapsed() < Duration::from_millis(400),
            "opening and painting must not wait for the parse"
        );
        assert!(page.loading() && page.parsing());
        assert!(
            pixels[..400 * 240]
                .iter()
                .all(|&pixel| pixel == Theme::dark().bg.to_pixel()),
            "only the background above the status bar until the text arrives"
        );
        assert!(page.wants_ticks(), "the window must keep asking for ticks");
        assert!(page.tick_period() <= LOAD_POLL_INTERVAL);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_title_the_window_with_the_file_stem_until_the_heading_arrives() {
        let path = scratch_file("stem-title", "# Real title\n\nbody\n");
        let mut page = DocPage::open_async_with(
            &path,
            &Settings::default(),
            Scheme::Dark,
            fonts(),
            slow_loader(Mode::File, Duration::from_millis(100)),
        )
        .unwrap();
        assert_eq!(page.title(), "stem-title");
        tick_until_loaded(&mut page);
        assert_eq!(page.title(), "Real title");
        assert!(!page.loading());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_give_feedback_the_heading_title_when_the_document_arrives_after_it_was_attached() {
        let path = scratch_file("feedback-title", "# Fix the parser\n\nbody\n");
        let page = DocPage::open_async_with(
            &path,
            &Settings::default(),
            Scheme::Dark,
            fonts(),
            slow_loader(Mode::File, Duration::from_millis(100)),
        )
        .unwrap();
        let handoff = Handoff {
            path: path.clone(),
            theme: Scheme::Dark,
            source: None,
            source_hash: None,
            source_backed: false,
            args: Vec::new(),
            cwd: None,
        };
        let feedback = Feedback::new(handoff, page.title(), &Settings::default());
        assert_eq!(feedback.title(), "feedback-title");
        let mut page = page.with_feedback(feedback);
        tick_until_loaded(&mut page);
        assert_eq!(page.feedback().unwrap().title(), "Fix the parser");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_report_a_repaint_when_the_document_arrives_and_show_its_text() {
        let path = scratch_file("arrives", "# Hi\n\nsome body text\n");
        let mut page = DocPage::open_async(
            &path,
            &Settings::default(),
            Scheme::Dark,
            fonts(),
            Mode::File,
            None,
        )
        .unwrap();
        paint(&mut page, 400, 300, 1.0);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !page.tick() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(2));
        }
        let pixels = paint(&mut page, 400, 300, 1.0);
        assert!(pixels.iter().any(|&p| p != Theme::dark().bg.to_pixel()));
        assert!(!page.wants_ticks(), "nothing left to wait for");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_refuse_to_open_when_the_file_does_not_exist() {
        let error = DocPage::open_async(
            Path::new("/nonexistent-dir/none.md"),
            &Settings::default(),
            Scheme::Dark,
            fonts(),
            Mode::File,
            None,
        )
        .err()
        .expect("a missing file is an error");
        assert!(error.contains("/nonexistent-dir/none.md"), "{error}");
    }

    #[test]
    fn should_flash_and_stop_waiting_when_the_file_vanishes_before_it_is_read() {
        let path = scratch_file("vanishes", "text\n");
        let mut page = DocPage::open_async_with(
            &path,
            &Settings::default(),
            Scheme::Dark,
            fonts(),
            slow_loader(Mode::File, Duration::from_millis(1)),
        )
        .unwrap();
        // Whether the worker read the file first or not, the page must settle.
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        tick_until_loaded(&mut page);
        assert!(!page.loading() && !page.wants_ticks());
    }

    #[test]
    fn should_show_raw_html_as_text_when_the_page_is_an_agent_page() {
        let source = "Before\n\n<script>alert(1)</script>\n\nAfter\n";
        let path = scratch_file("agent", source);
        let mut page = DocPage::open_async(
            &path,
            &Settings::default(),
            Scheme::Dark,
            fonts(),
            Mode::Agent,
            None,
        )
        .unwrap();
        tick_until_loaded(&mut page);
        assert_eq!(page.mode(), Mode::Agent);
        let html: Vec<_> = page
            .doc()
            .blocks
            .iter()
            .filter_map(|block| match &block.kind {
                limpid_core::doc::BlockKind::Html(text) => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(html.len(), 1);
        assert!(html[0].contains("<script>alert(1)</script>"), "{html:?}");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_sanitise_raw_html_when_the_page_is_a_file() {
        let path = scratch_file("file-mode", "<script>alert(1)</script>\n\nAfter\n");
        let mut page = DocPage::open_async(
            &path,
            &Settings::default(),
            Scheme::Dark,
            fonts(),
            Mode::File,
            None,
        )
        .unwrap();
        tick_until_loaded(&mut page);
        let shown = format!("{:?}", page.doc().blocks);
        assert!(!shown.contains("alert(1)"), "{shown}");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_reparse_in_the_new_mode_when_the_mode_changes() {
        let page = page("<div>raw</div>\n\ntext\n").with_mode(Mode::Agent);
        assert_eq!(page.mode(), Mode::Agent);
        assert_eq!(page.parse_count(), 2);
        assert!(matches!(
            &page.doc().blocks[0].kind,
            limpid_core::doc::BlockKind::Html(text) if text.contains("<div>raw</div>")
        ));
        let unchanged = page.with_mode(Mode::Agent);
        assert_eq!(unchanged.parse_count(), 2, "the same mode costs nothing");
    }

    fn handoff_at(path: &Path, source: Option<&Path>) -> Handoff {
        Handoff {
            path: path.to_path_buf(),
            theme: Scheme::Dark,
            source: source.map(Path::to_path_buf),
            source_hash: None,
            source_backed: true,
            args: Vec::new(),
            cwd: None,
        }
    }

    #[test]
    fn should_choose_agent_mode_only_for_a_sidecar_markdown_beside_its_meta_file() {
        let path = scratch_file("mode-for", "x\n");
        let directory = path.parent().unwrap().to_path_buf();
        std::fs::write(directory.join("other.md"), "x").unwrap();
        std::fs::write(
            directory.join("mode-for.meta.json"),
            r#"{"agent":"claude"}"#,
        )
        .unwrap();
        assert_eq!(mode_for(&handoff_at(&path, None)), Mode::Agent);
        assert_eq!(
            mode_for(&handoff_at(&path, Some(&path))),
            Mode::File,
            "a file with a source of its own is the user's"
        );
        assert_eq!(
            mode_for(&handoff_at(&directory.join("other.md"), None)),
            Mode::File,
            "a stdin page has no meta file"
        );
        assert_eq!(
            mode_for(&handoff_at(&directory.join("missing.md"), None)),
            Mode::File
        );
        assert_eq!(
            mode_for(&handoff_at(&directory.join("mode-for.meta.json"), None)),
            Mode::File,
            "only Markdown pages are agent pages"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn should_keep_the_old_document_until_the_new_text_is_parsed_when_reloading_from_bytes() {
        let path = scratch_file("keeps-old", "old text\n");
        let mut page = DocPage::open_async_with(
            &path,
            &Settings::default(),
            Scheme::Dark,
            fonts(),
            slow_loader(Mode::File, Duration::from_millis(150)),
        )
        .unwrap();
        tick_until_loaded(&mut page);
        page.reload_from_bytes(b"new text\n");
        assert!(page.parsing());
        assert!(
            page.doc().source.contains("old"),
            "still showing the old text"
        );
        tick_until_loaded(&mut page);
        assert!(page.doc().source.contains("new"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    fn open_the_recent_overlay(page: &mut DocPage) {
        press(page, ":");
        type_line(page, "recent");
        press(page, "enter");
    }

    fn take_open(page: &mut DocPage) -> Option<Handoff> {
        page.take_requests()
            .into_iter()
            .find_map(|request| match request {
                WindowRequest::Open(handoff) => Some(handoff),
                _ => None,
            })
    }

    #[test]
    fn should_draw_the_picker_over_the_document_when_recent_is_run() {
        let mut page = page("# Hello\n\nsome body text\n");
        let before = paint(&mut page, 600, 400, 1.0);
        open_the_recent_overlay(&mut page);
        assert!(page.overlay.is_open());
        let after = paint(&mut page, 600, 400, 1.0);
        assert_ne!(before, after, "the panel is painted over the document");
        assert!(page.take_requests().is_empty());
    }

    #[test]
    fn should_ask_the_window_for_the_chosen_page_when_the_overlay_picks_a_file() {
        let chosen = scratch_file("pick-here", "# Picked\n");
        let mut page = page("# Hello\n");
        open_the_recent_overlay(&mut page);
        page.overlay.finish_with(Picked::Path(chosen.clone()));
        assert!(page.poll_overlay());
        assert!(!page.overlay.is_open());
        let handoff = take_open(&mut page).expect("a page to show");
        assert_eq!(
            handoff.path,
            limpid_platform::files::canonical(&chosen).unwrap()
        );
        assert_eq!(handoff.source.as_deref(), Some(handoff.path.as_path()));
        assert!(handoff.source_backed);
        assert!(page.take_requests().is_empty(), "asked for only once");
        std::fs::remove_dir_all(chosen.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_keep_the_document_when_the_overlay_is_dismissed() {
        let mut page = page("# Hello\n");
        open_the_recent_overlay(&mut page);
        page.overlay.finish_with(Picked::Dismissed);
        assert!(page.poll_overlay());
        assert!(!page.overlay.is_open());
        assert!(page.take_requests().is_empty());
    }

    #[test]
    fn should_report_the_error_and_stay_when_the_chosen_file_is_missing() {
        let mut page = page("# Hello\n");
        open_the_recent_overlay(&mut page);
        page.overlay
            .finish_with(Picked::Path(PathBuf::from("/no/such/page.md")));
        page.poll_overlay();
        assert!(page.take_requests().is_empty());
        assert!(
            page.take_message()
                .is_some_and(|message| message.contains("/no/such/page.md"))
        );
    }

    #[test]
    fn should_send_nothing_when_the_picker_chooses_another_page() {
        let current = scratch_file("leave-send", QUESTIONS_PAGE);
        let dir = current.parent().unwrap().to_path_buf();
        let delivered = dir.join("delivered.txt");
        let mut saved = limpid_core::replies::AgentReplies::default();
        saved.replies.insert("q1".into(), "Postgres".into());
        saved
            .save(&limpid_core::replies::sidecar_path(&current))
            .unwrap();
        let settings = Settings::parse(&stub_reply_settings(&format!(
            "append={}",
            delivered.display()
        )))
        .unwrap();
        let next = scratch_file("leave-next", "# Next\n");
        let page =
            DocPage::open_async(&current, &settings, Scheme::Dark, fonts(), Mode::File, None)
                .unwrap();
        let feedback = Feedback::new(handoff_at(&current, None), page.title(), &settings);
        let mut page = page.with_feedback(feedback);
        tick_until_loaded(&mut page);
        open_the_recent_overlay(&mut page);
        page.overlay.finish_with(Picked::Path(next.clone()));
        page.poll_overlay();
        assert!(
            take_open(&mut page).is_some(),
            "the window is asked for the page"
        );
        assert!(
            !delivered.exists(),
            "leaving a page must not send its feedback"
        );
        assert!(!page.closing(), "the page stays open, hidden");
        // The feedback was there to send: closing the page sends it.
        let closed = page.feedback.as_ref().unwrap().borrow_mut().close();
        assert_eq!(closed, ActionResult::Pending(String::new()));
        let deadline = Instant::now() + Duration::from_secs(20);
        while page.feedback.as_ref().unwrap().borrow().push_in_flight() {
            assert!(Instant::now() < deadline, "the send never answered");
            std::thread::sleep(Duration::from_millis(5));
            page.feedback
                .as_ref()
                .unwrap()
                .borrow_mut()
                .tick(Instant::now());
        }
        assert!(page.feedback.as_ref().unwrap().borrow_mut().take_close());
        assert!(delivered.exists());
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(next.parent().unwrap()).unwrap();
    }

    use crate::goto_file::Found;

    struct CannedFinder(Found);

    impl TargetFinder for CannedFinder {
        fn find(&self, _: &Doc, _: std::ops::Range<usize>, _: Option<&Path>, _: Mode) -> Found {
            self.0.clone()
        }
    }

    #[derive(Clone, Default)]
    struct RecordingOpener(Rc<RefCell<Vec<Vec<String>>>>);

    impl Opener for RecordingOpener {
        fn open(&self, argv: &[String]) -> Result<(), String> {
            self.0.borrow_mut().push(argv.to_vec());
            Ok(())
        }
    }

    fn target(path: &str, label: &str, line: Option<u32>) -> Target {
        Target {
            path: path.into(),
            label: label.into(),
            line,
            col: None,
            mentions: vec![label.into()],
        }
    }

    fn goto_page(found: Found) -> (DocPage, RecordingOpener) {
        let mut page = chrome_page("see src/a.rs\n");
        paint(&mut page, 600, 300, 1.0);
        let opener = RecordingOpener::default();
        page.finder = Box::new(CannedFinder(found));
        page.opener = Box::new(opener.clone());
        (page, opener)
    }

    #[test]
    fn should_flash_e447_naming_the_mention_when_nothing_resolves() {
        let (mut page, _) = goto_page(Found {
            targets: vec![],
            first_mention: Some("src/gone.rs".into()),
        });
        type_line(&mut page, "gf");
        assert_eq!(
            page.take_message().as_deref(),
            Some("E447: Can't find file \"src/gone.rs\"")
        );
    }

    #[test]
    fn should_say_there_is_no_path_when_nothing_is_mentioned() {
        let (mut page, _) = goto_page(Found::default());
        type_line(&mut page, "gf");
        assert_eq!(
            page.take_message().as_deref(),
            Some("gf: no file path here")
        );
    }

    #[test]
    fn should_open_a_buffer_when_the_one_target_is_markdown() {
        let dir = std::env::temp_dir().join(format!("limpid-view-gf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("note.md");
        std::fs::write(&note, "# Note\n").unwrap();
        let (mut page, opener) = goto_page(Found {
            targets: vec![target(note.to_str().unwrap(), "note.md", None)],
            first_mention: Some("note.md".into()),
        });
        type_line(&mut page, "gf");
        let handoff = take_open(&mut page).expect("gf asks the window for the page");
        assert_eq!(
            handoff.path,
            limpid_platform::files::canonical(&note).unwrap()
        );
        assert!(opener.0.borrow().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_run_the_opener_with_the_expanded_argv_when_the_one_target_is_not_markdown() {
        let (mut page, opener) = goto_page(Found {
            targets: vec![target("/p q/a.rs", "a.rs", Some(9))],
            first_mention: Some("a.rs:9".into()),
        });
        page.settings.view.open_command = Some("ed +{line} {path}".into());
        type_line(&mut page, "gf");
        assert_eq!(*opener.0.borrow(), vec![vec!["ed", "+9", "/p q/a.rs"]]);
        assert_eq!(page.take_message().as_deref(), Some("Opened a.rs"));
        assert!(take_open(&mut page).is_none());
    }

    #[test]
    fn should_list_files_and_open_the_chosen_row_when_several_targets_resolve() {
        let (mut page, opener) = goto_page(Found {
            targets: vec![
                target("/x/a.rs", "a.rs", Some(3)),
                target("/x/b.rs", "b.rs", None),
            ],
            first_mention: Some("a.rs:3".into()),
        });
        type_line(&mut page, "gf");
        assert_eq!(page.overlay.list_kind(), Some(ListKind::Files));
        assert_eq!(page.goto_targets.len(), 2);
        assert!(
            opener.0.borrow().is_empty(),
            "nothing opens before a choice"
        );
        page.overlay.finish_with(Picked::Row(1));
        page.poll_overlay();
        let system_opener = limpid_platform::launch::opener(goto_file::current_os());
        assert_eq!(*opener.0.borrow(), vec![vec![system_opener, "/x/b.rs"]]);
        assert!(page.take_requests().is_empty(), "the window is not asked");
    }

    #[test]
    fn should_open_nothing_when_the_files_list_is_dismissed() {
        let (mut page, opener) = goto_page(Found {
            targets: vec![
                target("/x/a.rs", "a.rs", None),
                target("/x/b.rs", "b.rs", None),
            ],
            first_mention: None,
        });
        type_line(&mut page, "gf");
        page.overlay.finish_with(Picked::Dismissed);
        page.poll_overlay();
        assert!(opener.0.borrow().is_empty());
    }

    #[test]
    fn should_refuse_when_the_page_is_remote() {
        let (mut page, opener) = goto_page(Found {
            targets: vec![target("/x/a.rs", "a.rs", None)],
            first_mention: None,
        });
        page.remote_page = true;
        type_line(&mut page, "gf");
        assert_eq!(
            page.take_message().as_deref(),
            Some("gf: paths on a remote page are not on this machine")
        );
        assert!(opener.0.borrow().is_empty());
    }

    const QUESTIONS_PAGE: &str =
        "# Plan\n\n## Questions\n\n1. Which store?\n   - SQLite\n   - Postgres\n";

    #[test]
    fn should_pass_buffer_commands_up_to_the_window() {
        let mut page = page("# Hello\n");
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, ":");
        type_line(&mut page, "b 2");
        press(&mut page, "enter");
        assert_eq!(
            page.take_requests(),
            vec![WindowRequest::Command(BufferCommand::Go(
                crate::nav::command::BufferTarget::Number(2)
            ))]
        );
    }

    #[test]
    fn should_open_an_edit_path_relative_to_the_page_when_the_working_directory_lacks_it() {
        let current = scratch_file("edit-from", "# From\n");
        let sibling = current.with_file_name("sibling-only-here.md");
        std::fs::write(&sibling, "# Sibling\n").unwrap();
        let mut page =
            DocPage::open(&current, &Settings::default(), Scheme::Dark, fonts()).unwrap();
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, ":");
        type_line(&mut page, "e sibling-only-here.md");
        press(&mut page, "enter");
        let handoff = take_open(&mut page).expect(":e asks for the page");
        assert_eq!(
            handoff.path,
            limpid_platform::files::canonical(&sibling).unwrap()
        );
        std::fs::remove_dir_all(current.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_open_an_edit_path_relative_to_the_working_directory_the_window_set() {
        let current = scratch_file("edit-cwd-page", "# Page\n");
        let elsewhere = scratch_file("edit-cwd-target", "# Target\n");
        let dir = limpid_platform::files::canonical(elsewhere.parent().unwrap()).unwrap();
        let name = elsewhere.file_name().unwrap().to_str().unwrap().to_owned();
        let mut page =
            DocPage::open(&current, &Settings::default(), Scheme::Dark, fonts()).unwrap();
        page.set_working_dir(&dir);
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, ":");
        type_line(&mut page, &format!("e {name}"));
        press(&mut page, "enter");
        let handoff = take_open(&mut page).expect(":e asks for the page");
        assert_eq!(
            handoff.path,
            limpid_platform::files::canonical(&elsewhere).unwrap()
        );
        std::fs::remove_dir_all(current.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_pick_under_a_directory_when_edit_names_one() {
        let mut page = page("# Hello\n");
        let dir = limpid_platform::files::canonical(std::env::temp_dir()).unwrap();
        let inner = dir.join(format!("limpid-edit-dir-{}", std::process::id()));
        std::fs::create_dir_all(&inner).unwrap();
        page.set_working_dir(&inner);
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, ":");
        type_line(&mut page, "e ..");
        press(&mut page, "enter");
        assert_eq!(
            page.overlay.picker_root(),
            Some(dir.as_path()),
            "canonical, not `inner/..`"
        );
        assert!(take_open(&mut page).is_none(), "a directory is not a page");
        std::fs::remove_dir_all(inner).unwrap();
    }

    #[test]
    fn should_pick_under_the_working_directory_when_edit_names_a_dot() {
        let mut page = page("# Hello\n");
        let dir = limpid_platform::files::canonical(std::env::temp_dir()).unwrap();
        page.set_working_dir(&dir);
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, ":");
        type_line(&mut page, "e .");
        press(&mut page, "enter");
        assert_eq!(page.overlay.picker_root(), Some(dir.as_path()));
    }

    fn complete(page: &mut DocPage) -> String {
        press(page, "tab");
        let deadline = Instant::now() + Duration::from_secs(20);
        while page.nav.completion_period().is_some() {
            assert!(page.wants_ticks(), "the window must keep asking");
            assert!(page.tick_period() <= TICK_INTERVAL);
            assert!(Instant::now() < deadline, "the read did not end");
            page.tick();
            std::thread::yield_now();
        }
        page.nav.command_box().unwrap_or_default().to_owned()
    }

    #[test]
    fn should_open_the_path_that_tab_completed() {
        let current = scratch_file("complete-beside", "# From\n");
        let sibling = current.with_file_name("sibling by the page.md");
        std::fs::write(&sibling, "# Sibling\n").unwrap();
        let elsewhere = scratch_file("complete-cwd", "# Target\n");
        for remote in [false, true] {
            let mut page =
                DocPage::open(&current, &Settings::default(), Scheme::Dark, fonts()).unwrap();
            page.remote_page = remote;
            page.set_working_dir(elsewhere.parent().unwrap());
            paint(&mut page, 600, 400, 1.0);
            for (typed, completed, opened) in [
                ("e sib", "e sibling by the page.md", &sibling),
                ("e complete-c", "e complete-cwd.md", &elsewhere),
            ] {
                press(&mut page, ":");
                type_line(&mut page, typed);
                assert_eq!(complete(&mut page), completed);
                paint(&mut page, 600, 400, 1.0);
                press(&mut page, "enter");
                let handoff = take_open(&mut page).expect(":e asks for the page");
                assert_eq!(
                    handoff.path,
                    limpid_platform::files::canonical(opened).unwrap()
                );
            }
        }
        std::fs::remove_dir_all(current.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(elsewhere.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_accept_the_directory_tab_completed_when_a_slash_is_typed() {
        let current = scratch_file("complete-slash", "# From\n");
        let dir = current.parent().unwrap();
        std::fs::create_dir(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/inner.md"), "# Inner\n").unwrap();
        let mut page = page("# Hello\n");
        page.set_working_dir(dir);
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, ":");
        type_line(&mut page, "e do");
        assert_eq!(complete(&mut page), "e docs/");
        type_line(&mut page, "/");
        assert_eq!(page.nav.command_box(), Some("e docs/"));
        assert_eq!(complete(&mut page), "e docs/inner.md");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_paint_the_candidates_above_the_command_line() {
        let mut page = page("# Hello\n");
        page.chrome = true;
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, ":");
        let bare = paint(&mut page, 600, 400, 1.0);
        press(&mut page, "tab");
        press(&mut page, "ctrl+u");
        assert_eq!(paint(&mut page, 600, 400, 1.0), bare, "an edit hides it");
        press(&mut page, "tab");
        let raised = Theme::dark().raised.to_pixel();
        let count = |pixels: &[u32]| pixels.iter().filter(|pixel| **pixel == raised).count();
        assert!(count(&paint(&mut page, 600, 400, 1.0)) > count(&bare) + 1000);
    }

    #[test]
    fn should_complete_overlay_paths_from_the_page_not_from_where_the_picker_searches() {
        let current = scratch_file("complete-overlay", "# Page\n");
        let dir = current.parent().unwrap().to_path_buf();
        let mut page =
            DocPage::open(&current, &Settings::default(), Scheme::Dark, fonts()).unwrap();
        page.set_working_dir(Path::new("/"));
        page.start_picker_in(PickScope::All, dir.clone());
        assert_eq!(page.overlay.picker_root(), Some(dir.as_path()));
        let base = page.overlay.picker().unwrap().path_base().clone();
        assert_eq!(base.cwd, Path::new("/"));
        assert_eq!(base.beside.as_deref(), page.path.as_deref());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_pass_cd_up_to_the_window_unresolved() {
        let mut page = page("# Hello\n");
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, ":");
        type_line(&mut page, "cd plans");
        press(&mut page, "enter");
        assert_eq!(
            page.take_requests(),
            vec![WindowRequest::Command(BufferCommand::Cd(Some(
                "plans".into()
            )))],
            "the window resolves it against its own directory"
        );
    }

    #[test]
    fn should_search_the_working_directory_when_open_is_run() {
        let mut page = page("# Hello\n");
        let dir = limpid_platform::files::canonical(std::env::temp_dir()).unwrap();
        page.set_working_dir(&dir);
        paint(&mut page, 600, 400, 1.0);
        press(&mut page, ":");
        type_line(&mut page, "open");
        press(&mut page, "enter");
        assert_eq!(page.overlay.picker_root(), Some(dir.as_path()));
    }

    #[test]
    fn should_show_a_list_overlay_and_report_the_chosen_row() {
        let mut page = page("# Hello\n");
        page.show_list(
            ListKind::Buffers,
            FixedList {
                heading: "Buffers".into(),
                rows: vec![picker::ListRow {
                    label: "1 %  Hello".into(),
                    detail: None,
                }],
                selected: 0,
                noun: "buffer".into(),
            },
        );
        assert_eq!(page.overlay.list_kind(), Some(ListKind::Buffers));
        page.overlay.finish_with(Picked::Row(0));
        page.poll_overlay();
        assert_eq!(
            page.take_requests(),
            vec![WindowRequest::Chose(ListKind::Buffers, 0)]
        );
    }

    #[test]
    fn should_report_a_jump_and_return_to_it_after_the_next_paint() {
        let source: String = (0..60).map(|n| format!("paragraph {n}\n\n")).collect();
        let mut page = chrome_page(&source);
        paint(&mut page, 600, 300, 1.0);
        press(&mut page, "shift+g");
        paint(&mut page, 600, 300, 1.0);
        let jumps = page.take_jumps();
        assert_eq!(jumps.len(), 1);
        assert_eq!(jumps[0].block, 0);
        assert!(page.scroll() > 0.0);
        page.restore(jumps[0]);
        assert_eq!(page.position(), Some(jumps[0]), "pending until painted");
        paint(&mut page, 600, 300, 1.0);
        assert_eq!(page.scroll(), 0.0);
        assert_eq!(focused(&page), "paragraph 0");
        assert!(page.take_jumps().is_empty(), "a restore is not a jump");
    }

    #[test]
    fn should_carry_no_stale_message_when_a_page_without_feedback_closes() {
        let mut page = chrome_page("text\n");
        paint(&mut page, 500, 300, 1.0);
        page.flash("Pattern not found: x");
        page.close_requested();
        assert_eq!(
            page.take_message().as_deref(),
            Some("this page cannot close itself"),
            "only what closing said"
        );
        let mut closable = chrome_page("text\n").with_closer(Box::new(Closed(Rc::default(), true)));
        paint(&mut closable, 500, 300, 1.0);
        closable.flash("Pattern not found: x");
        closable.close_requested();
        assert_eq!(closable.take_message(), None);
    }

    #[test]
    fn should_count_an_unsaved_reply_as_modified() {
        let mut page = page("# Hello\n");
        assert!(
            !page.modified(),
            "a page without feedback is never modified"
        );
        page.flash("hi");
        assert_eq!(page.take_message().as_deref(), Some("hi"));
        assert_eq!(page.take_message(), None);
    }

    // Sideways scroll survives rebuilding the layout.

    fn code_of(width: usize) -> String {
        format!("```\n{}\n```\n", "w".repeat(width))
    }

    /// The sideways offsets of every scrolling block laid out, in order.
    fn offsets(page: &DocPage) -> Vec<f32> {
        fn collect(block: &crate::layout::LaidBlock, out: &mut Vec<f32>) {
            for child in block.children() {
                collect(child, out);
            }
            if let Some(at) = block.scroll_x() {
                out.push(at);
            }
        }
        let mut out = Vec::new();
        for block in &page.layout().unwrap().blocks {
            collect(block, &mut out);
        }
        out
    }

    /// Scroll the `n`th scrolling block (in order) sideways to `at`.
    fn scroll_nth(page: &mut DocPage, n: usize, at: f32) {
        fn visit(block: &mut crate::layout::LaidBlock, n: &mut usize, at: f32) -> bool {
            let count = block.children().len();
            for index in 0..count {
                let child = match &mut block.content {
                    crate::layout::Content::Children(children)
                    | crate::layout::Content::Item { children, .. }
                    | crate::layout::Content::Quote { children, .. } => &mut children[index],
                    _ => unreachable!(),
                };
                if visit(child, n, at) {
                    return true;
                }
            }
            if block.scroll_x().is_none() {
                return false;
            }
            if *n == 0 {
                block.set_scroll_x(at);
                return true;
            }
            *n -= 1;
            false
        }
        let mut n = n;
        for block in &mut page.layout.as_mut().unwrap().blocks {
            if visit(block, &mut n, at) {
                return;
            }
        }
        panic!("no scrolling block {n}");
    }

    fn assert_offsets(page: &DocPage, want: &[f32]) {
        let got = offsets(page);
        assert_eq!(got.len(), want.len(), "{got:?} vs {want:?}");
        for (got, want) in got.iter().zip(want) {
            assert!((got - want).abs() < 0.5, "{got:?} vs {want:?}");
        }
    }

    #[test]
    fn should_keep_the_offset_when_a_comment_box_opens_on_a_scrolled_code_block() {
        let path = scratch_file("side-comment", &format!("intro\n\n{}", code_of(400)));
        let page = DocPage::open(&path, &Settings::default(), Scheme::Dark, fonts()).unwrap();
        let feedback = Feedback::new(handoff_at(&path, None), page.title(), &Settings::default());
        let mut page = page.with_feedback(feedback).with_chrome(true);
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "j");
        scroll_nth(&mut page, 0, 120.0);
        press(&mut page, "c");
        page.tick();
        paint(&mut page, 800, 600, 1.0);
        assert!(
            page.feedback().unwrap().open_box().is_some(),
            "the box opened"
        );
        assert_offsets(&page, &[120.0]);
        press(&mut page, "escape");
        page.tick();
        paint(&mut page, 800, 600, 1.0);
        assert_offsets(&page, &[120.0]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn should_keep_the_cursor_on_nested_code_when_text_is_inserted_above_on_reload() {
        let source = "- one\n- two\n\n  ```\n  code\n  ```\n- three\n";
        let mut page = page(source);
        paint(&mut page, 800, 600, 1.0);
        press(&mut page, "j");
        press(&mut page, "j");
        assert_eq!(focused(&page), "```\n  code\n  ```");
        page.replace_source(&format!("new first\n\n{source}"));
        paint(&mut page, 800, 600, 1.0);
        assert_eq!(focused(&page), "```\n  code\n  ```");
    }

    #[test]
    fn should_keep_the_offset_when_text_is_inserted_above_on_reload() {
        let mut page = chrome_page(&format!("intro\n\n{}", code_of(400)));
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 120.0);
        page.replace_source(&format!("new first\n\nintro\n\n{}", code_of(400)));
        paint(&mut page, 800, 600, 1.0);
        assert_offsets(&page, &[120.0]);
    }

    #[test]
    fn should_keep_each_offset_when_two_code_blocks_are_identical() {
        let two = format!("{}\n{}", code_of(400), code_of(400));
        let mut page = chrome_page(&two);
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 50.0);
        scroll_nth(&mut page, 1, 200.0);
        page.replace_source(&format!("above\n\n{two}"));
        paint(&mut page, 800, 600, 1.0);
        assert_offsets(&page, &[50.0, 200.0]);
    }

    #[test]
    fn should_not_move_either_identical_block_when_their_count_changes() {
        let two = format!("{}\n{}", code_of(400), code_of(400));
        let mut page = chrome_page(&two);
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 50.0);
        page.replace_source(&format!("{}\n{two}", code_of(400)));
        paint(&mut page, 800, 600, 1.0);
        assert_offsets(&page, &[0.0, 0.0, 0.0]);
    }

    #[test]
    fn should_start_at_zero_when_the_scrolled_block_changed_on_reload() {
        let mut page = chrome_page(&format!("{}\n{}", code_of(400), code_of(450)));
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 80.0);
        scroll_nth(&mut page, 1, 90.0);
        page.replace_source(&format!("{}\n{}", code_of(420), code_of(450)));
        paint(&mut page, 800, 600, 1.0);
        assert_offsets(&page, &[0.0, 90.0]);
    }

    #[test]
    fn should_keep_the_offset_of_a_code_block_nested_in_a_list_and_a_quote() {
        let source = format!(
            "- item\n\n  ```\n  {}\n  ```\n\n> quoted\n>\n> ```\n> {}\n> ```\n",
            "w".repeat(400),
            "v".repeat(400)
        );
        let mut page = chrome_page(&source);
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 70.0);
        scroll_nth(&mut page, 1, 130.0);
        page.replace_source(&format!("first\n\n{source}"));
        paint(&mut page, 800, 600, 1.0);
        assert_offsets(&page, &[70.0, 130.0]);
    }

    #[test]
    fn should_keep_the_offset_of_a_wide_table() {
        let table = format!("| a | b |\n|---|---|\n| {} | x |\n", "w".repeat(400));
        let mut page = chrome_page(&table);
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 60.0);
        page.replace_source(&format!("above\n\n{table}"));
        paint(&mut page, 800, 600, 1.0);
        assert_offsets(&page, &[60.0]);
    }

    #[test]
    fn should_keep_the_same_text_at_the_left_edge_when_zoom_changes() {
        let mut page = chrome_page(&code_of(400));
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 100.0);
        press(&mut page, "+");
        paint(&mut page, 800, 600, 1.0);
        let zoom = page.zoom;
        assert!(zoom > 1.0);
        assert_offsets(&page, &[100.0 * zoom]);
    }

    #[test]
    fn should_keep_the_same_text_at_the_left_edge_when_the_display_scale_changes() {
        let mut page = chrome_page(&code_of(400));
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 100.0);
        paint(&mut page, 1600, 1200, 2.0);
        assert_offsets(&page, &[200.0]);
    }

    #[test]
    fn should_clamp_the_offset_when_the_window_grows_and_less_is_hidden() {
        let mut page = chrome_page(&code_of(100));
        paint(&mut page, 500, 600, 1.0);
        scroll_nth(&mut page, 0, 1e7);
        let narrow_max = page.layout().unwrap().blocks[0].max_scroll_x();
        paint(&mut page, 900, 600, 1.0);
        let block = &page.layout().unwrap().blocks[0];
        assert!(block.max_scroll_x() < narrow_max);
        assert_offsets(&page, &[block.max_scroll_x()]);
    }

    #[test]
    fn should_restore_the_offset_when_the_window_narrows_again_after_the_block_fit() {
        let mut page = chrome_page(&code_of(60));
        paint(&mut page, 500, 600, 1.0);
        scroll_nth(&mut page, 0, 40.0);
        paint(&mut page, 1800, 600, 1.0);
        assert!(
            offsets(&page).is_empty(),
            "the block fits and does not scroll"
        );
        paint(&mut page, 500, 600, 1.0);
        assert_offsets(&page, &[40.0]);
    }

    #[test]
    fn should_keep_the_offset_of_a_block_not_laid_out_yet_through_repeated_rebuilds() {
        let source = format!("{}{}", numbered(300), code_of(400));
        let mut page = chrome_page(&source);
        paint(&mut page, 800, 600, 1.0);
        page.scroll_to(1e9);
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 90.0);
        page.scroll_to(0.0);
        let edited = format!("new first\n\n{source}");
        page.replace_source(&edited);
        paint(&mut page, 800, 600, 1.0);
        assert!(page.laid_out_blocks() < 300, "the block is not laid out");
        // Rebuilt again before it was ever laid out.
        page.replace_source(&format!("another\n\n{edited}"));
        paint(&mut page, 800, 600, 1.0);
        assert!(page.laid_out_blocks() < 300, "still not laid out");
        page.scroll_to(1e9);
        paint(&mut page, 800, 600, 1.0);
        assert_offsets(&page, &[90.0]);
    }

    #[test]
    fn should_keep_the_offset_when_the_document_is_replaced_twice_before_painting() {
        let mut page = chrome_page(&format!("x\n\n{}", code_of(400)));
        paint(&mut page, 800, 600, 1.0);
        scroll_nth(&mut page, 0, 75.0);
        page.replace_source(&format!("y\n\nx\n\n{}", code_of(400)));
        page.replace_source(&format!("z\n\ny\n\nx\n\n{}", code_of(400)));
        paint(&mut page, 800, 600, 1.0);
        assert_offsets(&page, &[75.0]);
    }

    #[test]
    fn should_store_nothing_when_no_block_is_scrolled_sideways() {
        let mut page = chrome_page(&format!("x\n\n{}", code_of(400)));
        paint(&mut page, 800, 600, 1.0);
        assert!(page.layout.as_mut().unwrap().side_scrolls().is_empty());
        scroll_nth(&mut page, 0, 75.0);
        assert_eq!(page.layout.as_mut().unwrap().side_scrolls().len(), 1);
        scroll_nth(&mut page, 0, 0.0);
        assert!(page.layout.as_mut().unwrap().side_scrolls().is_empty());
        page.replace_source("nothing wide\n");
        paint(&mut page, 800, 600, 1.0);
        assert!(page.layout.as_mut().unwrap().side_scrolls().is_empty());
        assert!(page.kept_scrolls.is_empty());
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;
    use crate::nav::status::Place;

    fn page(source: &str) -> DocPage {
        DocPage::from_source(
            source,
            "t".into(),
            &Settings::default(),
            Scheme::Dark,
            Rc::new(RefCell::new(Fonts::new())),
        )
        .with_chrome(true)
    }

    fn paint(page: &mut DocPage, width: u32, height: u32, scale: f32) {
        let mut pixels = vec![0; (width * height) as usize];
        page.paint(&mut Canvas::new(&mut pixels, width, height), scale);
    }

    /// Blocks of very different height per byte of source.
    fn uneven(count: usize) -> String {
        let mut text = String::new();
        for n in 0..count {
            text += &format!("## Part {n}\n\n");
            text += &"word ".repeat(1 + (n * 37) % 90);
            text += "\n\n";
            if n % 4 == 0 {
                text += "```rust\n";
                text += &"let x = 1;\n".repeat(1 + n % 15);
                text += "```\n\n";
            }
            if n % 5 == 0 {
                text += "- one\n- two\n- three\n\n";
            }
        }
        text
    }

    /// Scroll down in steps, painting each, and give `(scroll, shown, end
    /// in view)` for every frame.
    fn sweep(
        page: &mut DocPage,
        (width, height, scale): (u32, u32, f32),
        step: f32,
    ) -> Vec<(f32, Option<Place>, bool)> {
        let mut frames = Vec::new();
        let mut at = 0.0;
        loop {
            page.scroll_to(at);
            paint(page, width, height, scale);
            let layout = page.layout.as_ref().unwrap();
            let in_view = layout.is_complete()
                && page.scroll + page.viewport_height >= layout.covered() - 0.5;
            frames.push((page.scroll, page.progress.shown(), in_view));
            let limit = layout.max_scroll().unwrap_or(f32::MAX);
            if page.scroll >= limit - 0.5 || frames.len() > 20_000 {
                return frames;
            }
            at += step;
        }
    }

    const WINDOWS: [(u32, u32, f32); 5] = [
        (500, 300, 1.0),
        (800, 600, 2.0),
        (300, 120, 1.5),
        (120, 60, 1.0),
        (60, 40, 2.0),
    ];

    /// Windows small enough to sweep through a page in a few frames.
    const SWEPT: [(u32, u32, f32); 3] = [(500, 300, 1.0), (800, 600, 2.0), (300, 120, 1.5)];

    #[test]
    fn should_show_top_when_the_page_is_at_the_top() {
        for window in WINDOWS {
            let mut page = page(&uneven(40));
            paint(&mut page, window.0, window.1, window.2);
            assert_eq!(page.progress.shown(), Some(Place::Top), "{window:?}");
        }
    }

    #[test]
    fn should_show_all_when_the_whole_page_fits_the_window() {
        let mut page = page("# Title\n\nshort text\n");
        paint(&mut page, 800, 600, 1.0);
        assert_eq!(page.progress.shown(), Some(Place::All));
    }

    #[test]
    fn should_show_1_and_99_percent_when_a_pixel_short_of_the_edges() {
        for window in [(500, 300, 1.0), (800, 600, 2.0)] {
            let mut page = page(&"paragraph\n\n".repeat(120));
            paint(&mut page, window.0, window.1, window.2);
            page.scroll_to(1.0);
            paint(&mut page, window.0, window.1, window.2);
            assert_eq!(page.progress.shown(), Some(Place::Percent(1)), "{window:?}");
            let (doc, fonts) = (&page.doc, page.fonts.clone());
            let layout = page.layout.as_mut().unwrap();
            layout.ensure_to(f32::MAX, doc, &mut fonts.borrow_mut());
            let end = layout.covered() - page.viewport_height;
            page.scroll_to(end - 1.0);
            paint(&mut page, window.0, window.1, window.2);
            assert_eq!(
                page.progress.shown(),
                Some(Place::Percent(99)),
                "{window:?}"
            );
            page.scroll_to(end);
            paint(&mut page, window.0, window.1, window.2);
            assert_eq!(page.progress.shown(), Some(Place::Bottom), "{window:?}");
        }
    }

    #[test]
    fn should_show_nothing_when_the_page_is_empty() {
        let mut page = page("");
        paint(&mut page, 800, 600, 1.0);
        assert_eq!(page.progress.shown(), None);
    }

    #[test]
    fn should_show_bottom_exactly_when_the_end_is_in_the_window() {
        for window in SWEPT {
            for source in [uneven(25), "x\n\n".repeat(80)] {
                let mut page = page(&source);
                let frames = sweep(&mut page, window, 37.0);
                for (scroll, shown, in_view) in &frames {
                    let shown = shown.expect("a figure while reading");
                    assert_eq!(
                        shown == Place::Bottom,
                        *in_view,
                        "{window:?} at {scroll}: {shown:?}"
                    );
                    assert_eq!(
                        shown == Place::Top,
                        *scroll <= 0.0,
                        "{window:?} at {scroll}: {shown:?}"
                    );
                    if let Place::Percent(percent) = shown {
                        assert!((1..=99).contains(&percent), "{window:?}: {percent}");
                    }
                }
                assert_eq!(frames.last().unwrap().1, Some(Place::Bottom));
            }
        }
    }

    #[test]
    fn should_never_run_backwards_when_scrolling_down_and_never_forwards_when_up() {
        for window in SWEPT {
            let mut page = page(&uneven(14));
            let frames = sweep(&mut page, window, 53.0);
            let figures: Vec<u8> = frames
                .iter()
                .filter_map(|frame| frame.1)
                .map(Place::rank)
                .collect();
            assert!(
                figures.windows(2).all(|pair| pair[0] <= pair[1]),
                "{window:?}: {figures:?}"
            );
            let mut back = Vec::new();
            let mut at = page.scroll;
            while at > 0.0 {
                at = (at - 53.0).max(0.0);
                page.scroll_to(at);
                paint(&mut page, window.0, window.1, window.2);
                back.push(page.progress.shown().unwrap().rank());
            }
            assert!(
                back.windows(2).all(|pair| pair[0] >= pair[1]),
                "{window:?}: {back:?}"
            );
            assert_eq!(back.last(), Some(&0));
        }
    }

    #[test]
    fn should_not_lay_the_whole_page_out_when_showing_the_figure() {
        let mut page = page(&"paragraph\n\n".repeat(4_000));
        paint(&mut page, 500, 300, 1.0);
        let layout = page.layout.as_ref().unwrap();
        assert!(!layout.is_complete(), "the layout stays lazy");
        assert!(layout.blocks.len() < 1_000, "{}", layout.blocks.len());
        assert_eq!(page.progress.shown(), Some(Place::Top));
        page.scroll_to(layout.covered() / 2.0);
        paint(&mut page, 500, 300, 1.0);
        let shown = page.progress.shown().unwrap();
        assert!(matches!(shown, Place::Percent(_)), "{shown:?}");
        assert!(!page.layout.as_ref().unwrap().is_complete());
    }

    #[test]
    fn should_track_the_scroll_roughly_when_blocks_are_alike() {
        let mut page = page(&"paragraph\n\n".repeat(300));
        paint(&mut page, 500, 300, 1.0);
        page.layout.as_mut().unwrap();
        let (doc, fonts) = (&page.doc, page.fonts.clone());
        let layout = page.layout.as_mut().unwrap();
        layout.ensure_to(f32::MAX, doc, &mut fonts.borrow_mut());
        let end = layout.covered() - page.viewport_height;
        for share in [0.25, 0.5, 0.75] {
            page.scroll_to(end * share);
            paint(&mut page, 500, 300, 1.0);
            let shown = f32::from(page.progress.shown().unwrap().rank());
            assert!((shown - share * 100.0).abs() <= 2.0, "{share}: {shown}");
        }
    }

    #[test]
    fn should_stay_in_range_when_zoomed_to_the_maximum() {
        let mut page = page(&uneven(5));
        for _ in 0..30 {
            page.zoom_by(ZoomStep::In);
        }
        for window in [(500, 300, 2.0)] {
            let frames = sweep(&mut page, window, 211.0);
            for (scroll, shown, in_view) in frames {
                let shown = shown.unwrap();
                assert!((shown == Place::Bottom) == in_view, "{scroll}: {shown:?}");
            }
        }
    }

    #[test]
    fn should_hide_the_figure_when_the_key_reference_is_open() {
        let mut page = page(&uneven(100));
        paint(&mut page, 500, 300, 1.0);
        assert!(page.progress.shown().is_some());
        press_help(&mut page);
        paint(&mut page, 500, 300, 1.0);
        assert_eq!(page.progress.shown(), None);
    }

    fn press_help(page: &mut DocPage) {
        for key in [":", "h", "enter"] {
            page.handle_input(&KeyInput::named(key));
        }
    }
}
