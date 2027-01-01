//! Keyboard navigation for the document page: the block cursor, search, yank,
//! visual mode and the `:` command line.
//!
//! [`Nav`] is the state machine for the Page, Search and Command states of the
//! key routing table. It reads and moves the view through [`Env`], so it runs
//! without a display. Everything that belongs to the feedback editor (replies,
//! comments, saving) is behind [`PageActions`], which the feedback layer
//! implements.

pub mod command;
pub mod complete;
pub mod cursor;
pub mod help;
pub mod history;
pub mod keymap;
pub mod path_bar;
pub mod progress;
mod prompt;
pub mod search;
pub mod special_yank;
pub mod status;
pub mod yank;

use crate::{
    layout::Layout,
    paint::Rect,
    theme::{Color, Theme},
};
use command::{BufferCommand, Command, LineEditor, PickScope};
use complete::{Completer, PathBase, Popup};
use cursor::{Align, Cursor, Env, StopKind, collect_stops};
use history::{CommandHistory, History, NoHistory};
use keymap::{Action, KeyInput, Keymap, Resolved};
use limpid_core::doc::Doc;
use search::{Hit, Query, Search};
use status::{DEFAULT_FLASH_MS, StateName, Status, StatusView};
use std::{collections::BTreeMap, ops::Range, time::Duration};
use yank::{Clipboard, NoClipboard, Operator, Paste, Step, Target};

/// Settings of the navigation layer that are not part of the theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NavOptions {
    /// How long a status flash stays, in milliseconds.
    pub flash_ms: u64,
    /// Each zoom step adds this to the zoom factor.
    pub zoom_step: f32,
    /// Smallest and largest zoom factor.
    pub zoom_range: (f32, f32),
}

impl Default for NavOptions {
    fn default() -> Self {
        Self {
            flash_ms: DEFAULT_FLASH_MS,
            zoom_step: 0.1,
            zoom_range: (0.5, 3.0),
        }
    }
}

/// A place in a page for the jumplist: the cursor's top-level block, which
/// survives a relayout, and the scroll offset in device pixels.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Position {
    pub block: usize,
    pub scroll: f32,
}

/// What `:q` says while the page has unsaved changes (vim's E37).
pub const UNSAVED_REFUSAL: &str = "E37: No write since last change (add ! to override)";

/// Which window a close request is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseKind {
    /// This window.
    Window,
    /// Every window of the viewer.
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomStep {
    In,
    Out,
    Reset,
}

/// Something only the page can do; [`Nav`] asks for it in its [`Outcome`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Close(CloseKind),
    Reload,
    Zoom(ZoomStep),
    ToggleRail,
    TogglePathBar,
    /// `gf`: open the files named in this source range.
    GotoFile(Range<usize>),
    /// `ctrl+y`: list what can be yanked from the blocks at these source ranges.
    SpecialYank(Vec<Range<usize>>),
    /// `:!cmd`: run `cmd` in the user's shell.
    Shell(String),
    Pick(PickScope),
    /// `?`: list the other responses in the page's session.
    Responses,
    /// A buffer command, for the window to carry out.
    Buffer(BufferCommand),
}

/// What a key press did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The picture changed and needs a repaint.
    pub redraw: bool,
    pub requests: Vec<Request>,
}

/// Where the cursor starts in a box opened by `i`, `I` or `A`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditAt {
    Keep,
    Start,
    End,
}

/// Feedback actions that belong to the editor layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackAction {
    PickOption(u8),
    OpenReply,
    OpenComment,
    OpenCommentAbove,
    EditBlock,
    Edit(EditAt),
    DeleteComment,
    DeleteLine,
    PasteBelow,
    PasteAbove,
    Undo,
    Redo,
    Review,
    FirstUnanswered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionResult {
    /// It worked; the message is flashed.
    Done(String),
    /// There was nothing to do; the message says why.
    Nothing(String),
    Failed(String),
    /// The work continues in the background; the message is flashed and the
    /// page stays open until the page closes itself.
    Pending(String),
    /// This page has no such feature.
    Unsupported,
}

/// What the page can do about feedback. The defaults are those of a page with
/// no editor.
pub trait PageActions {
    fn yank_document(&self, doc: &Doc) -> yank::Document {
        yank::Document::new(doc, &[])
    }

    fn export(&mut self) -> ActionResult {
        ActionResult::Nothing("no feedback to export".into())
    }

    /// `:feedback` and `F`
    fn copy_feedback(&mut self) -> ActionResult {
        ActionResult::Nothing("no feedback to copy".into())
    }

    /// The file the page shows, linked at the head of a copied page.
    fn origin(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// `:w`
    fn write(&mut self) -> ActionResult {
        ActionResult::Nothing("nothing to save".into())
    }

    /// `:wq`. On [`ActionResult::Done`] the window closes.
    fn write_and_send(&mut self) -> ActionResult {
        ActionResult::Nothing("nothing to save".into())
    }

    // Closing: save and send what is left. `Done` and `Nothing` close now.
    fn close(&mut self) -> ActionResult {
        ActionResult::Nothing(String::new())
    }

    /// Whether `:q` must refuse.
    fn has_unsaved(&self) -> bool {
        false
    }

    /// Whether `1`-`9` pick an option (rather than start a count) on the stop
    /// at `stop`.
    fn digit_selects_option(&self, _stop: &Range<usize>) -> bool {
        false
    }

    fn feedback(&mut self, _action: FeedbackAction, _stop: Option<&Range<usize>>) -> ActionResult {
        ActionResult::Unsupported
    }
}

/// A page with no editor.
pub struct NoActions;

impl PageActions for NoActions {}

/// The collaborators a key press may need.
pub struct Io<'a> {
    pub actions: &'a mut dyn PageActions,
    pub clipboard: &'a mut dyn Clipboard,
    /// Where Ctrl-v on a prompt reads from.
    pub paste: &'a mut dyn Paste,
    /// Where the `:` line's earlier lines are kept.
    pub history: &'a mut dyn CommandHistory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Page,
    Search,
    Command,
    Help,
}

/// Rectangles to paint behind the text, in document coordinates.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Bands {
    pub focus: Option<Rect>,
    pub focus_kind: StopKind,
    /// The one rectangle behind a visual selection. Empty for a lone
    /// heading, which shows only as text colour.
    pub selection: Option<Rect>,
    /// Code, diagrams and tables inside the selection, which are outlined
    /// above it.
    pub outlined: Vec<(StopKind, Rect)>,
    /// The focused heading, whose text turns teal.
    pub heading: Option<Range<usize>>,
}

pub struct Nav {
    pub options: NavOptions,
    keymap: Keymap,
    cursor: Cursor,
    search: Search,
    /// Whether the committed search is drawn (Esc hides it, `n` shows it).
    show_search: bool,
    status: Status,
    mode: Mode,
    line: LineEditor,
    /// A page to read and be rid of: `q` and Esc close its buffer only.
    fleeting: bool,
    /// Tab on the `:` line.
    completer: Completer,
    /// Up and Down on the `:` line.
    history: History,
    visual_anchor: Option<Range<usize>>,
    /// Where the cursor was before each jump since the page last asked;
    /// taken with [`Nav::take_jumps`] for the window's jumplist.
    jumps: Vec<Position>,
    /// The window's argument list entry and length, shown as `[2/5]`.
    arg_position: Option<(usize, usize)>,
    operator: Option<Operator>,
    /// The line at the top of the key list.
    help_scroll: usize,
}

impl Nav {
    pub fn new(
        key_overrides: &BTreeMap<String, String>,
        options: NavOptions,
    ) -> Result<Self, String> {
        Ok(Self::with_keymap(Keymap::new(key_overrides)?, options))
    }

    pub fn with_keymap(keymap: Keymap, options: NavOptions) -> Self {
        Self {
            options,
            keymap,
            cursor: Cursor::default(),
            search: Search::default(),
            show_search: false,
            status: Status::default(),
            mode: Mode::Page,
            line: LineEditor::default(),
            fleeting: false,
            completer: Completer::default(),
            history: History::default(),
            visual_anchor: None,
            jumps: Vec::new(),
            arg_position: None,
            operator: None,
            help_scroll: 0,
        }
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub fn cursor(&self) -> &Cursor {
        &self.cursor
    }

    pub fn search(&self) -> &Search {
        &self.search
    }

    pub fn flash(&mut self, text: impl Into<String>, now_ms: u64) {
        self.status.flash(text, now_ms, self.options.flash_ms);
    }

    /// Put the cursor on its starting stop if it has none yet.
    pub fn init(&mut self, env: &mut Env) -> bool {
        self.cursor.init(env)
    }

    /// Scroll just far enough to show the focused stop, laying the document
    /// out as far as it takes to find it. Returns whether the view moved.
    pub fn reveal_cursor(&mut self, env: &mut Env) -> bool {
        loop {
            let stops = collect_stops(env.layout);
            let exact = self
                .cursor
                .src
                .as_ref()
                .and_then(|src| stops.iter().find(|stop| &stop.src == src));
            if let Some(stop) = exact {
                return env.reveal(stop.rect.y, stop.rect.h);
            }
            if !env.lay_out_more() {
                return false;
            }
        }
    }

    /// Mouse focus and selection share the keyboard's block cursor. A pointer
    /// action also cancels incomplete key sequences such as `y` and `gg`.
    pub fn focus_source(&mut self, src: Range<usize>, anchor: Option<Range<usize>>) -> bool {
        let changed = self.cursor.src.as_ref() != Some(&src)
            || self.visual_anchor != anchor
            || self.operator.is_some()
            || self.keymap.has_pending();
        self.cursor.src = Some(src);
        self.visual_anchor = anchor;
        self.operator = None;
        self.keymap.reset();
        changed
    }

    pub fn jump_section(&mut self, env: &mut Env, block: usize) -> bool {
        let from = self.position_in(env);
        let cleared = self.clear();
        let moved = self.cursor.go_to_section(env, block);
        self.note_jump(from, env);
        moved || cleared
    }

    /// Where the cursor is: its top-level block and the scroll offset.
    pub fn position(&self, layout: &Layout, scroll: f32) -> Position {
        let stops = collect_stops(layout);
        let block = self.cursor.locate(&stops).map_or(0, |at| stops[at].top);
        Position { block, scroll }
    }

    fn position_in(&self, env: &Env) -> Position {
        self.position(env.layout, *env.scroll)
    }

    /// Remember `from` as a jump if the cursor has left its block since.
    fn note_jump(&mut self, from: Position, env: &Env) {
        if self.position_in(env).block != from.block {
            self.jumps.push(from);
        }
    }

    /// Show `[at/of]` for the window's argument list; `None` hides it.
    pub fn set_arg_position(&mut self, position: Option<(usize, usize)>) {
        self.arg_position = position;
    }

    /// The jumps made since the last call, oldest first.
    pub fn take_jumps(&mut self) -> Vec<Position> {
        std::mem::take(&mut self.jumps)
    }

    /// Put the cursor back at `position`: on the first stop of its block,
    /// with the scroll it had, then nudged so the cursor shows.
    pub fn restore(&mut self, env: &mut Env, position: Position) -> bool {
        self.clear();
        env.lay_out_through(position.block);
        let stops = collect_stops(env.layout);
        let stop = stops
            .iter()
            .find(|stop| stop.top == position.block)
            .or_else(|| stops.iter().rfind(|stop| stop.top <= position.block));
        if let Some(stop) = stop {
            self.cursor.src = Some(stop.src.clone());
        }
        env.set_scroll(position.scroll);
        self.reveal_cursor(env);
        true
    }

    /// Copy using the supplied clipboard, without invoking page actions.
    pub fn copy_focused(&mut self, now_ms: u64, env: &mut Env, clipboard: &mut dyn Clipboard) {
        self.copy_at(None, now_ms, env, clipboard);
    }

    /// Copy `src`, or the focused stop when it is `None`.
    pub fn copy_at(
        &mut self,
        src: Option<Range<usize>>,
        now_ms: u64,
        env: &mut Env,
        clipboard: &mut dyn Clipboard,
    ) {
        let mut actions = NoActions;
        let mut paste = NoClipboard;
        let mut history = NoHistory;
        let mut io = Io {
            actions: &mut actions,
            clipboard,
            paste: &mut paste,
            history: &mut history,
        };
        if self.visual_anchor.is_some() {
            self.yank_selection(now_ms, env, &mut io);
        } else if let Some(src) = src {
            self.yank_source(src, now_ms, env, &mut io);
        } else {
            self.yank_target(Target::Block, now_ms, env, &mut io);
        }
    }

    /// Keep the focused stop on screen after a scroll: when it has left the
    /// viewport, move focus to the nearest stop still in view. Returns
    /// whether the focus moved.
    pub fn focus_visible(&mut self, env: &mut Env) -> bool {
        let stops = collect_stops(env.layout);
        let Some(at) = self.cursor.locate(&stops) else {
            return false;
        };
        let scroll = *env.scroll;
        let viewport = env.viewport;
        let stop = &stops[at];
        if stop.rect.bottom() > scroll && stop.rect.y < scroll + viewport {
            return false;
        }
        // In the empty scroll space below the last block there is no visible
        // stop; fall back to the nearest end of the document.
        let target = if stop.rect.y < scroll {
            stops
                .iter()
                .position(|s| s.rect.bottom() > scroll)
                .or_else(|| stops.len().checked_sub(1))
        } else {
            stops
                .iter()
                .rposition(|s| s.rect.y < scroll + viewport)
                .or(Some(0))
        };
        let Some(target) = target.filter(|&target| target != at) else {
            return false;
        };
        self.cursor.src = Some(stops[target].src.clone());
        true
    }

    /// Point the cursor at `src` (the source range of a stop in the document
    /// about to be shown). `None` leaves it to find its own place.
    pub fn retarget_cursor(&mut self, src: Option<Range<usize>>) {
        if src.is_some() {
            self.cursor.src = src;
        }
    }

    /// The document was replaced: redo the search and drop the selection.
    pub fn document_changed(&mut self, doc: &Doc) {
        self.visual_anchor = None;
        let query = self.search.query.clone();
        self.search.run(doc, query);
    }

    pub fn state(&self) -> StateName {
        match self.mode {
            Mode::Search => StateName::Search,
            Mode::Command => StateName::Command,
            Mode::Help => StateName::Help,
            Mode::Page if self.visual_anchor.is_some() => StateName::Visual,
            Mode::Page => StateName::Page,
        }
    }

    /// Whether the status bar is showing a prompt that owns the keys.
    pub fn in_prompt(&self) -> bool {
        self.mode != Mode::Page
    }

    pub fn status_view(&self, now_ms: u64) -> StatusView {
        let pending = match &self.operator {
            Some(operator) => operator.pending_text(),
            None => self.keymap.pending_text(),
        };
        let right = if !pending.is_empty() {
            pending
        } else {
            self.search_summary()
        };
        let right = match self.arg_position {
            Some((at, of)) if right.is_empty() => format!("[{at}/{of}]"),
            Some((at, of)) => format!("{right}  [{at}/{of}]"),
            None => right,
        };
        StatusView {
            state: self.state(),
            message: self.status.current(now_ms).unwrap_or("").to_owned(),
            prompt: None,
            right,
            notice: None,
            progress: None,
            input: None,
        }
    }

    /// The text of the `:` line while it is open. The page paints it as a bar
    /// above the status bar.
    pub fn command_box(&self) -> Option<&str> {
        (self.mode == Mode::Command).then(|| self.line.text())
    }

    pub fn set_fleeting(&mut self, fleeting: bool) {
        self.fleeting = fleeting;
    }

    /// Ask the window to close this page's buffer, leaving the window open.
    fn close_fleeting(&mut self, out: &mut Outcome) {
        out.requests.push(Request::Buffer(BufferCommand::Delete {
            target: None,
            force: true,
        }));
    }

    /// The caret of the open `:` or `/` line, as a byte offset into its text.
    pub fn line_cursor(&self) -> usize {
        self.line.cursor()
    }

    /// Where the paths on the `:` line start, for completion.
    pub fn set_path_base(&mut self, base: PathBase) {
        self.completer.set_base(base);
    }

    #[cfg(test)]
    pub fn completer_mut(&mut self) -> &mut Completer {
        &mut self.completer
    }

    /// What completion shows above the `:` line.
    pub fn completion_popup(&self) -> Option<Popup<'_>> {
        self.completer.popup(self.command_box()?)
    }

    /// How soon to call [`Nav::tick_completion`]; `None` while completion
    /// waits for nothing.
    pub fn completion_period(&self) -> Option<Duration> {
        self.completer.tick_period()
    }

    /// Take what completion was waiting for. Returns whether to repaint.
    pub fn tick_completion(&mut self) -> bool {
        self.completer.tick(&mut self.line)
    }

    /// The text of the search box while it is open. The page paints it in the
    /// corner rather than on the status bar.
    pub fn search_box(&self) -> Option<&str> {
        (self.mode == Mode::Search).then(|| self.line.text())
    }

    /// The rows of the key reference and its scroll, while it is open.
    pub fn help_view(&self) -> Option<(Vec<help::Row>, usize)> {
        (self.mode == Mode::Help).then(|| (help::rows(&self.keymap), self.help_scroll))
    }

    /// Save the scroll position that the key list was drawn at.
    pub fn help_painted(&mut self, scroll: usize) {
        self.help_scroll = scroll;
    }

    /// The footer of the key reference, naming the keys that close it.
    pub fn help_hint(&self) -> String {
        help::hint(&self.keymap.bindings_of(Action::Help))
    }

    fn search_summary(&self) -> String {
        let (true, Some(query)) = (self.show_search, &self.search.query) else {
            return String::new();
        };
        match self.search.position() {
            Some((at, total)) => format!("[{at}/{total}] /{}", query.text),
            None => format!("/{}", query.text),
        }
    }

    /// The query to highlight and the match to emphasise, if any.
    pub fn highlight(&self) -> Option<(Query, Option<Hit>)> {
        if self.mode == Mode::Search {
            return Query::smartcase(self.line.text()).map(|query| (query, None));
        }
        if !self.show_search {
            return None;
        }
        let query = self.search.query.clone()?;
        Some((query, self.search.current_hit()))
    }

    /// Where the focus band and the visual selection go.
    pub fn bands(&self, layout: &Layout) -> Bands {
        let stops = collect_stops(layout);
        let Some(at) = self.cursor.locate(&stops) else {
            return Bands::default();
        };
        let focus = stops[at].rect;
        let focus_kind = stops[at].kind;
        let mut selection = None;
        let mut outlined = Vec::new();
        let anchor = self
            .visual_anchor
            .as_ref()
            .and_then(|anchor| stops.iter().position(|stop| &stop.src == anchor));
        if let Some(from) = anchor {
            let (low, high) = (from.min(at), from.max(at));
            let covered = &stops[low..=high];
            let lone_heading = covered.len() == 1 && focus_kind == StopKind::Heading;
            let top = covered.iter().map(|s| s.rect.y).fold(f32::MAX, f32::min);
            let bottom = covered
                .iter()
                .map(|s| s.rect.bottom())
                .fold(f32::MIN, f32::max);
            if !lone_heading {
                selection = Some(Rect::new(focus.x, top, focus.w, bottom - top));
            }
            // Code, tables and diagrams cut through the band; a question
            // keeps its ring only while it has the cursor.
            let cursor = &stops[at].src;
            outlined = covered
                .iter()
                .filter(|s| {
                    matches!(s.kind, StopKind::Special | StopKind::Note)
                        || (s.kind == StopKind::Question && &s.src == cursor)
                })
                .map(|s| (s.kind, s.rect))
                .collect();
        }
        Bands {
            focus: Some(focus),
            focus_kind,
            selection,
            outlined,
            heading: (focus_kind == StopKind::Heading).then(|| stops[at].src.clone()),
        }
    }

    // The source span covered by the visual selection, if one is active.
    pub fn selection_range(&self, layout: &Layout) -> Option<Range<usize>> {
        let anchor = self.visual_anchor.as_ref()?;
        let stops = collect_stops(layout);
        let from = stops.iter().position(|stop| &stop.src == anchor)?;
        let to = self.cursor.locate(&stops)?;
        let (low, high) = (from.min(to), from.max(to));
        Some(stops[low].src.start..stops[high].src.end)
    }

    /// Return the source ranges of the selected blocks, or of the focused block if
    /// nothing is selected.
    fn selected_stops(&self, layout: &Layout) -> Vec<Range<usize>> {
        let stops = collect_stops(layout);
        let Some(at) = self.cursor.locate(&stops) else {
            return Vec::new();
        };
        let from = self
            .visual_anchor
            .as_ref()
            .and_then(|anchor| stops.iter().position(|stop| &stop.src == anchor))
            .unwrap_or(at);
        stops[from.min(at)..=from.max(at)]
            .iter()
            .map(|stop| stop.src.clone())
            .collect()
    }

    /// Yank `text` and end the visual selection.
    pub fn yank_piece(&mut self, text: &str, now_ms: u64, io: &mut Io) {
        self.visual_anchor = None;
        self.copy(text, &yank::piece_label(text), now_ms, io);
    }

    /// Handle one key press.
    pub fn handle(&mut self, input: &KeyInput, now_ms: u64, env: &mut Env, io: &mut Io) -> Outcome {
        let mut out = Outcome::default();
        self.cursor.init(env);
        match self.mode {
            Mode::Page => self.page_key(input, now_ms, env, io, &mut out),
            Mode::Search | Mode::Command => self.line_key(input, now_ms, env, io, &mut out),
            Mode::Help => self.help_key(input, now_ms, &mut out),
        }
        out
    }

    fn page_key(
        &mut self,
        input: &KeyInput,
        now_ms: u64,
        env: &mut Env,
        io: &mut Io,
        out: &mut Outcome,
    ) {
        if let Some(operator) = &mut self.operator {
            if operator.expired(now_ms) {
                self.operator = None;
            } else {
                let step = operator.feed(&input.chord);
                out.redraw = true;
                match step {
                    Step::Pending => {}
                    Step::Cancel => self.operator = None,
                    Step::Run(target) => {
                        self.operator = None;
                        self.yank_target(target, now_ms, env, io);
                    }
                }
                return;
            }
        }
        let had_pending = self.keymap.has_pending();
        let digits_are_counts = !self.digit_picks_option(io);
        match self.keymap.feed(&input.chord, now_ms, digits_are_counts) {
            Resolved::Pending => out.redraw = true,
            Resolved::Unbound => out.redraw = had_pending,
            Resolved::Action { action, count } => {
                out.redraw = true;
                self.run(action, count, now_ms, env, io, out);
            }
        }
    }

    fn digit_picks_option(&self, io: &Io) -> bool {
        self.cursor
            .src
            .as_ref()
            .is_some_and(|src| io.actions.digit_selects_option(src))
    }

    fn run(
        &mut self,
        action: Action,
        count: Option<u32>,
        now_ms: u64,
        env: &mut Env,
        io: &mut Io,
        out: &mut Outcome,
    ) {
        let steps = i64::from(count.unwrap_or(1).max(1));
        let nth = count.map(|count| count as usize);
        let fraction = env.layout.theme().scroll_fraction;
        // Long moves are jumps, kept for ctrl+o; j, k and scrolling are not.
        let jump_from = matches!(
            action,
            Action::Top
                | Action::Bottom
                | Action::SectionNext
                | Action::SectionPrev
                | Action::SearchNext
                | Action::SearchPrev
        )
        .then(|| self.position_in(env));
        if action == Action::FirstUnanswered {
            // The page moves the cursor once the feedback layer finds the
            // question, so record where it was now.
            let from = self.position_in(env);
            self.jumps.push(from);
        }
        self.run_action(action, steps, count, nth, fraction, now_ms, env, io, out);
        if let Some(from) = jump_from {
            self.note_jump(from, env);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_action(
        &mut self,
        action: Action,
        steps: i64,
        count: Option<u32>,
        nth: Option<usize>,
        fraction: f32,
        now_ms: u64,
        env: &mut Env,
        io: &mut Io,
        out: &mut Outcome,
    ) {
        match action {
            Action::NextBlock => out.redraw = self.cursor.move_by(env, steps),
            Action::PrevBlock => out.redraw = self.cursor.move_by(env, -steps),
            Action::HalfPageDown => out.redraw = self.cursor.half_page(env, steps, fraction),
            Action::HalfPageUp => out.redraw = self.cursor.half_page(env, -steps, fraction),
            Action::SectionNext => out.redraw = self.cursor.section(env, steps),
            Action::SectionPrev => out.redraw = self.cursor.section(env, -steps),
            Action::Top => out.redraw = self.cursor.to_top(env, nth),
            Action::Bottom => out.redraw = self.cursor.to_bottom(env, nth),
            Action::AlignTop => out.redraw = self.cursor.align(env, Align::Top),
            Action::AlignCenter => out.redraw = self.cursor.align(env, Align::Center),
            Action::AlignBottom => out.redraw = self.cursor.align(env, Align::Bottom),
            Action::ScrollLeft => out.redraw = self.scroll_code(env, -1.0),
            Action::ScrollRight => out.redraw = self.scroll_code(env, 1.0),
            Action::ToggleRail => out.requests.push(Request::ToggleRail),
            Action::TogglePathBar => out.requests.push(Request::TogglePathBar),
            Action::GotoFile => {
                let range = match self.selection_range(env.layout) {
                    Some(range) => Some(range),
                    None => self.cursor.src.clone(),
                };
                self.visual_anchor = None;
                match range {
                    Some(range) => out.requests.push(Request::GotoFile(range)),
                    None => self.flash("gf: no file path here", now_ms),
                }
                out.redraw = true;
            }
            Action::ZoomIn => out.requests.push(Request::Zoom(ZoomStep::In)),
            Action::ZoomOut => out.requests.push(Request::Zoom(ZoomStep::Out)),
            Action::ZoomReset => out.requests.push(Request::Zoom(ZoomStep::Reset)),
            Action::Reload => out.requests.push(Request::Reload),
            Action::Quit => self.quit(false, now_ms, io, out),
            Action::JumpBack => out
                .requests
                .push(Request::Buffer(BufferCommand::Jump(-steps))),
            Action::JumpForward => out
                .requests
                .push(Request::Buffer(BufferCommand::Jump(steps))),
            Action::AlternateBuffer => out.requests.push(Request::Buffer(BufferCommand::Go(
                command::BufferTarget::Alternate,
            ))),
            Action::SearchOpen => self.open_prompt(Mode::Search),
            Action::SearchNext => self.search_step(true, now_ms, env),
            Action::SearchPrev => self.search_step(false, now_ms, env),
            Action::CommandOpen => self.open_prompt(Mode::Command),
            Action::ShellOpen => self.open_shell(env),
            Action::Responses => out.requests.push(Request::Responses),
            Action::Help => self.open_help(),
            Action::Visual => {
                self.visual_anchor = match self.visual_anchor {
                    Some(_) => None,
                    None => self.cursor.src.clone(),
                };
            }
            Action::Yank if self.visual_anchor.is_some() => self.yank_selection(now_ms, env, io),
            Action::Yank => self.operator = Some(Operator::start_with_count(now_ms, count)),
            Action::YankPage => self.copy_page(now_ms, env, io),
            Action::SpecialYank => {
                let stops = self.selected_stops(env.layout);
                out.requests.push(Request::SpecialYank(stops));
            }
            Action::CopyFeedback => {
                let result = io.actions.copy_feedback();
                self.report(result, now_ms, "no feedback to copy");
            }
            Action::Clear if self.fleeting && !self.clear() => self.close_fleeting(out),
            Action::Clear => out.redraw = self.clear(),
            Action::OpenReply => self.feedback(FeedbackAction::OpenReply, now_ms, io),
            Action::OpenComment => self.feedback(FeedbackAction::OpenComment, now_ms, io),
            Action::OpenCommentAbove => self.feedback(FeedbackAction::OpenCommentAbove, now_ms, io),
            Action::EditBlock => self.feedback(FeedbackAction::EditBlock, now_ms, io),
            Action::Insert => self.feedback(FeedbackAction::Edit(EditAt::Keep), now_ms, io),
            Action::InsertStart => self.feedback(FeedbackAction::Edit(EditAt::Start), now_ms, io),
            Action::InsertEnd => self.feedback(FeedbackAction::Edit(EditAt::End), now_ms, io),
            Action::DeleteComment => self.feedback(FeedbackAction::DeleteComment, now_ms, io),
            Action::DeleteLine => self.feedback(FeedbackAction::DeleteLine, now_ms, io),
            Action::PasteBelow => self.feedback(FeedbackAction::PasteBelow, now_ms, io),
            Action::PasteAbove => self.feedback(FeedbackAction::PasteAbove, now_ms, io),
            Action::Undo => self.feedback(FeedbackAction::Undo, now_ms, io),
            Action::Redo => self.feedback(FeedbackAction::Redo, now_ms, io),
            Action::Review => self.feedback(FeedbackAction::Review, now_ms, io),
            Action::FirstUnanswered => self.feedback(FeedbackAction::FirstUnanswered, now_ms, io),
            Action::PickOption(number) => {
                self.feedback(FeedbackAction::PickOption(number), now_ms, io)
            }
        }
    }

    fn feedback(&mut self, action: FeedbackAction, now_ms: u64, io: &mut Io) {
        let result = io.actions.feedback(action, self.cursor.src.as_ref());
        self.report(result, now_ms, "not available in this viewer yet");
    }

    fn report(&mut self, result: ActionResult, now_ms: u64, unsupported: &str) {
        match result {
            ActionResult::Done(message)
            | ActionResult::Nothing(message)
            | ActionResult::Pending(message)
            | ActionResult::Failed(message) => self.flash(message, now_ms),
            ActionResult::Unsupported => self.flash(unsupported, now_ms),
        }
    }

    fn clear(&mut self) -> bool {
        let changed = self.visual_anchor.is_some()
            || self.show_search
            || self.keymap.has_pending()
            || self.operator.is_some();
        self.visual_anchor = None;
        self.show_search = false;
        self.operator = None;
        self.keymap.reset();
        changed
    }

    /// `h` and `l`: scroll the focused code block sideways, else the first
    /// wide one in view.
    fn scroll_code(&mut self, env: &mut Env, direction: f32) -> bool {
        let theme = env.layout.theme();
        let line = theme.font_size * theme.line_height * env.layout.scale();
        let delta = direction * line * 3.0;
        if let Some(stop) = self.cursor.stop(env.layout) {
            let focused = env.layout.scroller_with_src(stop.top, &stop.src);
            if let Some(block) = focused {
                return block.scroll_by_x(delta);
            }
            if stop.kind == StopKind::Special {
                return false;
            }
        }
        let (top, bottom) = (*env.scroll, *env.scroll + env.viewport);
        env.layout
            .scroller_in(top, bottom)
            .is_some_and(|block| block.scroll_by_x(delta))
    }

    /// `:q`, `q`: refused while this page has unsaved changes (vim's E37);
    /// otherwise the window closes, which sends saved feedback. `force` is
    /// `:q!`, which drops unsaved changes first.
    fn quit(&mut self, force: bool, now_ms: u64, io: &mut Io, out: &mut Outcome) {
        if self.fleeting {
            return self.close_fleeting(out);
        }
        if !force && io.actions.has_unsaved() {
            self.flash(UNSAVED_REFUSAL, now_ms);
            return;
        }
        out.requests.push(Request::Buffer(BufferCommand::Quit {
            force,
            write: false,
        }));
    }

    fn open_prompt(&mut self, mode: Mode) {
        self.mode = mode;
        self.line.clear();
        self.completer.reset();
        self.history.stop_browsing();
        self.keymap.reset();
    }

    /// Open `:!`, staged with the focused code block when it is a shell
    /// command, so Enter runs it.
    fn open_shell(&mut self, env: &mut Env) {
        let staged = self
            .cursor
            .stop(env.layout)
            .filter(|stop| stop.kind == StopKind::Special)
            .and_then(|stop| {
                let text = env.doc.source.get(stop.src.clone())?;
                let text = yank::outside_container(&env.doc.source, stop.src.start, text);
                command::shell_block(&text)
            });
        self.open_prompt(Mode::Command);
        self.line.insert("!");
        if let Some(staged) = staged {
            self.line.insert(&staged);
        }
    }

    fn paste_into_line(&mut self, now_ms: u64, io: &mut Io) {
        match io.paste.paste() {
            Ok(text) => self.line.paste(&text, self.mode == Mode::Command),
            Err(error) => {
                let reason: String = error
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(80)
                    .collect();
                self.flash(format!("Paste failed: {reason}"), now_ms);
            }
        }
    }

    fn close_prompt(&mut self) {
        self.mode = Mode::Page;
        self.line.clear();
        self.completer.reset();
        self.history.stop_browsing();
    }

    fn open_help(&mut self) {
        self.mode = Mode::Help;
        self.help_scroll = 0;
        self.keymap.reset();
    }

    fn help_key(&mut self, input: &KeyInput, now_ms: u64, out: &mut Outcome) {
        match help::handle(
            &input.chord,
            &mut self.help_scroll,
            &mut self.keymap,
            now_ms,
        ) {
            help::HelpKey::Ignored => {}
            help::HelpKey::Moved => out.redraw = true,
            help::HelpKey::Zoom(step) => out.requests.push(Request::Zoom(step)),
            help::HelpKey::Close => {
                self.mode = Mode::Page;
                self.keymap.reset();
                out.redraw = true;
            }
        }
    }

    fn line_key(
        &mut self,
        input: &KeyInput,
        now_ms: u64,
        env: &mut Env,
        io: &mut Io,
        out: &mut Outcome,
    ) {
        out.redraw = true;
        let chord = &input.chord;
        if chord.key == "tab" && !chord.ctrl && !chord.alt {
            if self.mode == Mode::Command {
                self.completer.tab(&mut self.line, chord.shift);
            }
            return;
        }
        if self.mode == Mode::Command && self.history_key(chord, io) {
            self.completer.line_changed(self.line.text());
            return;
        }
        self.history.stop_browsing();
        self.edit_line(input, now_ms, env, io, out);
        self.completer.line_changed(self.line.text());
    }

    /// Up and Down, or Ctrl-p and Ctrl-n, step through earlier `:` lines.
    /// Returns false for any other key.
    fn history_key(&mut self, chord: &keymap::Chord, io: &mut Io) -> bool {
        if chord.alt || chord.shift {
            return false;
        }
        let older = match (chord.ctrl, chord.key.as_str()) {
            (false, "up") | (true, "p") => true,
            (false, "down") | (true, "n") => false,
            _ => return false,
        };
        if !older {
            self.history.newer(&mut self.line);
            return true;
        }
        if !self.history.is_browsing() {
            self.history.open(io.history.load());
        }
        self.history.older(&mut self.line);
        true
    }

    fn edit_line(
        &mut self,
        input: &KeyInput,
        now_ms: u64,
        env: &mut Env,
        io: &mut Io,
        out: &mut Outcome,
    ) {
        let chord = &input.chord;
        match chord.key.as_str() {
            "escape" => return self.close_prompt(),
            "c" if chord.ctrl => return self.close_prompt(),
            "enter" if !chord.ctrl => return self.submit(!chord.shift, now_ms, env, io, out),
            "backspace" if !chord.ctrl && !chord.alt => {
                if !self.line.backspace() {
                    self.close_prompt();
                }
                return;
            }
            "v" if chord.ctrl && !chord.alt => return self.paste_into_line(now_ms, io),
            _ => {}
        }
        if self.line.edit(chord) || chord.ctrl || chord.alt {
            return;
        }
        let Some(text) = &input.text else {
            return;
        };
        match self.mode {
            Mode::Command => self.completer.insert(&mut self.line, text),
            _ => self.line.insert(text),
        }
    }

    /// Run the open prompt. `forward` is false for Shift-Enter, which
    /// searches backward.
    fn submit(
        &mut self,
        forward: bool,
        now_ms: u64,
        env: &mut Env,
        io: &mut Io,
        out: &mut Outcome,
    ) {
        let mode = self.mode;
        let text = self.line.text().to_owned();
        self.close_prompt();
        if mode == Mode::Command {
            io.history.record(text.trim_start_matches([':', ' ']));
        }
        match mode {
            Mode::Search => {
                let from = self.position_in(env);
                self.search_submit(&text, forward, now_ms, env);
                self.note_jump(from, env);
            }
            Mode::Command => self.run_command(&text, now_ms, env, io, out),
            Mode::Page | Mode::Help => {}
        }
    }

    fn run_command(
        &mut self,
        line: &str,
        now_ms: u64,
        env: &mut Env,
        io: &mut Io,
        out: &mut Outcome,
    ) {
        match command::parse(line) {
            Command::Empty => {}
            Command::Quit => self.quit(false, now_ms, io, out),
            Command::QuitForce => self.quit(true, now_ms, io, out),
            Command::Export => {
                let result = io.actions.export();
                self.report(result, now_ms, "no feedback to export");
            }
            Command::Copy => self.copy_page(now_ms, env, io),
            Command::Feedback => {
                let result = io.actions.copy_feedback();
                self.report(result, now_ms, "no feedback to copy");
            }
            Command::Write => {
                let result = io.actions.write();
                self.report(result, now_ms, "nothing to save");
            }
            // Closing saves what is unsaved, then sends it, so `:wq` is a
            // quit that saves this page instead of refusing.
            Command::WriteQuit { force } => out
                .requests
                .push(Request::Buffer(BufferCommand::Quit { force, write: true })),
            Command::Shell(command) => out.requests.push(Request::Shell(command)),
            Command::Open => out.requests.push(Request::Pick(PickScope::All)),
            Command::Recent => out.requests.push(Request::Pick(PickScope::Recent)),
            Command::Help => self.open_help(),
            Command::Buffer(command) => out.requests.push(Request::Buffer(command)),
            Command::Unknown(name) => self.flash(format!("Not a command: :{name}"), now_ms),
        }
    }

    fn cursor_block(&self, env: &Env) -> usize {
        let stops = collect_stops(env.layout);
        self.cursor.locate(&stops).map_or(0, |at| stops[at].top)
    }

    fn search_submit(&mut self, text: &str, forward: bool, now_ms: u64, env: &mut Env) {
        let query = if text.is_empty() {
            // An empty pattern repeats the last one, as in vim.
            match self.search.query.clone() {
                Some(query) => Some(query),
                None => return,
            }
        } else {
            Query::smartcase(text)
        };
        self.search.run(env.doc, query);
        self.show_search = true;
        let before = self.matches_before_cursor(env);
        match self.search.step_from_cursor(forward, before) {
            Some((hit, wrapped)) => self.land(hit, wrapped, forward, now_ms, env),
            None => {
                let pattern = self
                    .search
                    .query
                    .as_ref()
                    .map_or("", |query| query.text.as_str());
                let message = format!("Pattern not found: {pattern}");
                self.flash(message, now_ms);
            }
        }
    }

    fn search_step(&mut self, forward: bool, now_ms: u64, env: &mut Env) {
        if self.search.query.is_none() {
            self.flash("No previous search", now_ms);
            return;
        }
        self.show_search = true;
        let stepped = if self.search.position().is_some() {
            self.search.step(forward, 0)
        } else {
            let before = self.matches_before_cursor(env);
            self.search.step_from_cursor(forward, before)
        };
        match stepped {
            Some((hit, wrapped)) => self.land(hit, wrapped, forward, now_ms, env),
            None => {
                let pattern = self
                    .search
                    .query
                    .as_ref()
                    .map_or("", |query| query.text.as_str());
                let message = format!("Pattern not found: {pattern}");
                self.flash(message, now_ms);
            }
        }
    }

    /// How many matches lie before the focused stop: those in earlier
    /// top-level blocks plus those on rows above the stop inside its block.
    fn matches_before_cursor(&self, env: &mut Env) -> usize {
        let Some(query) = self.search.query.clone() else {
            return 0;
        };
        let stops = collect_stops(env.layout);
        let Some(stop) = self.cursor.locate(&stops).map(|at| &stops[at]) else {
            return 0;
        };
        let earlier = self.search.matches_before(stop.top);
        let above = search::block_match_baselines(env.layout, &query, stop.top)
            .into_iter()
            .filter(|baseline| *baseline < stop.rect.y - 0.5)
            .count();
        earlier + above
    }

    /// Show a match: centre it and put the cursor on the stop that holds it.
    /// `forward` is the direction of travel, which names the wrap flash.
    fn land(&mut self, hit: Hit, wrapped: bool, forward: bool, now_ms: u64, env: &mut Env) {
        if let Some(query) = self.search.query.clone() {
            search::centre_on(env, &query, hit);
            search::reveal_x(env.layout, &query, hit);
            match search::locate_baseline(env.layout, &query, hit) {
                Some(y) => self.cursor.go_to_row(env, hit.block, y),
                None => self.cursor.go_to_block(env, hit.block),
            };
        } else {
            self.cursor.go_to_block(env, hit.block);
        }
        if wrapped {
            let message = if forward {
                "search hit BOTTOM, continuing at TOP"
            } else {
                "search hit TOP, continuing at BOTTOM"
            };
            self.flash(message, now_ms);
        }
    }

    fn yank_source(&mut self, src: Range<usize>, now_ms: u64, env: &mut Env, io: &mut Io) {
        let ranges = [src];
        let text = io.actions.yank_document(env.doc).blocks_text(&ranges);
        self.copy_blocks(&text, &ranges, env, now_ms, io);
    }

    fn yank_target(&mut self, target: Target, now_ms: u64, env: &mut Env, io: &mut Io) {
        let Some(src) = self.cursor.src.clone() else {
            return self.flash("nothing to yank", now_ms);
        };
        match target {
            Target::Section { inner } => {
                let top = self.cursor_block(env);
                let text = io
                    .actions
                    .yank_document(env.doc)
                    .section_text(env.doc, top, inner);
                self.copy(&text, "section", now_ms, io);
            }
            Target::Block => {
                let ranges = [src];
                let text = io.actions.yank_document(env.doc).blocks_text(&ranges);
                self.copy_blocks(&text, &ranges, env, now_ms, io);
            }
            Target::Motion(delta) => {
                let ranges = self.stops_from_cursor(env, delta);
                let text = io.actions.yank_document(env.doc).blocks_text(&ranges);
                self.copy_blocks(&text, &ranges, env, now_ms, io);
            }
            Target::ToEnd => {
                env.lay_out_all();
                let ranges = self.stops_from_cursor(env, i64::MAX / 2);
                let text = io.actions.yank_document(env.doc).blocks_text(&ranges);
                self.copy_blocks(&text, &ranges, env, now_ms, io);
            }
        }
    }

    /// The source ranges of the cursor's stop and the `delta` stops after it
    /// (or before, when negative), laying out as far as needed.
    fn stops_from_cursor(&self, env: &mut Env, delta: i64) -> Vec<Range<usize>> {
        loop {
            let stops = collect_stops(env.layout);
            let Some(at) = self.cursor.locate(&stops) else {
                return Vec::new();
            };
            let other = at as i64 + delta;
            if other >= stops.len() as i64 && env.lay_out_more() {
                continue;
            }
            let other = other.clamp(0, stops.len() as i64 - 1) as usize;
            let (low, high) = (at.min(other), at.max(other));
            return stops[low..=high]
                .iter()
                .map(|stop| stop.src.clone())
                .collect();
        }
    }

    fn yank_selection(&mut self, now_ms: u64, env: &mut Env, io: &mut Io) {
        let anchor = self.visual_anchor.take();
        let Some(anchor) = anchor else {
            return;
        };
        let stops = collect_stops(env.layout);
        let (Some(from), Some(to)) = (
            stops.iter().position(|stop| stop.src == anchor),
            self.cursor.locate(&stops),
        ) else {
            return self.flash("nothing to yank", now_ms);
        };
        let (low, high) = (from.min(to), from.max(to));
        let ranges: Vec<Range<usize>> = stops[low..=high].iter().map(|s| s.src.clone()).collect();
        let text = io.actions.yank_document(env.doc).blocks_text(&ranges);
        self.copy_blocks(&text, &ranges, env, now_ms, io);
    }

    fn copy_blocks(
        &mut self,
        text: &str,
        ranges: &[Range<usize>],
        env: &Env,
        now_ms: u64,
        io: &mut Io,
    ) {
        let code = ranges.len() == 1
            && env
                .doc
                .source
                .get(ranges[0].clone())
                .and_then(yank::fence_body)
                .is_some();
        let label = yank::describe(ranges.len(), code);
        self.copy(text, &label, now_ms, io);
    }

    /// `Y` and `:copy`: the page as Markdown, saved comments inline, led by a
    /// link to its file when it has one.
    fn copy_page(&mut self, now_ms: u64, env: &mut Env, io: &mut Io) {
        let text = io.actions.yank_document(env.doc).page_text();
        if text.trim().is_empty() {
            return self.flash("nothing to yank", now_ms);
        }
        let text = match io.actions.origin() {
            Some(origin) => format!("{}\n\n{text}", limpid_core::replies::file_link(&origin)),
            None => text,
        };
        self.copy(&text, "page", now_ms, io);
    }

    fn copy(&mut self, text: &str, label: &str, now_ms: u64, io: &mut Io) {
        if text.trim().is_empty() {
            return self.flash("nothing to yank", now_ms);
        }
        match io.clipboard.copy(text) {
            Ok(()) => self.flash(format!("Yanked {label}"), now_ms),
            Err(error) => {
                let reason: String = error
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(80)
                    .collect();
                self.flash(format!("Yank failed: {reason}"), now_ms);
            }
        }
    }
}

/// The tint of the visual selection.
pub fn selection_tint(theme: &Theme) -> Color {
    theme.selection
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{layout::lay_out, text::Fonts};
    use limpid_core::{
        doc::{Mode as DocMode, parse},
        settings::Settings,
    };

    struct World {
        doc: Doc,
        layout: Layout,
        fonts: Fonts,
        scroll: f32,
        viewport: f32,
        nav: Nav,
        actions: Fake,
        clipboard: Recorder,
        paste: FakePaste,
        history: FakeHistory,
        now: u64,
    }

    /// Kept in memory, as the history file would keep it.
    #[derive(Default)]
    struct FakeHistory {
        entries: Vec<String>,
    }

    impl CommandHistory for FakeHistory {
        fn load(&mut self) -> Vec<String> {
            self.entries.clone()
        }

        fn record(&mut self, line: &str) -> Vec<String> {
            self.entries =
                limpid_core::command_history::appended(std::mem::take(&mut self.entries), line);
            self.entries.clone()
        }
    }

    #[derive(Default)]
    struct FakePaste {
        result: Option<Result<String, String>>,
        reads: usize,
    }

    impl Paste for FakePaste {
        fn paste(&mut self) -> Result<String, String> {
            self.reads += 1;
            self.result.clone().unwrap_or_else(|| Ok(String::new()))
        }
    }

    #[derive(Default)]
    struct Fake {
        unsaved: bool,
        fields: bool,
        picked: Vec<FeedbackAction>,
        write_result: Option<ActionResult>,
        origin: Option<std::path::PathBuf>,
        feedback_copies: usize,
        feedback_result: Option<ActionResult>,
    }

    impl PageActions for Fake {
        fn origin(&self) -> Option<std::path::PathBuf> {
            self.origin.clone()
        }
        fn copy_feedback(&mut self) -> ActionResult {
            self.feedback_copies += 1;
            self.feedback_result
                .clone()
                .unwrap_or(ActionResult::Nothing("no feedback to copy".into()))
        }
        fn export(&mut self) -> ActionResult {
            self.write_result
                .clone()
                .unwrap_or(ActionResult::Nothing("no feedback to export".into()))
        }
        fn has_unsaved(&self) -> bool {
            self.unsaved
        }
        fn digit_selects_option(&self, _stop: &Range<usize>) -> bool {
            self.fields
        }
        fn feedback(
            &mut self,
            action: FeedbackAction,
            _stop: Option<&Range<usize>>,
        ) -> ActionResult {
            self.picked.push(action);
            ActionResult::Done("ok".into())
        }
        fn write(&mut self) -> ActionResult {
            self.write_result
                .clone()
                .unwrap_or(ActionResult::Nothing("nothing to save".into()))
        }
        fn write_and_send(&mut self) -> ActionResult {
            self.write_result
                .clone()
                .unwrap_or(ActionResult::Nothing("nothing to save".into()))
        }
    }

    #[derive(Default)]
    struct Recorder {
        copied: Vec<String>,
        fail: bool,
    }

    impl Clipboard for Recorder {
        fn copy(&mut self, text: &str) -> Result<(), String> {
            if self.fail {
                return Err("wl-copy: not found\nsecond line".into());
            }
            self.copied.push(text.to_owned());
            Ok(())
        }
    }

    impl World {
        fn new(markdown: &str, viewport: f32) -> Self {
            Self::with_keys(markdown, viewport, &BTreeMap::new())
        }

        fn with_keys(markdown: &str, viewport: f32, keys: &BTreeMap<String, String>) -> Self {
            let doc = parse(markdown, DocMode::File, &Settings::default());
            let mut fonts = Fonts::new();
            let layout = lay_out(&doc, 900.0, &Theme::dark(), 1.0, &mut fonts);
            World {
                doc,
                layout,
                fonts,
                scroll: 0.0,
                viewport,
                nav: Nav::new(keys, NavOptions::default()).unwrap(),
                actions: Fake::default(),
                clipboard: Recorder::default(),
                paste: FakePaste::default(),
                history: FakeHistory::default(),
                now: 0,
            }
        }

        fn press(&mut self, key: &str) -> Outcome {
            self.now += 10;
            let input = KeyInput::named(key);
            let mut env = Env {
                doc: &self.doc,
                layout: &mut self.layout,
                fonts: &mut self.fonts,
                scroll: &mut self.scroll,
                viewport: self.viewport,
            };
            let mut io = Io {
                actions: &mut self.actions,
                clipboard: &mut self.clipboard,
                paste: &mut self.paste,
                history: &mut self.history,
            };
            self.nav.handle(&input, self.now, &mut env, &mut io)
        }

        fn keys(&mut self, keys: &[&str]) -> Outcome {
            let mut last = Outcome::default();
            for key in keys {
                last = self.press(key);
            }
            last
        }

        fn typed(&mut self, text: &str) {
            for character in text.chars() {
                let name = if character == ' ' {
                    "space".to_owned()
                } else {
                    character.to_string()
                };
                self.press(&name);
            }
        }

        fn focused(&self) -> String {
            let stop = self.nav.cursor().stop(&self.layout).unwrap();
            self.doc.source[stop.src].trim().to_owned()
        }

        fn message(&self) -> String {
            self.nav.status_view(self.now).message
        }
    }

    fn paragraphs(count: usize) -> String {
        (0..count).map(|n| format!("paragraph {n}\n\n")).collect()
    }

    #[test]
    fn should_move_the_cursor_when_pressing_j_and_k() {
        let mut world = World::new("one\n\ntwo\n\nthree\n", 600.0);
        assert!(world.press("j").redraw);
        assert_eq!(world.focused(), "two");
        world.press("down");
        assert_eq!(world.focused(), "three");
        world.press("k");
        assert_eq!(world.focused(), "two");
        world.press("up");
        assert_eq!(world.focused(), "one");
    }

    #[test]
    fn should_move_by_the_count_when_a_number_precedes_j() {
        let mut world = World::new(&paragraphs(20), 600.0);
        world.keys(&["3", "j"]);
        assert_eq!(world.focused(), "paragraph 3");
        world.keys(&["1", "0", "j"]);
        assert_eq!(world.focused(), "paragraph 13");
        world.keys(&["2", "k"]);
        assert_eq!(world.focused(), "paragraph 11");
        assert_eq!(world.nav.keymap().pending_text(), "");
    }

    #[test]
    fn should_jump_with_gg_capital_g_and_counts() {
        let mut world = World::new(&paragraphs(30), 300.0);
        world.press("shift+g");
        assert_eq!(world.focused(), "paragraph 29");
        world.keys(&["g", "g"]);
        assert_eq!(world.focused(), "paragraph 0");
        world.keys(&["7", "shift+g"]);
        assert_eq!(world.focused(), "paragraph 6");
    }

    #[test]
    fn should_not_redraw_when_a_key_is_unbound() {
        let mut world = World::new("one\n\ntwo\n", 600.0);
        let outcome = world.press("F9");
        assert!(!outcome.redraw && outcome.requests.is_empty());
        let outcome = world.press("f1");
        assert_eq!(outcome.requests, vec![Request::ToggleRail]);
    }

    #[test]
    fn should_redraw_to_show_the_pending_keys_when_a_sequence_starts() {
        let mut world = World::new("one\n\ntwo\n", 600.0);
        assert!(world.press("g").redraw);
        assert_eq!(world.nav.status_view(world.now).right, "g");
        world.press("g");
        assert_eq!(world.nav.status_view(world.now).right, "");
    }

    #[test]
    fn should_ask_the_page_for_the_things_it_owns_when_pressing_their_keys() {
        let mut world = World::new("one\n", 600.0);
        assert_eq!(world.press("r").requests, vec![Request::Reload]);
        assert_eq!(world.press("+").requests, vec![Request::Zoom(ZoomStep::In)]);
        assert_eq!(
            world.press("-").requests,
            vec![Request::Zoom(ZoomStep::Out)]
        );
        assert_eq!(
            world.press("0").requests,
            vec![Request::Zoom(ZoomStep::Reset)]
        );
        assert_eq!(world.press("t").requests, vec![Request::ToggleRail]);
        assert_eq!(world.press("f8").requests, vec![Request::TogglePathBar]);
    }

    #[test]
    fn should_honour_remapped_keys_when_overrides_are_given() {
        let keys = BTreeMap::from([("next_block".to_owned(), "ctrl+n".to_owned())]);
        let mut world = World::with_keys("one\n\ntwo\n", 600.0, &keys);
        world.press("j");
        assert_eq!(world.focused(), "one");
        world.press("ctrl+n");
        assert_eq!(world.focused(), "two");
    }

    #[test]
    fn should_report_the_bad_override_when_building_the_nav() {
        let keys = BTreeMap::from([("nope".to_owned(), "j".to_owned())]);
        let error = Nav::new(&keys, NavOptions::default()).err().unwrap();
        assert!(error.contains("nope"));
    }

    // Search.

    #[test]
    fn should_jump_to_the_first_match_after_the_cursor_when_submitting_a_search() {
        let mut world = World::new("alpha\n\nbeta needle\n\ngamma\n\nneedle again\n", 600.0);
        world.press("/");
        assert_eq!(world.nav.state(), StateName::Search);
        world.typed("needle");
        world.press("enter");
        assert_eq!(world.nav.state(), StateName::Page);
        assert_eq!(world.focused(), "beta needle");
        assert_eq!(world.nav.search().position(), Some((1, 2)));
        assert_eq!(world.nav.status_view(world.now).right, "[1/2] /needle");
    }

    #[test]
    fn should_step_through_matches_and_wrap_when_pressing_n_and_capital_n() {
        let mut world = World::new("a needle\n\nfiller\n\nb needle\n\nfiller\n", 600.0);
        world.press("/");
        world.typed("needle");
        world.press("enter");
        assert_eq!(world.focused(), "a needle");
        world.press("n");
        assert_eq!(world.focused(), "b needle");
        world.press("n");
        assert_eq!(world.focused(), "a needle");
        assert!(world.message().contains("BOTTOM"), "{}", world.message());
        world.press("shift+n");
        assert_eq!(world.focused(), "b needle");
        assert!(world.message().contains("TOP"), "{}", world.message());
        world.press("shift+n");
        assert_eq!(world.focused(), "a needle");
    }

    const LIST: &str = "intro para\n\n- alpha\n- beta\n- gamma target\n- delta\n";

    #[test]
    fn should_focus_the_list_item_holding_the_match_when_submitting_a_search() {
        let mut world = World::new(LIST, 600.0);
        world.press("/");
        world.typed("target");
        world.press("enter");
        assert_eq!(world.focused(), "gamma target");
    }

    #[test]
    fn should_search_from_the_focused_item_when_the_cursor_is_inside_a_list() {
        let mut world = World::new(LIST, 600.0);
        world.press("/");
        world.typed("alpha");
        world.press("enter");
        assert_eq!(world.focused(), "alpha");
        for _ in 0..3 {
            world.press("j");
        }
        assert_eq!(world.focused(), "delta");
        world.press("/");
        world.typed("alpha");
        world.press("enter");
        assert_eq!(world.focused(), "alpha");
        assert!(world.message().contains("BOTTOM"), "{}", world.message());
    }

    #[test]
    fn should_report_the_bottom_wrap_when_the_only_match_is_stepped_backward_and_forward() {
        let mut world = World::new("one\n\nsole needle\n\nthree\n", 600.0);
        world.press("/");
        world.typed("needle");
        world.press("enter");
        world.press("n");
        assert!(world.message().contains("BOTTOM"), "{}", world.message());
        world.press("shift+n");
        assert!(world.message().contains("TOP"), "{}", world.message());
    }

    #[test]
    fn should_centre_the_match_when_jumping_to_a_far_match() {
        let source = paragraphs(80) + "the needle is here\n";
        let mut world = World::new(&source, 300.0);
        world.press("/");
        world.typed("needle");
        world.press("enter");
        assert!(world.scroll > 500.0, "{}", world.scroll);
        let query = Query::smartcase("needle").unwrap();
        let hit = world.nav.search().current_hit().unwrap();
        let y = search::locate_y(&world.layout, &query, hit).unwrap();
        assert!((y - world.scroll - 150.0).abs() < 25.0);
    }

    #[test]
    fn should_use_smartcase_when_the_pattern_has_a_capital() {
        let mut world = World::new("lower needle\n\nUpper Needle\n", 600.0);
        world.press("/");
        world.typed("needle");
        world.press("enter");
        assert_eq!(world.nav.search().len(), 2);
        world.press("/");
        world.typed("Needle");
        world.press("enter");
        assert_eq!(world.nav.search().len(), 1);
        assert_eq!(world.focused(), "Upper Needle");
    }

    #[test]
    fn should_flash_when_the_pattern_is_not_found() {
        let mut world = World::new("alpha\n", 600.0);
        world.press("/");
        world.typed("zebra");
        world.press("enter");
        assert_eq!(world.message(), "Pattern not found: zebra");
        world.press("n");
        assert_eq!(world.message(), "Pattern not found: zebra");
    }

    #[test]
    fn should_flash_when_n_is_pressed_before_any_search() {
        let mut world = World::new("alpha\n", 600.0);
        world.press("n");
        assert_eq!(world.message(), "No previous search");
    }

    #[test]
    fn should_repeat_the_last_search_when_submitting_an_empty_pattern() {
        let mut world = World::new("a needle\n\nb needle\n", 600.0);
        world.press("/");
        world.typed("needle");
        world.press("enter");
        world.press("/");
        world.press("enter");
        assert_eq!(world.nav.search().len(), 2);
        let mut fresh = World::new("a\n", 600.0);
        fresh.press("/");
        fresh.press("enter");
        assert_eq!(fresh.nav.state(), StateName::Page);
        assert_eq!(fresh.message(), "");
    }

    #[test]
    fn should_cancel_the_prompt_when_escape_or_backspace_on_empty_is_pressed() {
        let mut world = World::new("a\n", 600.0);
        world.press("/");
        world.typed("ab");
        world.press("escape");
        assert_eq!(world.nav.state(), StateName::Page);
        world.press("/");
        world.typed("a");
        world.press("backspace");
        assert_eq!(world.nav.state(), StateName::Search);
        world.press("backspace");
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_keep_page_keys_out_of_the_prompt_when_typing_a_pattern() {
        let mut world = World::new("one\n\ntwo\n", 600.0);
        world.press("/");
        world.typed("jjq:");
        assert_eq!(world.nav.state(), StateName::Search);
        assert_eq!(world.focused(), "one");
        world.press("ctrl+u");
        assert_eq!(world.nav.search_box(), Some(""));
    }

    #[test]
    fn should_search_for_text_with_spaces_and_capitals_when_typed() {
        let mut world = World::new("hello big World\n", 600.0);
        world.press("/");
        world.typed("big World");
        world.press("enter");
        assert_eq!(world.nav.search().len(), 1);
    }

    #[test]
    fn should_hide_highlights_but_keep_the_pattern_when_pressing_escape() {
        let mut world = World::new("needle\n\nneedle\n", 600.0);
        world.press("/");
        world.typed("needle");
        world.press("enter");
        assert!(world.nav.highlight().is_some());
        assert!(world.press("escape").redraw);
        assert!(world.nav.highlight().is_none());
        world.press("n");
        assert!(world.nav.highlight().is_some());
        assert!(!world.press("escape").redraw || world.nav.highlight().is_none());
    }

    #[test]
    fn should_highlight_while_typing_when_the_prompt_has_text() {
        let mut world = World::new("needle\n", 600.0);
        world.press("/");
        assert!(world.nav.highlight().is_none());
        world.typed("nee");
        let (query, hit) = world.nav.highlight().unwrap();
        assert_eq!(query.text, "nee");
        assert_eq!(hit, None);
    }

    // Commands.

    fn jump_blocks(world: &mut World) -> Vec<usize> {
        world
            .nav
            .take_jumps()
            .into_iter()
            .map(|position| position.block)
            .collect()
    }

    #[test]
    fn should_record_where_the_cursor_was_when_gg_g_and_sections_jump() {
        let mut world = World::new("# One\n\na\n\n# Two\n\nb\n\n# Three\n\nc\n", 600.0);
        world.press("j");
        assert!(jump_blocks(&mut world).is_empty(), "j is not a jump");
        world.press("shift+g");
        assert_eq!(jump_blocks(&mut world), vec![1]);
        world.keys(&["g", "g"]);
        assert_eq!(jump_blocks(&mut world), vec![5]);
        world.press("}");
        assert_eq!(jump_blocks(&mut world), vec![0]);
        world.press("{");
        assert_eq!(jump_blocks(&mut world).len(), 1);
    }

    #[test]
    fn should_record_a_jump_when_a_search_lands_elsewhere_but_not_for_j_k_or_scrolling() {
        let mut world = World::new(&paragraphs(40), 300.0);
        world.keys(&["j", "k", "ctrl+d", "ctrl+u"]);
        assert!(jump_blocks(&mut world).is_empty());
        let before = world.nav.position(&world.layout, world.scroll).block;
        world.press("/");
        world.typed("paragraph 30");
        world.press("enter");
        assert_eq!(jump_blocks(&mut world), vec![before]);
        world.press("n");
        let after_n = jump_blocks(&mut world);
        assert!(after_n.len() <= 1, "{after_n:?}");
    }

    #[test]
    fn should_not_record_a_jump_when_gg_is_already_at_the_top() {
        let mut world = World::new("a\n\nb\n", 600.0);
        world.keys(&["g", "g"]);
        assert!(jump_blocks(&mut world).is_empty());
    }

    #[test]
    fn should_show_the_argument_position_on_the_right_of_the_status_bar() {
        let mut world = World::new("alpha\n\nbeta\n", 600.0);
        assert_eq!(world.nav.status_view(world.now).right, "");
        world.nav.set_arg_position(Some((2, 5)));
        assert_eq!(world.nav.status_view(world.now).right, "[2/5]");
        world.press("/");
        world.typed("beta");
        world.press("enter");
        assert!(world.nav.status_view(world.now).right.ends_with("  [2/5]"));
        world.nav.set_arg_position(None);
        assert!(!world.nav.status_view(world.now).right.contains("[2/5]"));
    }

    #[test]
    fn should_ask_the_window_to_walk_the_jumplist_on_ctrl_o_and_ctrl_i() {
        let mut world = World::new("a\n", 600.0);
        let jump = |steps| vec![Request::Buffer(BufferCommand::Jump(steps))];
        assert_eq!(world.press("ctrl+o").requests, jump(-1));
        assert_eq!(world.press("ctrl+i").requests, jump(1));
        world.press("3");
        assert_eq!(world.press("ctrl+o").requests, jump(-3));
        assert!(world.press("tab").requests.is_empty(), "tab is not ctrl+i");
    }

    #[test]
    fn should_restore_the_cursor_to_a_recorded_block() {
        let mut world = World::new(&paragraphs(40), 300.0);
        world.press("shift+g");
        let restored = Position {
            block: 3,
            scroll: 0.0,
        };
        let mut env = Env {
            doc: &world.doc,
            layout: &mut world.layout,
            fonts: &mut world.fonts,
            scroll: &mut world.scroll,
            viewport: world.viewport,
        };
        world.nav.restore(&mut env, restored);
        assert_eq!(world.focused(), "paragraph 3");
        assert_eq!(world.scroll, 0.0);
    }

    #[test]
    fn should_ask_for_the_alternate_buffer_on_each_alternate_key_and_b_hash() {
        let alternate = vec![Request::Buffer(BufferCommand::Go(
            command::BufferTarget::Alternate,
        ))];
        for key in ["f6", "ctrl+^", "ctrl+6"] {
            let mut world = World::new("a\n", 600.0);
            assert_eq!(world.press(key).requests, alternate, "{key}");
        }
        let mut world = World::new("a\n", 600.0);
        world.press(":");
        world.typed("b#");
        assert_eq!(world.press("enter").requests, alternate);
    }

    #[test]
    fn should_ignore_the_alternate_key_while_the_command_line_is_open() {
        let mut world = World::new("a\n", 600.0);
        world.press(":");
        assert!(world.press("f6").requests.is_empty());
        assert_eq!(world.nav.state(), StateName::Command);
    }

    #[test]
    fn should_quit_the_window_when_running_q_with_nothing_unsaved() {
        let mut world = World::new("a\n", 600.0);
        world.press(":");
        assert_eq!(world.nav.state(), StateName::Command);
        world.typed("q");
        let outcome = world.press("enter");
        assert_eq!(
            outcome.requests,
            vec![Request::Buffer(BufferCommand::Quit {
                force: false,
                write: false
            })]
        );
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_refuse_q_but_not_q_bang_when_there_are_unsaved_changes() {
        let mut world = World::new("a\n", 600.0);
        world.actions.unsaved = true;
        world.press(":");
        world.typed("q");
        let outcome = world.press("enter");
        assert!(outcome.requests.is_empty(), "a refused :q asks for nothing");
        assert_eq!(world.message(), UNSAVED_REFUSAL);
        world.press(":");
        world.typed("q!");
        let outcome = world.press("enter");
        assert_eq!(
            outcome.requests,
            vec![Request::Buffer(BufferCommand::Quit {
                force: true,
                write: false
            })]
        );
    }

    #[test]
    fn should_ask_for_the_picker_when_running_open_and_recent() {
        let mut world = World::new("a\n", 600.0);
        world.press(":");
        world.typed("open");
        let outcome = world.press("enter");
        assert_eq!(outcome.requests, vec![Request::Pick(PickScope::All)]);
        world.press(":");
        world.typed("recent");
        let outcome = world.press("enter");
        assert_eq!(outcome.requests, vec![Request::Pick(PickScope::Recent)]);
    }

    #[test]
    fn should_quit_on_q_ctrl_q_and_ctrl_w_when_nothing_is_unsaved() {
        let mut world = World::new("a\n", 600.0);
        for key in ["q", "ctrl+q", "ctrl+w"] {
            let outcome = world.press(key);
            assert_eq!(
                outcome.requests,
                vec![Request::Buffer(BufferCommand::Quit {
                    force: false,
                    write: false
                })],
                "{key}"
            );
        }
    }

    #[test]
    fn should_search_backward_when_submitting_with_shift_enter() {
        let mut world = World::new("alpha\n\nbeta\n\nalpha again\n\nbeta end\n", 600.0);
        world.press("j");
        world.press("/");
        world.typed("alpha");
        world.press("shift+enter");
        assert_eq!(world.focused(), "alpha");
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_search_forward_when_submitting_with_enter() {
        let mut world = World::new("alpha\n\nbeta\n\nalpha again\n\nbeta end\n", 600.0);
        world.press("j");
        world.press("/");
        world.typed("alpha");
        world.press("enter");
        assert_eq!(world.focused(), "alpha again");
    }

    #[test]
    fn should_expose_the_box_text_instead_of_a_status_prompt_when_searching() {
        let mut world = World::new("a\n", 600.0);
        assert_eq!(world.nav.search_box(), None);
        world.press("/");
        world.typed("ab");
        assert_eq!(world.nav.search_box(), Some("ab"));
        assert_eq!(world.nav.status_view(world.now).prompt, None);
        world.press("escape");
        assert_eq!(world.nav.search_box(), None);
    }

    fn open_help(world: &mut World) {
        world.press(":");
        world.typed("help");
        world.press("enter");
    }

    #[test]
    fn should_open_and_close_the_key_reference_when_help_is_run_and_escape_is_pressed() {
        let mut world = World::new("a\n\nb\n", 600.0);
        open_help(&mut world);
        assert_eq!(world.nav.state(), StateName::Help);
        assert_eq!(world.nav.help_hint(), "Esc to close");
        let (rows, _) = world.nav.help_view().unwrap();
        assert!(rows.iter().any(|row| row.what == "This list"));
        world.press("escape");
        assert_eq!(world.nav.state(), StateName::Page);
        assert!(world.nav.help_view().is_none());
    }

    #[test]
    fn should_ask_for_the_responses_when_question_mark_is_pressed() {
        let mut world = World::new("a\n\nb\n", 600.0);
        assert_eq!(world.press("?").requests, vec![Request::Responses]);
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_keep_page_keys_out_of_the_page_when_the_key_reference_is_open() {
        let mut world = World::new("a\n\nb\n", 600.0);
        open_help(&mut world);
        let outcome = world.press("j");
        assert_eq!(world.focused(), "a");
        assert!(outcome.requests.is_empty());
        let outcome = world.press("q");
        assert!(
            outcome.requests.is_empty(),
            "q does not quit under the reference"
        );
    }

    #[test]
    fn should_show_a_remapped_key_in_the_reference_when_the_keymap_has_overrides() {
        let mut keys = BTreeMap::new();
        keys.insert("help".to_owned(), "f3".to_owned());
        let mut world = World::with_keys("a\n", 600.0, &keys);
        world.press("f3");
        let (rows, _) = world.nav.help_view().unwrap();
        let row = rows.iter().find(|row| row.what == "This list").unwrap();
        assert_eq!(row.keys, "F3");
        assert_eq!(world.nav.help_hint(), "F3 or Esc to close");
        world.press("f3");
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_ask_to_toggle_the_path_bar_when_its_remapped_key_is_pressed() {
        let mut keys = BTreeMap::new();
        keys.insert("toggle_path_bar".to_owned(), "f9".to_owned());
        let mut world = World::with_keys("a\n", 600.0, &keys);
        assert_eq!(world.press("f9").requests, vec![Request::TogglePathBar]);
        assert!(
            world.press("f8").requests.is_empty(),
            "the default key is replaced"
        );
    }

    #[test]
    fn should_list_the_path_bar_key_in_the_reference_when_the_help_opens() {
        let mut world = World::new("a\n", 600.0);
        open_help(&mut world);
        let (rows, _) = world.nav.help_view().unwrap();
        let row = rows
            .iter()
            .find(|row| row.what == "Path bar")
            .expect("a row for the path bar");
        assert_eq!(row.keys, "F8");
    }

    #[test]
    fn should_refuse_plain_q_ctrl_q_and_ctrl_w_when_there_are_unsaved_changes() {
        let mut world = World::new("a\n", 600.0);
        world.actions.unsaved = true;
        for key in ["q", "ctrl+q", "ctrl+w"] {
            let outcome = world.press(key);
            assert!(outcome.requests.is_empty(), "{key}");
            assert_eq!(world.message(), UNSAVED_REFUSAL);
        }
    }

    #[test]
    fn should_ask_the_window_to_quit_all_when_running_qa_and_qa_bang() {
        // Whether any buffer anywhere is unsaved is the app's call.
        let mut world = World::new("a\n", 600.0);
        world.actions.unsaved = true;
        for (line, force) in [("qa", false), ("qa!", true)] {
            world.press(":");
            world.typed(line);
            let outcome = world.press("enter");
            assert_eq!(
                outcome.requests,
                vec![Request::Buffer(BufferCommand::QuitAll { force })]
            );
        }
        for (line, command) in [
            ("wa", BufferCommand::WriteAll),
            ("wqa", BufferCommand::WriteQuitAll),
            ("xa", BufferCommand::WriteQuitAll),
        ] {
            world.press(":");
            world.typed(line);
            let outcome = world.press("enter");
            assert_eq!(outcome.requests, vec![Request::Buffer(command)], "{line}");
        }
    }

    #[test]
    fn should_say_there_is_nothing_to_save_when_no_editor_handles_w_and_close_on_wq() {
        let mut world = World::new("a\n", 600.0);
        world.press(":");
        world.typed("w");
        let outcome = world.press("enter");
        assert!(outcome.requests.is_empty());
        assert_eq!(world.message(), "nothing to save");
        world.press(":");
        world.typed("wq");
        let outcome = world.press("enter");
        assert_eq!(
            outcome.requests,
            vec![Request::Buffer(BufferCommand::Quit {
                force: false,
                write: true
            })]
        );
    }

    #[test]
    fn should_ask_to_quit_saving_this_page_on_wq_even_with_unsaved_changes() {
        // Closing saves the page, so `:wq` does not refuse.
        let mut world = World::new("a\n", 600.0);
        world.actions.unsaved = true;
        for line in ["wq", "x"] {
            world.press(":");
            world.typed(line);
            let outcome = world.press("enter");
            assert_eq!(
                outcome.requests,
                vec![Request::Buffer(BufferCommand::Quit {
                    force: false,
                    write: true
                })],
                "{line}"
            );
        }
    }

    #[test]
    fn should_ask_to_quit_with_force_on_wq_bang_and_x_bang() {
        let mut world = World::new("a\n", 600.0);
        for line in ["wq!", "x!"] {
            world.press(":");
            world.typed(line);
            let outcome = world.press("enter");
            assert_eq!(
                outcome.requests,
                vec![Request::Buffer(BufferCommand::Quit {
                    force: true,
                    write: true
                })],
                "{line}"
            );
        }
    }

    #[test]
    fn export_reports_success_or_failure_without_closing_the_window() {
        let mut world = World::new("a\n", 600.0);
        for result in [
            ActionResult::Done("Exported".into()),
            ActionResult::Failed("hook failed".into()),
        ] {
            world.actions.write_result = Some(result.clone());
            world.press(":");
            world.typed("export");
            let outcome = world.press("enter");
            assert!(outcome.requests.is_empty());
            assert_eq!(world.nav.state(), StateName::Page);
            let expected = match result {
                ActionResult::Done(s) | ActionResult::Failed(s) => s,
                _ => unreachable!(),
            };
            assert_eq!(world.message(), expected);
        }
    }

    #[test]
    fn should_ask_the_page_to_run_a_shell_command_when_the_line_starts_with_a_bang() {
        let mut world = World::new("a\n", 600.0);
        world.press(":");
        world.typed("!echo hi");
        let outcome = world.press("enter");
        assert_eq!(outcome.requests, vec![Request::Shell("echo hi".into())]);
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_complete_on_the_command_line_but_not_on_the_search_line() {
        let mut world = World::new("a\n", 600.0);
        world.press("/");
        world.typed("rece");
        world.press("tab");
        assert_eq!(world.nav.search_box(), Some("rece"));
        world.press("escape");
        world.press(":");
        world.typed("rece");
        world.press("ctrl+tab");
        assert_eq!(world.nav.command_box(), Some("rece"));
        world.press("tab");
        assert_eq!(world.nav.command_box(), Some("recent"));
        let outcome = world.press("enter");
        assert_eq!(outcome.requests, vec![Request::Pick(PickScope::Recent)]);
    }

    #[test]
    fn should_cycle_until_an_edit_and_close_on_escape() {
        let mut world = World::new("a\n", 600.0);
        world.press(":");
        world.typed("e");
        world.press("tab");
        assert_eq!(world.nav.command_box(), Some("edit"));
        assert!(world.nav.completion_popup().is_some());
        world.press("down");
        assert!(world.nav.completion_popup().is_some(), "not an edit");
        world.press("shift+tab");
        assert_eq!(world.nav.command_box(), Some("e"));
        world.press("shift+tab");
        assert_eq!(world.nav.command_box(), Some("export"));
        world.press("backspace");
        assert!(world.nav.completion_popup().is_none());
        world.press("tab");
        assert_eq!(world.nav.command_box(), Some("export"));
        world.press("ctrl+u");
        world.press("tab");
        assert!(world.nav.completion_popup().is_some());
        world.press("escape");
        assert_eq!(world.nav.state(), StateName::Page);
        world.press(":");
        assert!(world.nav.completion_popup().is_none());
        assert_eq!(world.nav.command_box(), Some(""));
    }

    #[test]
    fn should_paste_the_clipboard_into_the_command_line_when_pressing_ctrl_v() {
        for chord in ["ctrl+v", "ctrl+shift+v"] {
            let mut world = World::new("a\n", 600.0);
            world.paste.result = Some(Ok("echo hi\n".into()));
            world.press(":");
            world.typed("!");
            world.press(chord);
            assert_eq!(world.nav.command_box(), Some("!echo hi"), "{chord}");
            let outcome = world.press("enter");
            assert_eq!(outcome.requests, vec![Request::Shell("echo hi".into())]);
        }
    }

    #[test]
    fn should_join_pasted_lines_with_semicolons_when_the_prompt_is_a_command() {
        let mut world = World::new("a\n", 600.0);
        world.paste.result = Some(Ok("cd x\nmake\n".into()));
        world.press("!");
        world.press("ctrl+v");
        assert_eq!(world.nav.command_box(), Some("!cd x; make"));
    }

    #[test]
    fn should_paste_into_search_with_spaces_when_the_search_prompt_is_open() {
        let mut world = World::new("a\n", 600.0);
        world.paste.result = Some(Ok("two\nwords".into()));
        world.press("/");
        world.press("ctrl+v");
        assert_eq!(world.nav.search_box(), Some("two words"));
    }

    #[test]
    fn should_keep_the_line_and_report_when_the_paste_fails() {
        let mut world = World::new("a\n", 600.0);
        world.paste.result = Some(Err("wl-paste: No selection\nmore".into()));
        world.press("!");
        world.typed("ls");
        world.press("ctrl+v");
        assert_eq!(world.nav.command_box(), Some("!ls"));
        assert_eq!(world.nav.state(), StateName::Command);
        assert_eq!(world.message(), "Paste failed: wl-paste: No selection");
    }

    #[test]
    fn should_not_read_the_clipboard_when_ctrl_v_is_pressed_outside_a_prompt() {
        let mut world = World::new("a\n", 600.0);
        world.paste.result = Some(Ok("boom".into()));
        world.press("ctrl+v");
        assert_eq!(world.paste.reads, 0);
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_stage_the_focused_bash_block_when_pressing_bang() {
        let mut world = World::new("intro\n\n```bash\ncargo test -p view\n```\n", 600.0);
        world.press("j");
        world.press("!");
        assert_eq!(world.nav.command_box(), Some("!cargo test -p view"));
        let outcome = world.press("enter");
        assert_eq!(
            outcome.requests,
            vec![Request::Shell("cargo test -p view".into())]
        );
    }

    #[test]
    fn should_open_a_bare_bang_when_the_focused_block_is_not_a_shell_command() {
        for markdown in [
            "```rust\nfn main() {}\n```\n",
            "just text\n",
            "```bash\n```\n",
        ] {
            let mut world = World::new(markdown, 600.0);
            world.press("!");
            assert_eq!(world.nav.command_box(), Some("!"), "{markdown:?}");
        }
    }

    #[test]
    fn should_let_the_staged_command_be_edited_before_running_when_pressing_bang() {
        let mut world = World::new("```sh\nls\n```\n", 600.0);
        world.press("!");
        world.typed(" -la");
        let outcome = world.press("enter");
        assert_eq!(outcome.requests, vec![Request::Shell("ls -la".into())]);
    }

    #[test]
    fn should_open_the_command_line_prefilled_when_pressing_bang() {
        let mut world = World::new("a\n", 600.0);
        world.press("!");
        assert_eq!(world.nav.state(), StateName::Command);
        assert_eq!(world.nav.command_box(), Some("!"));
        world.typed("echo hi");
        let outcome = world.press("enter");
        assert_eq!(outcome.requests, vec![Request::Shell("echo hi".into())]);
    }

    #[test]
    fn should_flash_the_command_when_it_is_unknown() {
        let mut world = World::new("a\n", 600.0);
        world.press(":");
        world.typed("frob");
        world.press("enter");
        assert_eq!(world.message(), "Not a command: :frob");
        world.press(":");
        world.press("enter");
        assert_eq!(world.nav.state(), StateName::Page);
    }

    fn run_line(world: &mut World, line: &str) {
        world.press(":");
        world.typed(line);
        world.press("enter");
    }

    #[test]
    fn should_recall_earlier_lines_when_pressing_up_on_the_command_line() {
        let mut world = World::new("a\n", 600.0);
        run_line(&mut world, "frob");
        run_line(&mut world, "zap");
        world.press(":");
        world.press("up");
        assert_eq!(world.nav.command_box(), Some("zap"));
        world.press("up");
        assert_eq!(world.nav.command_box(), Some("frob"));
        world.press("up");
        assert_eq!(world.nav.command_box(), Some("frob"));
        world.press("down");
        assert_eq!(world.nav.command_box(), Some("zap"));
        world.press("down");
        assert_eq!(world.nav.command_box(), Some(""));
        assert_eq!(world.nav.state(), StateName::Command);
    }

    #[test]
    fn should_recall_only_matching_lines_when_text_is_typed_before_up() {
        let mut world = World::new("a\n", 600.0);
        run_line(&mut world, "frob one");
        run_line(&mut world, "zap");
        run_line(&mut world, "frob two");
        world.press(":");
        world.typed("fr");
        world.press("up");
        assert_eq!(world.nav.command_box(), Some("frob two"));
        world.press("up");
        assert_eq!(world.nav.command_box(), Some("frob one"));
        world.press("down");
        world.press("down");
        assert_eq!(world.nav.command_box(), Some("fr"));
    }

    #[test]
    fn should_step_with_ctrl_p_and_ctrl_n_like_up_and_down() {
        let mut world = World::new("a\n", 600.0);
        run_line(&mut world, "frob");
        world.press(":");
        world.press("ctrl+p");
        assert_eq!(world.nav.command_box(), Some("frob"));
        world.press("ctrl+n");
        assert_eq!(world.nav.command_box(), Some(""));
    }

    #[test]
    fn should_run_a_recalled_line_and_keep_it_newest_when_pressing_enter() {
        let mut world = World::new("a\n", 600.0);
        run_line(&mut world, "!echo hi");
        run_line(&mut world, "frob");
        world.press(":");
        world.press("up");
        world.press("up");
        let outcome = world.press("enter");
        assert_eq!(outcome.requests, vec![Request::Shell("echo hi".into())]);
        assert_eq!(world.history.entries, vec!["frob", "!echo hi"]);
    }

    #[test]
    fn should_not_record_empty_lines_or_search_lines() {
        let mut world = World::new("needle\n", 600.0);
        world.press(":");
        world.press("enter");
        world.press("/");
        world.typed("needle");
        world.press("enter");
        assert!(world.history.entries.is_empty());
    }

    #[test]
    fn should_leave_the_search_line_alone_when_pressing_up() {
        let mut world = World::new("needle\n", 600.0);
        run_line(&mut world, "frob");
        world.press("/");
        world.typed("ne");
        world.press("up");
        assert_eq!(world.nav.state(), StateName::Search);
        world.press("escape");
        world.press(":");
        world.press("up");
        assert_eq!(world.nav.command_box(), Some("frob"));
    }

    #[test]
    fn should_match_the_edited_text_when_up_follows_an_edit() {
        let mut world = World::new("a\n", 600.0);
        run_line(&mut world, "zap");
        run_line(&mut world, "frob");
        world.press(":");
        world.press("up");
        assert_eq!(world.nav.command_box(), Some("frob"));
        world.press("ctrl+u");
        world.typed("z");
        world.press("up");
        assert_eq!(world.nav.command_box(), Some("zap"));
    }

    #[test]
    fn should_open_the_command_bar_off_the_status_bar_when_colon_is_pressed() {
        let mut world = World::new("a\n", 600.0);
        assert_eq!(world.nav.command_box(), None);
        world.press(":");
        assert_eq!(world.nav.command_box(), Some(""));
        assert_eq!(world.nav.status_view(world.now).prompt, None);
        world.typed(":wq");
        assert_eq!(world.nav.command_box(), Some(":wq"));
        world.press("escape");
        assert_eq!(world.nav.command_box(), None);
    }

    #[test]
    fn should_expire_flashes_after_the_configured_time() {
        let mut world = World::new("a\n", 600.0);
        world.press(":");
        world.typed("frob");
        world.press("enter");
        let shown = world.now;
        assert!(!world.nav.status_view(shown).message.is_empty());
        assert!(
            world
                .nav
                .status_view(shown + NavOptions::default().flash_ms + 1)
                .message
                .is_empty()
        );
    }

    // Feedback routing.

    #[test]
    fn should_hand_feedback_keys_to_the_page_actions_when_pressed() {
        let mut world = World::new("a\n", 600.0);
        world.keys(&["c", "x", "enter", "shift+s", "shift+q"]);
        assert_eq!(
            world.actions.picked,
            vec![
                FeedbackAction::OpenComment,
                FeedbackAction::DeleteComment,
                FeedbackAction::OpenReply,
                FeedbackAction::Review,
                FeedbackAction::FirstUnanswered,
            ]
        );
    }

    #[test]
    fn should_hand_undo_and_redo_keys_to_the_page_actions_when_pressed() {
        let mut world = World::new("a\n", 600.0);
        world.keys(&["u", "ctrl+z", "shift+u", "ctrl+r", "ctrl+shift+z"]);
        assert_eq!(
            world.actions.picked,
            vec![
                FeedbackAction::Undo,
                FeedbackAction::Undo,
                FeedbackAction::Redo,
                FeedbackAction::Redo,
                FeedbackAction::Redo,
            ]
        );
    }

    #[test]
    fn should_hand_the_insert_keys_to_the_page_actions_when_pressed() {
        let mut world = World::new("a\n", 600.0);
        world.keys(&["i", "shift+i", "shift+a"]);
        assert_eq!(
            world.actions.picked,
            vec![
                FeedbackAction::Edit(EditAt::Keep),
                FeedbackAction::Edit(EditAt::Start),
                FeedbackAction::Edit(EditAt::End),
            ]
        );
    }

    #[test]
    fn should_say_so_when_a_feedback_key_has_no_editor() {
        let mut world = World::new("a\n", 600.0);
        world.nav = Nav::new(&BTreeMap::new(), NavOptions::default()).unwrap();
        let mut none = NoActions;
        let input = KeyInput::named("c");
        let mut env = Env {
            doc: &world.doc,
            layout: &mut world.layout,
            fonts: &mut world.fonts,
            scroll: &mut world.scroll,
            viewport: 600.0,
        };
        let mut io = Io {
            actions: &mut none,
            clipboard: &mut world.clipboard,
            paste: &mut world.paste,
            history: &mut world.history,
        };
        world.nav.handle(&input, 5, &mut env, &mut io);
        assert!(world.nav.status_view(5).message.contains("not available"));
    }

    #[test]
    fn should_count_digits_unless_the_focused_stop_is_a_question() {
        let mut world = World::new(&paragraphs(10), 600.0);
        world.keys(&["3", "j"]);
        assert_eq!(world.focused(), "paragraph 3");
        world.actions.fields = true;
        world.press("2");
        assert_eq!(world.actions.picked, vec![FeedbackAction::PickOption(2)]);
        world.press("j");
        assert_eq!(world.focused(), "paragraph 4", "no count was started");
    }

    // Yank.

    #[test]
    fn should_yank_the_focused_block_when_pressing_yy() {
        let mut world = World::new("first\n\nsecond *x*\n", 600.0);
        world.press("j");
        let outcome = world.keys(&["y", "y"]);
        assert!(outcome.redraw);
        assert_eq!(world.clipboard.copied, vec!["second *x*\n"]);
        assert_eq!(world.message(), "Yanked 1 block");
    }

    #[test]
    fn should_yank_the_code_only_when_the_block_is_a_fence() {
        let mut world = World::new("```rs\nlet a = 1;\n```\n", 600.0);
        world.keys(&["y", "y"]);
        assert_eq!(world.clipboard.copied, vec!["let a = 1;\n"]);
        assert_eq!(world.message(), "Yanked code");
    }

    #[test]
    fn should_yank_a_run_of_blocks_when_giving_yj_a_count() {
        let mut world = World::new("one\n\ntwo\n\nthree\n\nfour\n", 600.0);
        world.keys(&["y", "2", "j"]);
        assert_eq!(world.clipboard.copied, vec!["one\n\ntwo\n\nthree\n"]);
        assert_eq!(world.message(), "Yanked 3 blocks");
        world.keys(&["shift+g", "y", "k"]);
        assert_eq!(world.clipboard.copied[1], "three\n\nfour\n");
        world.keys(&["g", "g", "j", "y", "shift+g"]);
        assert_eq!(world.clipboard.copied[2], "two\n\nthree\n\nfour\n");
    }

    #[test]
    fn should_yank_count_plus_one_blocks_when_a_count_comes_before_yk() {
        let mut world = World::new("one\n\ntwo\n\nthree\n\nfour\n", 600.0);
        world.keys(&["shift+g", "3", "y", "k"]);
        assert_eq!(
            world.clipboard.copied,
            vec!["one\n\ntwo\n\nthree\n\nfour\n"]
        );
        assert_eq!(world.message(), "Yanked 4 blocks");
    }

    #[test]
    fn should_yank_count_blocks_when_a_count_comes_before_yy() {
        let mut world = World::new("one\n\ntwo\n\nthree\n\nfour\n", 600.0);
        world.keys(&["3", "y", "y"]);
        assert_eq!(world.clipboard.copied, vec!["one\n\ntwo\n\nthree\n"]);
        world.keys(&["y", "3", "y"]);
        assert_eq!(world.clipboard.copied[1], "one\n\ntwo\n\nthree\n");
    }

    #[test]
    fn should_yank_the_section_when_pressing_yis_and_yas() {
        let mut world = World::new("# A\n\nalpha\n\n# B\n\nbeta\n", 600.0);
        world.keys(&["y", "a", "s"]);
        assert_eq!(world.clipboard.copied, vec!["# A\n\nalpha\n"]);
        world.keys(&["y", "i", "s"]);
        assert_eq!(world.clipboard.copied[1], "alpha\n");
        assert_eq!(world.message(), "Yanked section");
    }

    #[test]
    fn should_lead_the_copied_page_with_a_link_to_its_file_when_pressing_capital_y() {
        let mut world = World::new("# T\n\nbody\n", 600.0);
        world.actions.origin = Some("/notes/my plan.md".into());
        world.press("shift+y");
        assert_eq!(
            world.clipboard.copied,
            vec!["[/notes/my plan.md](file:///notes/my%20plan.md)\n\n# T\n\nbody\n"]
        );
        assert_eq!(world.message(), "Yanked page");
    }

    #[test]
    fn should_copy_the_same_text_as_capital_y_when_running_copy() {
        let mut world = World::new("# T\n\nbody\n", 600.0);
        world.actions.origin = Some("/notes/plan.md".into());
        world.press("shift+y");
        world.press(":");
        world.typed("copy");
        let outcome = world.press("enter");
        assert!(outcome.requests.is_empty());
        assert_eq!(world.clipboard.copied.len(), 2);
        assert_eq!(world.clipboard.copied[0], world.clipboard.copied[1]);
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_copy_the_feedback_when_pressing_capital_f_or_running_feedback() {
        let mut world = World::new("a\n", 600.0);
        world.actions.feedback_result = Some(ActionResult::Done("Feedback copied".into()));
        world.press("shift+f");
        assert_eq!(world.actions.feedback_copies, 1);
        assert_eq!(world.message(), "Feedback copied");
        world.press(":");
        world.typed("feedback");
        world.press("enter");
        assert_eq!(world.actions.feedback_copies, 2);
        assert!(
            world.clipboard.copied.is_empty(),
            "the page copies its own feedback"
        );
    }

    #[test]
    fn should_report_when_there_is_no_feedback_to_copy() {
        let mut world = World::new("a\n", 600.0);
        world.press("shift+f");
        assert_eq!(world.message(), "no feedback to copy");
    }

    #[test]
    fn should_yank_the_whole_page_when_pressing_capital_y() {
        let mut world = World::new("# T\n\nbody\n", 600.0);
        world.press("shift+y");
        assert_eq!(world.clipboard.copied, vec!["# T\n\nbody\n"]);
        assert_eq!(world.message(), "Yanked page");
    }

    #[test]
    fn should_yank_responses_in_document_order_with_every_yank_motion() {
        use crate::feedback::fields::{self, CommentEntry, DocIndex, Pending};
        let mut world = World::new("# Plan\n\nfirst\n\nsecond\n", 900.0);
        let mut pending = Pending::default();
        for (at, text) in [(1, "日本語 **first note**"), (2, "last note")] {
            let target = world.doc.blocks[at].src.clone();
            pending.set_comment(CommentEntry {
                key: fields::range_text(&target),
                target,
                text: text.into(),
                turn: String::new(),
                quote: String::new(),
                start_line: 1,
                end_line: 1,
            });
        }
        let index = DocIndex::from_blocks(&world.doc.blocks, &world.doc.source);
        world.doc.blocks =
            fields::overlay(&world.doc.blocks, &index, &pending, None, &world.doc.source).blocks;
        world.layout = lay_out(&world.doc, 900.0, &Theme::dark(), 1.0, &mut world.fonts);
        let expected = "# Plan\n\nfirst\n\n\n<!-- limpid comment\n日本語 **first note**\n-->\n\n\nsecond\n\n\n<!-- limpid comment\nlast note\n-->\n";
        for keys in [
            vec!["g", "g", "y", "G"],
            vec!["Y"],
            vec!["g", "g", "v", "G", "y"],
            vec!["g", "g", "y", "a", "s"],
        ] {
            world.keys(&keys);
            assert_eq!(world.clipboard.copied.last().unwrap(), expected, "{keys:?}");
        }
        world.keys(&["g", "g", "j", "y", "y"]);
        assert_eq!(world.clipboard.copied.last().unwrap(), "first\n");
        world.keys(&["j", "y", "y"]);
        assert_eq!(
            world.clipboard.copied.last().unwrap(),
            "日本語 **first note**\n"
        );
        world.keys(&["y", "G"]);
        let tail = world.clipboard.copied.last().unwrap();
        assert!(!tail.contains("# Plan") && !tail.contains("first\n"));
        assert!(tail.find("first note").unwrap() < tail.find("second").unwrap());
        assert!(tail.find("second").unwrap() < tail.find("last note").unwrap());
    }

    #[test]
    fn should_cancel_the_operator_when_the_motion_is_unknown() {
        let mut world = World::new("one\n\ntwo\n", 600.0);
        world.keys(&["y", "q"]);
        assert!(world.clipboard.copied.is_empty());
        world.press("j");
        assert_eq!(world.focused(), "two", "keys work normally again");
    }

    #[test]
    fn should_drop_the_operator_when_the_motion_comes_too_late() {
        let mut world = World::new("one\n\ntwo\n", 600.0);
        world.press("y");
        world.now += yank::OPERATOR_TIMEOUT_MS + 100;
        world.press("j");
        assert_eq!(world.focused(), "two", "j moved instead of yanking");
        assert!(world.clipboard.copied.is_empty());
    }

    #[test]
    fn should_select_and_yank_a_range_when_using_visual_mode() {
        let mut world = World::new("one\n\ntwo\n\nthree\n\nfour\n", 600.0);
        world.press("j");
        world.press("v");
        assert_eq!(world.nav.state(), StateName::Visual);
        world.keys(&["j", "j"]);
        let bands = world.nav.bands(&world.layout);
        let focus = bands.focus.unwrap();
        let selection = bands.selection.unwrap();
        assert!(selection.h > focus.h * 2.0);
        world.press("y");
        assert_eq!(world.clipboard.copied, vec!["two\n\nthree\n\nfour\n"]);
        assert_eq!(world.nav.state(), StateName::Page);
        assert_eq!(world.message(), "Yanked 3 blocks");
    }

    const NESTED_CODE: &str = "1. Sign in and open the tab.\n2. Edit each record and set it to:\n\n   ```\n   74.207.245.208\n   ```\n\n   Expect a host of `@`.\n3. Save each one.\n";

    #[test]
    fn should_step_through_code_in_an_item_when_pressing_j_and_k() {
        let mut world = World::new(NESTED_CODE, 600.0);
        let mut seen = Vec::new();
        for key in ["j", "j", "j", "k", "k", "k"] {
            world.press(key);
            let kind = world.nav.bands(&world.layout).focus_kind;
            let first = world.focused().lines().next().unwrap().to_owned();
            seen.push((first, kind));
        }
        let item = ("Edit each record and set it to:".to_owned(), StopKind::Text);
        let code = ("```".to_owned(), StopKind::Special);
        assert_eq!(
            seen,
            [
                item.clone(),
                code.clone(),
                ("Save each one.".to_owned(), StopKind::Text),
                code,
                item,
                ("Sign in and open the tab.".to_owned(), StopKind::Text),
            ]
        );
    }

    #[test]
    fn should_pass_an_item_that_is_only_code_when_pressing_j() {
        let mut world = World::new("- a\n- ```\n  x\n  ```\n- b\n", 600.0);
        world.keys(&["j", "j"]);
        assert_eq!(world.focused(), "b");
    }

    #[test]
    fn should_yank_the_item_or_only_its_code_when_code_is_nested() {
        let mut world = World::new(NESTED_CODE, 600.0);
        world.keys(&["j", "y", "y", "j", "y", "y"]);
        let item = "Edit each record and set it to:\n\n   ```\n   74.207.245.208\n   ```\n\n   Expect a host of `@`.\n";
        assert_eq!(world.clipboard.copied, [item, "74.207.245.208\n"]);
        assert_eq!(world.message(), "Yanked code");
    }

    #[test]
    fn should_yank_clean_code_when_it_is_deeply_nested_or_quoted() {
        for (source, moves) in [
            (
                "- a\n  - b\n    - c\n\n      ```\n      x\n        y\n      ```\n",
                3,
            ),
            ("> a\n>\n> ```\n> x\n>   y\n> ```\n>\n> b\n", 1),
            ("10. ```\n    x\n      y\n    ```\n", 0),
        ] {
            let mut world = World::new(source, 600.0);
            for _ in 0..moves {
                world.press("j");
            }
            world.keys(&["y", "y"]);
            assert_eq!(world.clipboard.copied, ["x\n  y\n"], "{source:?}");
        }
    }

    #[test]
    fn should_select_across_the_item_when_visual_mode_covers_nested_code() {
        let mut world = World::new(NESTED_CODE, 600.0);
        world.keys(&["j", "v", "j", "j"]);
        assert_eq!(world.nav.bands(&world.layout).outlined.len(), 1);
        world.press("y");
        let copied = &world.clipboard.copied[0];
        assert!(copied.starts_with("Edit each"), "{copied}");
        assert!(
            copied.contains("   ```\n   74.207.245.208\n   ```\n"),
            "{copied}"
        );
        assert!(copied.ends_with("Save each one.\n"), "{copied}");
    }

    #[test]
    fn should_focus_nested_code_when_a_search_match_is_in_it() {
        for (query, expected) in [
            ("74.207", "```"),
            ("Expect", "Edit each record and set it to:"),
        ] {
            let mut world = World::new(NESTED_CODE, 600.0);
            world.press("/");
            world.typed(query);
            world.press("enter");
            assert_eq!(world.focused().lines().next(), Some(expected));
        }
    }

    #[test]
    fn should_request_goto_file_for_the_focused_block_when_pressing_g_f() {
        let mut world = World::new("one\n\ntwo\n", 600.0);
        world.press("j");
        let src = world.nav.cursor().src.clone().unwrap();
        let out = world.keys(&["g", "f"]);
        assert_eq!(out.requests, vec![Request::GotoFile(src)]);
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_request_goto_file_for_the_selection_and_leave_visual_when_pressing_g_f() {
        let mut world = World::new("one\n\ntwo\n\nthree\n\nfour\n", 600.0);
        world.keys(&["j", "v", "j", "j"]);
        let expected = world.nav.selection_range(&world.layout).unwrap();
        let out = world.keys(&["g", "f"]);
        assert_eq!(out.requests, vec![Request::GotoFile(expected.clone())]);
        assert!(expected.len() > 5, "the range spans several blocks");
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_extend_the_selection_by_the_count_when_a_count_precedes_j_or_k() {
        let mut world = World::new("one\n\ntwo\n\nthree\n\nfour\n\nfive\n", 600.0);
        world.keys(&["v", "3", "j", "y"]);
        assert_eq!(
            world.clipboard.copied,
            vec!["one\n\ntwo\n\nthree\n\nfour\n"]
        );
        world.keys(&["shift+g", "v", "2", "k", "y"]);
        assert_eq!(world.clipboard.copied[1], "three\n\nfour\n\nfive\n");
        assert_eq!(world.message(), "Yanked 3 blocks");
    }

    #[test]
    fn should_yank_the_code_and_exit_when_visual_covers_one_code_block() {
        let mut world = World::new("```rs\nlet a = 1;\n```\n", 600.0);
        world.keys(&["v", "y"]);
        assert_eq!(world.clipboard.copied, vec!["let a = 1;\n"]);
        assert_eq!(world.message(), "Yanked code");
        assert_eq!(world.nav.state(), StateName::Page);
    }

    #[test]
    fn should_select_upwards_the_same_way_when_moving_before_the_anchor() {
        let mut world = World::new("one\n\ntwo\n\nthree\n", 600.0);
        world.keys(&["shift+g", "v", "k", "y"]);
        assert_eq!(world.clipboard.copied, vec!["two\n\nthree\n"]);
    }

    #[test]
    fn should_leave_visual_mode_when_pressing_escape_or_v_again() {
        let mut world = World::new("one\n\ntwo\n", 600.0);
        world.keys(&["v", "j"]);
        world.press("escape");
        assert_eq!(world.nav.state(), StateName::Page);
        assert!(world.nav.bands(&world.layout).selection.is_none());
        world.press("v");
        world.press("v");
        assert_eq!(world.nav.state(), StateName::Page);
        assert!(world.clipboard.copied.is_empty());
    }

    #[test]
    fn should_flash_the_failure_when_the_clipboard_command_fails() {
        let mut world = World::new("one\n", 600.0);
        world.clipboard.fail = true;
        world.keys(&["y", "y"]);
        assert_eq!(world.message(), "Yank failed: wl-copy: not found");
    }

    #[test]
    fn should_say_there_is_nothing_to_yank_when_the_document_is_empty() {
        let mut world = World::new("", 600.0);
        world.press("shift+y");
        assert_eq!(world.message(), "nothing to yank");
        world.keys(&["y", "y"]);
        assert_eq!(world.message(), "nothing to yank");
        assert!(world.clipboard.copied.is_empty());
    }

    // Code scrolling.

    #[test]
    fn should_scroll_the_focused_code_block_when_pressing_l_and_h() {
        let wide = "w".repeat(500);
        let mut world = World::new(&format!("```\n{wide}\n```\n"), 400.0);
        assert!(!world.press("h").redraw, "already at the left edge");
        assert!(world.press("l").redraw);
        assert!(world.press("h").redraw);
        for _ in 0..100 {
            world.press("l");
        }
        assert!(!world.press("l").redraw, "at the right edge");
    }

    /// Sideways offsets of every wide code block or table, in document order.
    fn offsets(blocks: &[crate::layout::LaidBlock], out: &mut Vec<f32>) {
        use crate::layout::Content;
        for block in blocks {
            match &block.content {
                Content::Code {
                    scroll_x,
                    overflow: true,
                    ..
                } => out.push(*scroll_x),
                Content::Table(table) if table.overflow => out.push(table.scroll_x),
                _ => offsets(block.children(), out),
            }
        }
    }

    impl World {
        fn offsets(&self) -> Vec<f32> {
            let mut out = Vec::new();
            offsets(&self.layout.blocks, &mut out);
            out
        }
    }

    #[test]
    fn should_scroll_code_nested_in_a_list_when_pressing_l() {
        let wide = "w".repeat(500);
        let mut world = World::new(&format!("- item\n\n  ```\n  {wide}\n  ```\n"), 400.0);
        assert_eq!(world.offsets().len(), 1, "the nested block overflows");
        world.press("l");
        assert!(world.offsets()[0] > 0.0);
    }

    #[test]
    fn should_scroll_code_nested_in_a_quote_when_pressing_l() {
        let wide = "w".repeat(500);
        let mut world = World::new(&format!("> ```\n> {wide}\n> ```\n"), 400.0);
        assert_eq!(world.offsets().len(), 1, "the nested block overflows");
        world.press("l");
        assert!(world.offsets()[0] > 0.0);
    }

    #[test]
    fn should_scroll_the_focused_code_block_when_pressing_right_and_left() {
        let wide = "w".repeat(500);
        let mut world = World::new(&format!("```\n{wide}\n```\n"), 400.0);
        world.press("right");
        assert!(world.offsets()[0] > 0.0);
        world.press("left");
        assert_eq!(world.offsets()[0], 0.0);
    }

    #[test]
    fn should_scroll_a_wide_table_when_pressing_l() {
        let wide = "w".repeat(500);
        let mut world = World::new(&format!("| a | b |\n|---|---|\n| {wide} | x |\n"), 400.0);
        assert_eq!(world.offsets().len(), 1, "the table overflows");
        world.press("l");
        assert!(world.offsets()[0] > 0.0);
    }

    #[test]
    fn should_reveal_a_match_past_the_right_edge_when_searching() {
        let line = format!("{}needle", "w".repeat(500));
        let mut world = World::new(&format!("```\n{line}\n```\n"), 400.0);
        world.press("/");
        world.typed("needle");
        world.press("enter");
        assert!(world.offsets()[0] > 0.0, "the match is hidden at offset 0");
    }

    #[test]
    fn should_not_scroll_anything_when_there_is_no_code_to_scroll() {
        let mut world = World::new("just text\n", 400.0);
        assert!(!world.press("l").redraw);
    }

    #[test]
    fn should_paint_nothing_for_bands_when_there_are_no_stops() {
        let mut world = World::new("---\n", 400.0);
        world.press("j");
        assert_eq!(world.nav.bands(&world.layout), Bands::default());
    }

    #[test]
    fn should_name_the_heading_for_the_teal_text_when_a_heading_is_focused() {
        let mut world = World::new("# Title\n\ntext\n", 600.0);
        world.press("k");
        let bands = world.nav.bands(&world.layout);
        assert_eq!(bands.focus_kind, StopKind::Heading);
        assert_eq!(bands.heading, Some(0..8));
        world.press("j");
        assert_eq!(world.nav.bands(&world.layout).heading, None);
    }

    #[test]
    fn should_leave_out_the_selection_band_when_visual_sits_on_a_lone_heading() {
        let mut world = World::new("# Title\n\ntext\n", 600.0);
        world.press("v");
        let bands = world.nav.bands(&world.layout);
        assert_eq!(bands.selection, None);
        assert!(bands.heading.is_some(), "the text still turns teal");
    }

    #[test]
    fn should_join_the_heading_to_the_band_when_visual_reaches_another_block() {
        let mut world = World::new("# Title\n\ntext\n", 600.0);
        world.keys(&["v", "j"]);
        let bands = world.nav.bands(&world.layout);
        let selection = bands.selection.unwrap();
        let heading = world.layout.blocks[0].rect;
        assert_eq!(selection.y, heading.y);
        assert!(selection.h > heading.h);
    }

    #[test]
    fn should_outline_the_question_when_visual_covers_it() {
        let mut world = World::new("text\n\n## Questions\n\n1. Which?\n   - A\n   - B\n", 600.0);
        world.keys(&["v", "j", "j"]);
        let bands = world.nav.bands(&world.layout);
        assert!(
            bands
                .outlined
                .iter()
                .any(|(kind, _)| *kind == StopKind::Question),
            "{:?}",
            bands.outlined
        );
    }

    #[test]
    fn should_ring_only_the_focused_question_when_visual_covers_several() {
        let mut world = World::new(
            "## Questions\n\n1. Which?\n   - A\n   - B\n2. Why?\n   - C\n   - D\n",
            600.0,
        );
        world.keys(&["j", "v", "j"]);
        let bands = world.nav.bands(&world.layout);
        let rings: Vec<_> = bands
            .outlined
            .iter()
            .filter(|(kind, _)| *kind == StopKind::Question)
            .collect();
        assert_eq!(rings.len(), 1, "{:?}", bands.outlined);
        assert_eq!(
            rings[0].1,
            bands.focus.unwrap(),
            "the ring is on the focused question"
        );
    }

    #[test]
    fn should_focus_the_next_heading_when_pressing_close_brace() {
        let mut world = World::new("# One\n\nalpha\n\n## Two\n\nbeta\n", 600.0);
        world.press("}");
        assert_eq!(world.focused(), "## Two");
    }

    #[test]
    fn should_report_the_state_in_the_status_view() {
        let mut world = World::new("a\n\nb\n", 400.0);
        assert_eq!(world.nav.status_view(0).state, StateName::Page);
        world.press("v");
        assert_eq!(world.nav.status_view(0).state, StateName::Visual);
        world.press("escape");
        world.press(":");
        assert_eq!(world.nav.status_view(0).state, StateName::Command);
        assert!(world.nav.in_prompt());
    }

    #[test]
    fn should_redo_the_search_when_the_document_changes() {
        let mut world = World::new("needle\n", 400.0);
        world.press("/");
        world.typed("needle");
        world.press("enter");
        assert_eq!(world.nav.search().len(), 1);
        let replaced = parse("needle\n\nneedle\n", DocMode::File, &Settings::default());
        world.nav.document_changed(&replaced);
        assert_eq!(world.nav.search().len(), 2);
        assert_eq!(world.nav.search().position(), None);
    }
}
