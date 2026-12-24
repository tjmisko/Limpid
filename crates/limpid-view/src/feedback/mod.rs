//! Feedback on a page: answering questions, commenting on blocks, writing
//! both in an embedded editor, saving them and sending them to the agent.
//!
//! [`Feedback`] is the state behind the Editor state of the key routing table.
//! The page asks it for the blocks to show ([`Feedback::overlay`]), gives it
//! keys while a box is open, and polls it for what the editor said. The key
//! table's feedback actions reach it through [`FeedbackHandle`], the
//! [`PageActions`] implementation of the page.

mod block_edit;
pub mod boxes;
pub mod fields;
mod history;
pub mod host;
pub mod native;
mod remote;
pub mod review;

use crate::{
    clipboard::{ReadWrite, SystemClipboard},
    editor::{BoxKind, EditorConfig, EditorEvent},
    layout::{LaidBlock, Layout},
    nav::{
        ActionResult, EditAt, FeedbackAction, PageActions,
        status::{Notice, NoticeTone},
    },
    paint::{Canvas, Rect},
    text::Fonts,
    theme::Theme,
    window::TICK_INTERVAL,
};
pub use boxes::{BoxGesture, NativePort};
use boxes::{BoxLimits, EditorSpawner, OpenBox};
use fields::{
    BoxPlan, BoxTarget, CommentEntry, DocIndex, FILE_KEY_PREFIX, Pending, QUOTE_CHARS, Synthetic,
    file_key, line_of, quote_of, range_text,
};
use history::History;
use host::{BeginError, EditorHost, OwnerId, SharedEditor};
use limpid_core::{
    doc::Block,
    paths::Paths,
    replies::{self, AgentReplies, CheckedDelivery, FeedbackPage, RemoteTarget},
    settings::{EditorMode, Settings},
};
use remote::{PUSH_WAIT, PushReply, PushRequest, request_push};
use review::Review;
use std::{
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    rc::Rc,
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};

/// How often a window polls for the sender's answer to a save.
const PUSH_POLL_PERIOD: Duration = Duration::from_millis(50);

/// How long typing in a box must stop before its draft is written.
const AUTOSAVE_DELAY: Duration = Duration::from_millis(500);

/// How long a local send waits for the agent's listener. It runs on a worker,
/// so the wait never blocks the window.
const SEND_WAIT: Duration = Duration::from_secs(10);

/// What a worker thread reports back to the window.
enum WorkerAnswer {
    /// The sender's answer to a save of a remote page; `submit` says whether
    /// the request also asked to submit.
    Push { submit: bool, reply: PushReply },
    /// The outcome of sending a local page's feedback to its agent session.
    Send(Result<CheckedDelivery, String>),
}

/// Saves and sends in flight on worker threads, and their answers.
struct Pushes {
    sender: Sender<WorkerAnswer>,
    receiver: Receiver<WorkerAnswer>,
    inflight: usize,
    /// A submission is on its way; a second `:wq` must not start another.
    submitting: bool,
    /// The agent session accepted the feedback: the page may close.
    close: bool,
}

/// How long a window with nothing to poll sleeps when no idle deadline runs.
const BYSTANDER_PERIOD: Duration = Duration::from_secs(1);

/// Settings of the feedback layer that are not part of the theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackOptions {
    pub limits: BoxLimits,
    /// Longest quote of a block in a comment, in characters.
    pub quote_chars: usize,
    /// The editor process is stopped after this long with no box open.
    pub idle: Duration,
}

impl FeedbackOptions {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            limits: BoxLimits::default(),
            quote_chars: QUOTE_CHARS,
            idle: Duration::from_secs(settings.editor.idle_seconds),
        }
    }
}

/// Where sends are logged: the user's data directory. Tests get none, so a
/// test that sends without [`Feedback::with_paths`] logs nothing.
fn delivery_log_paths() -> Paths {
    if cfg!(test) {
        return Paths::default();
    }
    crate::paths::paths()
}

/// The laid-out block at `src`, looked for inside list items too.
fn find_block<'a>(blocks: &'a [LaidBlock], src: &Range<usize>) -> Option<&'a LaidBlock> {
    blocks.iter().find_map(|block| {
        if &block.src == src {
            return Some(block);
        }
        find_block(block.children(), src)
    })
}

/// Text from an input method as nvim key notation: `<` is the only
/// character `nvim_input` reads as the start of a key name.
pub fn ime_keys(text: &str) -> String {
    text.replace('<', "<lt>")
}

fn is_undo(key: &winit::keyboard::Key, modifiers: winit::keyboard::ModifiersState) -> bool {
    modifiers.control_key()
        && !modifiers.shift_key()
        && matches!(key, winit::keyboard::Key::Character(text) if text.eq_ignore_ascii_case("z"))
}

fn is_redo(key: &winit::keyboard::Key, modifiers: winit::keyboard::ModifiersState) -> bool {
    modifiers.control_key()
        && modifiers.shift_key()
        && matches!(key, winit::keyboard::Key::Character(text) if text.eq_ignore_ascii_case("z"))
}

/// What a cursor stop is, as far as feedback goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopRef {
    Field(String),
    Reply(String),
    Comment(String),
    Box,
    Plain(Range<usize>),
}

/// Where the cursor should go after the page changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Focus {
    Box,
    Comment(String),
    Real(Range<usize>),
}

pub struct Feedback {
    options: FeedbackOptions,
    settings: Settings,
    feedback_page: FeedbackPage,
    title: String,
    file_backed: bool,
    index: DocIndex,
    source: String,
    pending: Pending,
    synthetic: HashMap<Range<usize>, Synthetic>,
    host: SharedEditor,
    owner: OwnerId,
    open: Option<OpenBox>,
    /// Columns and rows of the last grid the editor was sized to.
    grid_size: (u16, u16),
    /// The most rows a box may have in the window it was last painted in.
    viewport_rows: Option<u16>,
    review: Option<Review>,
    stale: bool,
    reload: bool,
    focus: Option<Focus>,
    flashes: Vec<String>,
    remote: Option<RemoteTarget>,
    pushes: Pushes,
    /// Where the delivery log is kept.
    paths: Paths,
    /// The last send reached no agent. The page stays open and says so until
    /// a later `:wq` gets through.
    delivery_failed: bool,
    /// The close under way sends the feedback. A plain close after a failed
    /// send keeps it on disk instead of trying again; `:wq` always sends.
    close_sends: bool,
    /// Failed source writes reopen the editor with this text after its queued
    /// quit event, so an error never throws away the user's wording.
    retry_block: Option<(String, String, bool)>,
    recorded_edits: usize,
    history: History,
    clipboard: Box<dyn ReadWrite>,
    // A close is under way; a second request must not send again.
    closing: bool,
    // The page may close now.
    closed: bool,
    // The open box must be written before the close can finish.
    saving_box: bool,
    // The native box's latest text, and when autosave should write it.
    draft: Option<String>,
    autosave: Option<Instant>,
}

impl Drop for Feedback {
    /// A window closed with its box open: the editor must not stay claimed.
    /// The process goes with the box (its float and buffer are abandoned, and
    /// a late event from it must not reach the next owner).
    fn drop(&mut self) {
        if self.open.is_none() {
            return;
        }
        if let Ok(mut host) = self.host.try_borrow_mut() {
            host.discard(self.owner);
        }
    }
}

impl Feedback {
    /// `page` names the page; with both `source` and `source_hash` set,
    /// feedback is written into the Markdown file, else into the page's
    /// sidecar.
    pub fn new(page: impl Into<FeedbackPage>, title: String, settings: &Settings) -> Self {
        let mut page = page.into();
        if let (Some(source), None) = (&page.source, &page.source_hash)
            && let Ok(bytes) = std::fs::read(source)
        {
            page.source_hash = Some(replies::source_hash(&bytes));
        }
        let file_backed = page.source.is_some() && page.source_hash.is_some();
        let mut flashes = Vec::new();
        let saved = match if file_backed {
            AgentReplies::load(&replies::sidecar_path(&page.path))
        } else {
            replies::read_annotations_file(&page.path)
        } {
            Ok(saved) => saved,
            Err(error) => {
                flashes.push(format!("could not read saved feedback: {error}"));
                AgentReplies::default()
            }
        };
        let recorded_edits = saved
            .edits
            .iter()
            .filter(|edit| edit.before != edit.after)
            .count();
        let pending = if file_backed {
            Pending::default()
        } else {
            Pending::from_saved(&saved)
        };
        let host = EditorHost::shared_default();
        let owner = host.borrow_mut().register();
        let remote = replies::remote_target(&page).ok().flatten();
        Self {
            options: FeedbackOptions::from_settings(settings),
            settings: settings.clone(),
            feedback_page: page,
            title,
            file_backed,
            index: DocIndex::default(),
            source: String::new(),
            pending,
            synthetic: HashMap::new(),
            host,
            owner,
            open: None,
            grid_size: (80, 6),
            viewport_rows: None,
            review: None,
            stale: false,
            reload: false,
            focus: None,
            flashes,
            remote,
            pushes: {
                let (sender, receiver) = mpsc::channel();
                Pushes {
                    sender,
                    receiver,
                    inflight: 0,
                    submitting: false,
                    close: false,
                }
            },
            paths: delivery_log_paths(),
            delivery_failed: false,
            close_sends: true,
            retry_block: None,
            recorded_edits,
            history: History::default(),
            clipboard: Box::new(SystemClipboard),
            closing: false,
            closed: false,
            saving_box: false,
            draft: None,
            autosave: None,
        }
    }

    /// A private editor host that starts editors with `spawner`.
    pub fn with_spawner(self, spawner: EditorSpawner) -> Self {
        self.with_host(EditorHost::shared(spawner))
    }

    /// Share the editor pool (one per view process) with the other windows.
    pub fn with_host(mut self, host: SharedEditor) -> Self {
        self.owner = host.borrow_mut().register();
        self.host = host;
        self
    }

    pub fn with_options(mut self, options: FeedbackOptions) -> Self {
        self.options = options;
        self
    }

    /// Keep the delivery log under `paths` rather than the user's own.
    pub fn with_paths(mut self, paths: Paths) -> Self {
        self.paths = paths;
        self
    }

    pub fn with_clipboard(mut self, clipboard: Box<dyn ReadWrite>) -> Self {
        self.clipboard = clipboard;
        self
    }

    pub fn options(&self) -> FeedbackOptions {
        self.options
    }

    pub fn feedback_page(&self) -> &FeedbackPage {
        &self.feedback_page
    }

    pub fn pending(&self) -> &Pending {
        &self.pending
    }

    pub fn is_file_backed(&self) -> bool {
        self.file_backed
    }

    pub fn has_edits(&self) -> bool {
        self.recorded_edits > 0
    }

    // ---- the document ----

    /// Remember the parsed blocks (before the overlay) and their source.
    pub fn index_document(&mut self, blocks: &[Block], source: &str) {
        self.index = DocIndex::from_blocks(blocks, source);
        self.source = source.to_owned();
    }

    /// `base` with the pending replies and comments and the open box spliced
    /// in. Remembers which added block is which.
    pub fn overlay(&mut self, base: &[Block]) -> Vec<Block> {
        let plan = self.open.as_ref().map(|open| &open.plan);
        let overlay = fields::overlay(base, &self.index, &self.pending, plan, &self.source);
        self.synthetic = overlay.synthetic;
        self.stale = false;
        overlay.blocks
    }

    /// The page must rebuild its blocks with [`Feedback::overlay`].
    pub fn take_stale(&mut self) -> bool {
        std::mem::take(&mut self.stale)
    }

    /// The Markdown file changed on disk (a save); read it again.
    pub fn take_reload(&mut self) -> bool {
        std::mem::take(&mut self.reload)
    }

    /// The title replies are subjected with.
    #[cfg(test)]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The document's title changed; replies name it in their subject.
    pub fn set_title(&mut self, title: String) {
        self.title = title;
    }

    /// The file was read again; keep the revision check in step with it.
    pub fn source_reloaded(&mut self, bytes: &[u8]) {
        if self.file_backed {
            self.feedback_page.source_hash = Some(replies::source_hash(bytes));
        }
    }

    pub fn take_focus(&mut self) -> Option<Focus> {
        self.focus.take()
    }

    /// What the status bar shows for as long as it holds: a local send
    /// waiting for the agent, or a send that reached no agent.
    pub fn notice(&self) -> Option<Notice> {
        if self.pushes.submitting && self.remote.is_none() {
            return Some(Notice {
                text: "sending…".into(),
                tone: NoticeTone::Busy,
            });
        }
        self.delivery_failed.then(|| Notice {
            text: "disconnected from agent session".into(),
            tone: NoticeTone::Error,
        })
    }

    /// Messages to show on the status line, oldest first.
    pub fn take_flashes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.flashes)
    }

    /// The source range of the stop `focus` names, in the current overlay.
    pub fn resolve_focus(&self, focus: &Focus) -> Option<Range<usize>> {
        match focus {
            Focus::Box => self.box_src(),
            Focus::Real(range) => Some(range.clone()),
            Focus::Comment(key) => {
                let synthetic = self.synthetic.iter().find_map(|(range, what)| {
                    (*what == Synthetic::Comment(key.clone())).then(|| range.clone())
                });
                synthetic.or_else(|| {
                    self.index
                        .notes
                        .iter()
                        .find(|note| file_key(&note.src) == *key)
                        .map(|note| note.src.clone())
                })
            }
        }
    }

    /// What the stop at `src` is.
    pub fn classify(&self, src: &Range<usize>) -> StopRef {
        if let Some(what) = self.synthetic.get(src) {
            return match what {
                Synthetic::Reply(id) => StopRef::Reply(id.clone()),
                Synthetic::Comment(key) => StopRef::Comment(key.clone()),
                Synthetic::Box => StopRef::Box,
            };
        }
        if let Some(field) = self.index.field_at(src) {
            return StopRef::Field(field.id.clone());
        }
        if self.index.saved_comment(src).is_some() {
            return StopRef::Comment(file_key(src));
        }
        StopRef::Plain(src.clone())
    }

    /// An identity for the stop at `src` that survives a rebuild of the
    /// overlay.
    pub fn identify(&self, src: &Range<usize>) -> Focus {
        match self.classify(src) {
            StopRef::Box => Focus::Box,
            StopRef::Comment(key) => Focus::Comment(key),
            _ => Focus::Real(src.clone()),
        }
    }

    // ---- the editor box ----

    pub fn box_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn open_box(&self) -> Option<&OpenBox> {
        self.open.as_ref()
    }

    /// The source range of the block that holds the editor box.
    pub fn box_src(&self) -> Option<Range<usize>> {
        self.synthetic
            .iter()
            .find_map(|(range, what)| (*what == Synthetic::Box).then(|| range.clone()))
    }

    /// Whether the window should call [`Feedback::tick`]: an editor is
    /// running or its idle timer is.
    pub fn wants_ticks(&self) -> bool {
        self.open.is_some() || self.host.borrow().has_editor() || self.pushes.inflight > 0
    }

    /// How long the window may sleep before the next [`Feedback::tick`]: the
    /// frame interval while this window's box is open, else the time until
    /// the idle timer stops the editor (a long sleep when there is none).
    pub fn tick_period(&self, now: Instant) -> Duration {
        if self.open.is_some() {
            return TICK_INTERVAL;
        }
        if self.closing || self.pushes.inflight > 0 {
            return PUSH_POLL_PERIOD;
        }
        let host = self.host.borrow();
        let Some(deadline) = host.idle_deadline(self.options.idle) else {
            return BYSTANDER_PERIOD;
        };
        deadline
            .saturating_duration_since(now)
            .max(Duration::from_millis(1))
    }

    /// The row limits, with the top set by the window's height once known.
    fn limits(&self) -> BoxLimits {
        let mut limits = self.options.limits;
        if let Some(rows) = self.viewport_rows {
            limits.max_rows = rows.max(1);
            limits.min_rows = limits.min_rows.min(limits.max_rows);
        }
        limits
    }

    fn editor_config(&self) -> EditorConfig {
        EditorConfig::from_settings(&self.settings.editor, self.grid_size.0, self.grid_size.1)
    }

    fn begin_box(&mut self, target: BoxTarget, text: &str, kind: BoxKind) -> ActionResult {
        if self.open.is_some() {
            return ActionResult::Nothing("editor open: :wq or :q!".into());
        }
        let config = self.editor_config();
        let begun = self
            .host
            .borrow_mut()
            .begin(self.owner, &config, text, kind);
        match begun {
            Ok(()) => {}
            Err(BeginError::Spawn(error)) => {
                return ActionResult::Failed(format!(
                    "{error} (set [editor] command to your nvim)"
                ));
            }
            Err(BeginError::Open(error)) => return ActionResult::Failed(error.to_string()),
        }
        let content_rows = text.split('\n').count().min(usize::from(u16::MAX)) as u16;
        let rows = self.limits().rows_for(content_rows);
        let mut open = OpenBox::new(BoxPlan { target, rows });
        open.content_rows = content_rows;
        open.show_mode = config.mode == EditorMode::Nvim;
        self.open = Some(open);
        self.stale = true;
        self.focus = Some(Focus::Box);
        ActionResult::Done(String::new())
    }

    /// Keys for the editor, in nvim notation. Returns at once; the editor's
    /// answer arrives through [`Feedback::tick`].
    pub fn input(&mut self, keys: &str) {
        if self.open.is_none() {
            return;
        }
        if keys == "<C-z>" {
            self.undo();
            return;
        }
        if keys == "<C-S-z>" {
            self.redo();
            return;
        }
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if keys.is_empty() {
            return;
        }
        // A message stays until the next key, as in nvim.
        if open.message.take().is_some() {
            self.stale = true;
            self.fit_box_to_content();
        }
        self.autosave = Some(Instant::now() + AUTOSAVE_DELAY);
        self.host.borrow_mut().input(self.owner, keys);
    }

    /// One key press, in winit terms, for the open box.
    pub fn input_key(
        &mut self,
        key: &winit::keyboard::Key,
        text: Option<&str>,
        modifiers: winit::keyboard::ModifiersState,
    ) {
        if self.open.is_none() {
            return;
        }
        if is_undo(key, modifiers) {
            self.undo();
            return;
        }
        if is_redo(key, modifiers) {
            self.redo();
            return;
        }
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if open.message.take().is_some() {
            self.stale = true;
            self.fit_box_to_content();
        }
        self.autosave = Some(Instant::now() + AUTOSAVE_DELAY);
        self.host
            .borrow_mut()
            .input_key(self.owner, key, text, modifiers);
    }

    pub fn pointer(&mut self, gesture: BoxGesture, row: u16, column: u16) -> bool {
        let Some(open) = self.open.as_mut() else {
            return false;
        };
        if open.message.take().is_some() {
            self.stale = true;
            self.fit_box_to_content();
        }
        self.host
            .borrow_mut()
            .pointer(self.owner, gesture, row, column);
        self.drain_editor(Instant::now())
    }

    /// Text committed by an input method: typed into the box literally.
    pub fn ime_commit(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if open.message.take().is_some() {
            self.stale = true;
            self.fit_box_to_content();
        }
        self.autosave = Some(Instant::now() + AUTOSAVE_DELAY);
        self.host.borrow_mut().input_text(self.owner, text);
    }

    /// The input method's uncommitted text, shown in the box's status line;
    /// `None` or empty clears it. Returns whether the display changed.
    pub fn ime_preedit(&mut self, text: Option<&str>) -> bool {
        let Some(open) = self.open.as_mut() else {
            return false;
        };
        let text = text.filter(|text| !text.is_empty()).map(str::to_owned);
        if open.preedit == text {
            return false;
        }
        open.preedit = text;
        true
    }

    /// `Ctrl-Shift-q`: close the box and throw its buffer away.
    pub fn force_close(&mut self) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        self.draft = None;
        self.autosave = None;
        let leaves = open.plan.clone();
        self.host
            .borrow_mut()
            .input(self.owner, "<C-\\><C-n>:q!<CR>");
        // Drop an abandoned buffer with its process so late RPC events can
        // never reach another box that reuses an idle editor.
        self.host.borrow_mut().discard(self.owner);
        self.finish_box(leaves);
        self.flashes.push("editor closed, buffer discarded".into());
    }

    fn finish_box(&mut self, plan: BoxPlan) {
        self.retry_block = None;
        self.open = None;
        self.host.borrow_mut().release(self.owner, Instant::now());
        self.stale = true;
        self.focus = Some(match &plan.target {
            BoxTarget::Reply { field } => self
                .index
                .field(field)
                .map(|field| Focus::Real(field.src.clone()))
                .unwrap_or(Focus::Box),
            BoxTarget::Comment { key, target } => {
                if self.pending.comments.contains_key(key) {
                    Focus::Comment(key.clone())
                } else {
                    Focus::Real(target.clone())
                }
            }
            BoxTarget::Block { target, .. } => Focus::Real(target.clone()),
        });
    }

    /// Handle what the editor reported. Returns whether anything did.
    fn drain_editor(&mut self, now: Instant) -> bool {
        let Some(polled) = self.host.borrow_mut().poll(self.owner) else {
            return false;
        };
        let crashed = self.open.is_some() && !polled.running;
        let handled = !polled.events.is_empty();
        for event in polled.events {
            self.handle_event(event, now);
        }
        if self
            .retry_block
            .as_ref()
            .is_some_and(|(_, _, closed)| *closed || crashed)
            && let Some((text, error, _)) = self.retry_block.take()
        {
            self.reopen_block(&text, &error);
            return true;
        }
        if crashed && let Some(open) = self.open.as_ref() {
            let plan = open.plan.clone();
            self.finish_box(plan);
            self.host.borrow_mut().discard(self.owner);
            self.flashes.push("the editor exited".into());
            if std::mem::take(&mut self.saving_box) {
                self.finish_close(true);
            }
            return true;
        }
        handled
    }

    fn handle_event(&mut self, event: EditorEvent, now: Instant) {
        match event {
            EditorEvent::Redraw => {}
            EditorEvent::Draft(text) => {
                if text.chars().last().is_some_and(char::is_whitespace) {
                    self.apply_buffer(&text);
                }
                self.draft = Some(text);
                let deadline = now + AUTOSAVE_DELAY;
                self.autosave = Some(self.autosave.map_or(deadline, |old| old.min(deadline)));
            }
            EditorEvent::ContentRows(rows) => {
                if let Some(open) = self.open.as_mut() {
                    open.content_rows = rows;
                }
                self.fit_box_to_content();
            }
            EditorEvent::Mode(mode) => {
                if let Some(open) = self.open.as_mut() {
                    open.mode = mode;
                }
            }
            EditorEvent::Save(text) => {
                let closing = self.saving_box;
                let from_draft = self.draft.as_deref() == Some(text.as_str());
                self.draft = None;
                self.autosave = None;
                self.apply_buffer(&text);
                if from_draft
                    && !closing
                    && self.pending.has_unsaved()
                    && let Err(error) = self.save_locally()
                {
                    self.flashes.push(format!("not saved: {error}"));
                }
                if closing {
                    self.saving_box = false;
                    if self.retry_block.is_some() {
                        self.closing = false;
                    } else {
                        self.finish_close(true);
                    }
                }
            }
            EditorEvent::Quit { discard } => {
                self.autosave = None;
                if let Some(text) = self.draft.take()
                    && !discard
                {
                    self.apply_buffer(&text);
                    if self.pending.has_unsaved()
                        && let Err(error) = self.save_locally()
                    {
                        self.flashes.push(format!("not saved: {error}"));
                    }
                }
                if let Some((_, _, closed)) = self.retry_block.as_mut() {
                    *closed = true;
                } else if let Some(open) = self.open.as_ref() {
                    let plan = open.plan.clone();
                    self.finish_box(plan);
                    if std::mem::take(&mut self.saving_box) {
                        self.finish_close(true);
                    }
                }
            }
            // Shown in the box's footer, not as a page flash.
            EditorEvent::Message(message) => {
                if let Some(open) = self.open.as_mut() {
                    open.message = Some(message);
                }
                self.fit_box_to_content();
            }
            EditorEvent::CmdlineShow(line) => {
                if let Some(open) = self.open.as_mut() {
                    open.cmdline = Some(line);
                }
                self.fit_box_to_content();
            }
            EditorEvent::CmdlineHide => {
                if let Some(open) = self.open.as_mut() {
                    open.cmdline = None;
                }
                self.fit_box_to_content();
            }
            EditorEvent::Error(message) => self.flashes.push(format!("editor: {message}")),
        }
    }

    /// Grow or shrink the box to the text in it.
    fn fit_box_to_content(&mut self) {
        let limits = self.limits();
        let Some(open) = self.open.as_mut() else {
            return;
        };
        // The footer takes a row of its own while it shows.
        let footer = u16::from(open.footer().is_some());
        let rows = limits.rows_for(open.content_rows.saturating_add(footer));
        if open.plan.rows != rows {
            open.plan.rows = rows;
            self.stale = true;
        }
    }

    /// The text of the buffer arrived (`:w`): it is the new reply or comment.
    fn apply_buffer(&mut self, text: &str) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        match open.plan.target.clone() {
            BoxTarget::Reply { field } => {
                let before = self.pending.clone();
                let has_saved = self.index.saved_reply(&field).is_some();
                self.pending.set_reply(&field, text, has_saved);
                let after = self.pending.clone();
                self.history.record_pending(before, after);
            }
            BoxTarget::Comment { key, target } => {
                let before = self.pending.clone();
                let turn = self
                    .pending
                    .comments
                    .get(&key)
                    .map(|entry| entry.turn.clone())
                    .unwrap_or_default();
                let quoted = self
                    .source
                    .get(target.clone())
                    .map(|slice| quote_of(slice, self.options.quote_chars))
                    .unwrap_or_default();
                let last = target.end.saturating_sub(1).max(target.start);
                self.pending.set_comment(CommentEntry {
                    key,
                    turn,
                    text: text.to_owned(),
                    quote: quoted,
                    start_line: line_of(&self.source, target.start),
                    end_line: line_of(&self.source, last),
                    target,
                });
                let after = self.pending.clone();
                self.history.record_pending(before, after);
            }
            BoxTarget::Block { target, source } => {
                if let Err(error) = self.save_block(target, &source, text) {
                    self.retry_block = Some((text.to_owned(), error, false));
                }
            }
        }
        self.stale = true;
    }

    /// Write the latest native draft locally when the autosave deadline
    /// passed. Returns whether anything was written.
    fn save_draft(&mut self, now: Instant) -> bool {
        if self.autosave.is_none_or(|deadline| deadline > now) {
            return false;
        }
        self.autosave = None;
        let Some(text) = self.draft.take() else {
            return false;
        };
        self.apply_buffer(&text);
        if !self.pending.has_unsaved() {
            return false;
        }
        if let Err(error) = self.save_locally() {
            self.flashes.push(format!("not saved: {error}"));
        }
        true
    }

    /// The window lost focus: write the open box's draft now.
    pub fn focus_lost(&mut self) {
        if self.open.is_none() {
            return;
        }
        self.autosave = None;
        self.drain_editor(Instant::now());
        let Some(text) = self.draft.take() else {
            return;
        };
        self.apply_buffer(&text);
        if self.pending.has_unsaved()
            && let Err(error) = self.save_locally()
        {
            self.flashes.push(format!("not saved: {error}"));
        }
    }

    /// Poll the editor and stop it when it has been idle long enough.
    /// Returns whether the page needs a repaint.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut handled = self.drain_editor(now);
        if !self.closing && !self.saving_box {
            handled |= self.save_draft(now);
        }
        let pushed = self.drain_pushes();
        self.host.borrow_mut().stop_if_idle(now, self.options.idle);
        handled || pushed || self.stale
    }

    /// Paint the open box over its placeholder block. `scroll` is the
    /// document offset of the window's top edge.
    pub fn paint_box(
        &mut self,
        canvas: &mut Canvas,
        layout: &Layout,
        scroll: f32,
        theme: &Theme,
        fonts: &mut Fonts,
    ) {
        if self.open.is_none() {
            return;
        }
        let max_rows = boxes::rows_in_viewport(canvas.height() as f32, theme, layout.scale());
        if self.viewport_rows != Some(max_rows) {
            self.viewport_rows = Some(max_rows);
            self.fit_box_to_content();
        }
        let (Some(open), Some(src)) = (self.open.as_ref(), self.box_src()) else {
            return;
        };
        let Some(block) = find_block(&layout.blocks, &src) else {
            return;
        };
        let outer = Rect::new(
            block.rect.x + layout.column_x,
            block.rect.y - scroll,
            block.rect.w,
            block.rect.h,
        );
        if outer.bottom() < 0.0 || outer.y > canvas.height() as f32 {
            return;
        }
        let scale = layout.scale();
        let size = boxes::grid_size(outer, theme, scale, fonts);
        self.grid_size = size;
        self.host.borrow_mut().resize(self.owner, size.0, size.1);
        let host = self.host.borrow();
        let Some(grid) = host.grid(self.owner) else {
            return;
        };
        boxes::paint(canvas, fonts, theme, scale, outer, grid, open);
    }

    // ---- the review overlay ----

    pub fn review(&self) -> Option<&Review> {
        self.review.as_ref()
    }

    pub fn review_mut(&mut self) -> Option<&mut Review> {
        self.review.as_mut()
    }

    pub fn close_review(&mut self) {
        self.review = None;
    }

    fn open_review(&mut self) -> ActionResult {
        let saved = match replies::saved_replies(&self.feedback_page) {
            Ok(saved) => saved,
            Err(error) => return ActionResult::Failed(format!("review: {error}")),
        };
        let merged = self.pending.merged_into(saved);
        if !merged.has_feedback() {
            return ActionResult::Nothing("no feedback yet".into());
        }
        match replies::compose_for_page(&self.feedback_page, &self.title, &merged) {
            Ok(message) => {
                self.review = Some(Review::new(message));
                ActionResult::Done(String::new())
            }
            Err(error) => ActionResult::Failed(format!("review: {error}")),
        }
    }

    // ---- saving and sending ----

    fn save(&mut self) -> Result<(), String> {
        self.save_locally()?;
        self.push_remote(false);
        Ok(())
    }

    fn save_locally(&mut self) -> Result<(), String> {
        let value = self.pending.to_value();
        let file_backed = replies::save_pending(&mut self.feedback_page, &value)
            .map_err(|error| error.to_string())?;
        self.pending.saved(file_backed);
        if file_backed {
            self.reload = true;
        }
        self.stale = true;
        let used = self
            .feedback_page
            .source
            .as_deref()
            .unwrap_or(&self.feedback_page.path);
        limpid_core::recent::touch_or_log(&crate::paths::paths(), used);
        Ok(())
    }

    /// The local copy is saved; ask the sender's launcher to push it to the
    /// remote page, and to submit it to the agent session when `submit`. The
    /// wait happens on a worker, never on the event loop. Returns whether a
    /// request was made.
    fn push_remote(&mut self, submit: bool) -> bool {
        let Some(link) = self.remote.clone() else {
            return false;
        };
        let Some(socket) = link.save_sock else {
            // A send reports this itself, with the page still open.
            if !submit {
                self.flashes
                    .push("Saved locally only: this page has no route to the remote".into());
            }
            return false;
        };
        let request = PushRequest {
            instance: link.instance,
            page_id: link.page_id,
            submit,
        };
        let sender = self.pushes.sender.clone();
        self.pushes.inflight += 1;
        self.pushes.submitting |= submit;
        std::thread::spawn(move || {
            let reply = request_push(&socket, &request, PUSH_WAIT);
            let _ = sender.send(WorkerAnswer::Push { submit, reply });
        });
        true
    }

    fn drain_pushes(&mut self) -> bool {
        let mut any = false;
        while let Ok(answer) = self.pushes.receiver.try_recv() {
            self.pushes.inflight = self.pushes.inflight.saturating_sub(1);
            any = true;
            match answer {
                WorkerAnswer::Push { submit, reply } => self.finish_push(submit, reply),
                WorkerAnswer::Send(checked) => self.finish_send(checked),
            }
        }
        any
    }

    fn finish_push(&mut self, submit: bool, reply: PushReply) {
        if submit {
            self.pushes.submitting = false;
            self.pushes.close |= reply.submitted();
            if reply.submitted()
                && let Err(error) = replies::record_delivered(&self.feedback_page)
            {
                self.flashes
                    .push(format!("could not record the delivery: {error}"));
            }
        }
        let line = if submit && reply.submission.is_none() {
            format!(
                "{}; not sent: the launcher did not report a submission",
                reply.describe()
            )
        } else {
            reply.describe()
        };
        self.flashes.push(line);
    }

    /// The worker's answer to a local send. A delivery closes the page; a
    /// send that reached no agent leaves it open, saying so until a later
    /// `:wq` gets through. The attempt is already in the delivery log.
    fn finish_send(&mut self, checked: Result<CheckedDelivery, String>) {
        self.pushes.submitting = false;
        let failure = match checked {
            Ok(CheckedDelivery::NoFeedback) => {
                self.flashes.push("no feedback to send".into());
                None
            }
            Ok(CheckedDelivery::Unchanged) => {
                self.flashes.push("Already sent".into());
                None
            }
            Ok(CheckedDelivery::Attempted(report)) if report.delivered() => {
                self.flashes.push("Sent".into());
                // Delivered, but the delivery could not be recorded.
                self.flashes.extend(report.error);
                None
            }
            Ok(CheckedDelivery::Attempted(report)) => Some(
                report
                    .error
                    .unwrap_or_else(|| "feedback was not delivered".into()),
            ),
            Err(error) => Some(error),
        };
        let Some(error) = failure else {
            self.delivery_failed = false;
            self.pushes.close = true;
            return;
        };
        self.delivery_failed = true;
        self.closing = false;
        self.flashes
            .push(format!("Not sent, kept on disk: {error}"));
    }

    /// Whether a save is still on its way to the remote.
    pub fn push_in_flight(&self) -> bool {
        self.pushes.inflight > 0
    }

    /// Whether the agent session accepted the feedback, so the page is done.
    pub fn take_close(&mut self) -> bool {
        std::mem::take(&mut self.pushes.close) || std::mem::take(&mut self.closed)
    }

    /// `:wq` on a page opened from another machine: the local copy is saved
    /// first, and then the launcher saves it on the sender and submits it to
    /// the page's own agent session. Nothing here reaches a local reply command,
    /// clipboard or listener. The page stays open until the session accepts.
    fn send_remote(&mut self) -> ActionResult {
        if self.pushes.submitting {
            return ActionResult::Pending("already sending to the remote session".into());
        }
        let feedback = match replies::has_feedback(&self.feedback_page) {
            Ok(feedback) => feedback,
            Err(error) => return ActionResult::Failed(error.to_string()),
        };
        if !feedback {
            return ActionResult::Nothing("no feedback to send".into());
        }
        match replies::feedback_changed(&self.feedback_page) {
            Ok(false) => return ActionResult::Done("Already sent".into()),
            Ok(true) => {}
            Err(error) => return ActionResult::Failed(error.to_string()),
        }
        if !self.push_remote(true) {
            return ActionResult::Failed(
                "not sent (saved locally): this page has no route to the remote".into(),
            );
        }
        ActionResult::Pending("Saved locally, sending to the remote session".into())
    }

    /// Send the saved feedback to the page's agent session on a worker,
    /// waiting up to [`SEND_WAIT`] for its listener. Nothing to send, or
    /// nothing new, answers at once. Otherwise `Pending`: the answer comes
    /// through [`Feedback::tick`], and the status bar says `sending…`.
    fn send(&mut self) -> ActionResult {
        if let Ok(false) = replies::has_feedback(&self.feedback_page) {
            return ActionResult::Nothing("no feedback to send".into());
        }
        if let Ok(false) = replies::feedback_changed(&self.feedback_page) {
            self.delivery_failed = false;
            return ActionResult::Done("Already sent".into());
        }
        // A read error is not answered here: the worker meets it again and
        // reports it as a send that reached no agent.
        let paths = self.paths.clone();
        let page = self.feedback_page.clone();
        let title = self.title.clone();
        let command = self.settings.reply.command.clone();
        let sender = self.pushes.sender.clone();
        self.pushes.inflight += 1;
        self.pushes.submitting = true;
        std::thread::spawn(move || {
            let checked =
                replies::deliver_changed_logged(&paths, &page, &title, &command, SEND_WAIT);
            let _ = sender.send(WorkerAnswer::Send(checked));
        });
        ActionResult::Pending(String::new())
    }

    // ---- the feedback actions of the key table ----

    fn saved_reply_text(&self, field: &str) -> String {
        self.index
            .saved_reply(field)
            .map(|note| note.text.trim().to_owned())
            .unwrap_or_default()
    }

    fn open_reply(&mut self, stop: Option<&Range<usize>>) -> ActionResult {
        let field = match stop.map(|stop| self.classify(stop)) {
            Some(StopRef::Field(id) | StopRef::Reply(id)) => id,
            Some(StopRef::Comment(_)) => return self.open_comment(stop),
            _ => return ActionResult::Nothing("no question here".into()),
        };
        let text = match self.pending.reply(&field) {
            Some(text) => text.to_owned(),
            None => self.saved_reply_text(&field),
        };
        self.begin_box(BoxTarget::Reply { field }, &text, BoxKind::Reply)
    }

    /// `i`, `I` and `A`: edit the question's reply, or comment on the block,
    /// with the cursor where `at` says.
    fn edit_at(&mut self, at: EditAt, stop: Option<&Range<usize>>) -> ActionResult {
        let on_question = matches!(
            stop.map(|stop| self.classify(stop)),
            Some(StopRef::Field(_) | StopRef::Reply(_))
        );
        let result = if on_question {
            self.open_reply(stop)
        } else {
            self.open_comment(stop)
        };
        if matches!(result, ActionResult::Done(_)) {
            match at {
                EditAt::Keep if on_question => {}
                EditAt::Keep | EditAt::Start => self.input("<C-\\><C-n>ggI"),
                EditAt::End => self.input("<C-\\><C-n>GA"),
            }
        }
        result
    }

    fn open_comment(&mut self, stop: Option<&Range<usize>>) -> ActionResult {
        let Some(stop) = stop else {
            return ActionResult::Nothing("no block here".into());
        };
        let (key, target, text) = match self.classify(stop) {
            StopRef::Box => return ActionResult::Nothing("editor open: :wq or :q!".into()),
            StopRef::Comment(key) => {
                let note = self
                    .index
                    .notes
                    .iter()
                    .find(|note| file_key(&note.src) == key);
                let entry = self.pending.comments.get(&key);
                let target = entry
                    .map(|entry| entry.target.clone())
                    .or_else(|| note.map(|note| note.target.clone()));
                let text = entry
                    .map(|entry| entry.text.clone())
                    .or_else(|| note.map(|note| note.text.trim().to_owned()))
                    .unwrap_or_default();
                match target {
                    Some(target) => (key, target, text),
                    None => return ActionResult::Nothing("no block here".into()),
                }
            }
            StopRef::Field(_) | StopRef::Reply(_) => return self.open_reply(Some(stop)),
            StopRef::Plain(_) => self.comment_on(stop.clone()),
        };
        self.begin_box(BoxTarget::Comment { key, target }, &text, BoxKind::Comment)
    }

    fn open_comment_above(&mut self, stop: Option<&Range<usize>>) -> ActionResult {
        let Some(stop) = stop else {
            return ActionResult::Nothing("no block here".into());
        };
        let target = match self.classify(stop) {
            StopRef::Box => return ActionResult::Nothing("editor open: :wq or :q!".into()),
            StopRef::Field(_) | StopRef::Reply(_) => return self.open_reply(Some(stop)),
            StopRef::Comment(key) => {
                let target = self
                    .pending
                    .comments
                    .get(&key)
                    .map(|entry| entry.target.clone())
                    .or_else(|| {
                        self.index
                            .notes
                            .iter()
                            .find(|note| file_key(&note.src) == key)
                            .map(|note| note.target.clone())
                    });
                match target {
                    Some(target) => target,
                    None => return ActionResult::Nothing("no block here".into()),
                }
            }
            StopRef::Plain(target) => target,
        };
        let (key, target, text) = self.comment_on(self.block_above(target));
        self.begin_box(BoxTarget::Comment { key, target }, &text, BoxKind::Comment)
    }

    /// The block before `target`, where a comment sits to show above it.
    fn block_above(&self, target: Range<usize>) -> Range<usize> {
        self.index
            .block_containing(&target)
            .and_then(|at| at.checked_sub(1))
            .and_then(|at| self.index.blocks.get(at).cloned())
            .unwrap_or(target)
    }

    /// The key, target and starting text for a comment on the block at `range`.
    fn comment_on(&self, range: Range<usize>) -> (String, Range<usize>, String) {
        let key = range_text(&range);
        let text = self
            .pending
            .comments
            .get(&key)
            .map(|entry| entry.text.clone())
            .unwrap_or_default();
        (key, range, text)
    }

    fn cut(&mut self, stop: Option<&Range<usize>>) -> ActionResult {
        let Some(stop) = stop else {
            return ActionResult::Nothing("no comment here".into());
        };
        match self.classify(stop) {
            StopRef::Comment(key) => {
                let text = self
                    .pending
                    .comments
                    .get(&key)
                    .map(|entry| entry.text.clone())
                    .or_else(|| {
                        self.index
                            .notes
                            .iter()
                            .find(|note| file_key(&note.src) == key)
                            .map(|note| note.text.clone())
                    });
                let target = self
                    .pending
                    .comments
                    .get(&key)
                    .map(|entry| entry.target.clone())
                    .or_else(|| {
                        self.index
                            .notes
                            .iter()
                            .find(|note| file_key(&note.src) == key)
                            .map(|note| note.target.clone())
                    });
                let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
                    return ActionResult::Nothing("no comment here".into());
                };
                if let Err(error) = self.clipboard.copy(&text) {
                    return ActionResult::Failed(format!("not cut: {error}"));
                }
                let before = self.pending.clone();
                self.pending.remove_comment(&key);
                let after = self.pending.clone();
                self.history.record_pending(before, after);
                self.stale = true;
                if let Some(target) = target {
                    self.focus = Some(Focus::Real(target));
                }
                ActionResult::Done("Comment cut".into())
            }
            StopRef::Reply(id) => {
                let text = self
                    .pending
                    .reply(&id)
                    .map(str::to_owned)
                    .unwrap_or_else(|| self.saved_reply_text(&id));
                if text.trim().is_empty() {
                    return ActionResult::Nothing("no reply here".into());
                }
                if let Err(error) = self.clipboard.copy(&text) {
                    return ActionResult::Failed(format!("not cut: {error}"));
                }
                let before = self.pending.clone();
                let has_saved = self.index.saved_reply(&id).is_some();
                if has_saved {
                    self.pending.set_reply(&id, "", true);
                } else {
                    self.pending.remove_reply(&id);
                }
                let after = self.pending.clone();
                self.history.record_pending(before, after);
                self.stale = true;
                if let Some(src) = self.index.field(&id).map(|field| field.src.clone()) {
                    self.focus = Some(Focus::Real(src));
                }
                ActionResult::Done("Reply cut".into())
            }
            _ => ActionResult::Nothing("no comment here".into()),
        }
    }

    fn paste(&mut self, stop: Option<&Range<usize>>, above: bool) -> ActionResult {
        let Some(stop) = stop else {
            return ActionResult::Nothing("no block here".into());
        };
        let text = match self.clipboard.paste() {
            Ok(text) if !text.trim().is_empty() => text,
            Ok(_) => return ActionResult::Nothing("clipboard is empty".into()),
            Err(error) => return ActionResult::Failed(format!("not pasted: {error}")),
        };
        match self.classify(stop) {
            StopRef::Box => ActionResult::Nothing("editor open: :wq or :q!".into()),
            StopRef::Field(id) | StopRef::Reply(id) => self.paste_reply(&id, &text),
            StopRef::Comment(key) => {
                let target = self
                    .pending
                    .comments
                    .get(&key)
                    .map(|entry| entry.target.clone())
                    .or_else(|| {
                        self.index
                            .notes
                            .iter()
                            .find(|note| file_key(&note.src) == key)
                            .map(|note| note.target.clone())
                    });
                match target {
                    Some(target) => self.paste_comment(target, &text, above),
                    None => ActionResult::Nothing("no block here".into()),
                }
            }
            StopRef::Plain(target) => self.paste_comment(target, &text, above),
        }
    }

    fn paste_reply(&mut self, id: &str, text: &str) -> ActionResult {
        let before = self.pending.clone();
        let has_saved = self.index.saved_reply(id).is_some();
        self.pending.set_reply(id, text, has_saved);
        let after = self.pending.clone();
        self.history.record_pending(before, after);
        self.stale = true;
        if let Some(src) = self.index.field(id).map(|field| field.src.clone()) {
            self.focus = Some(Focus::Real(src));
        }
        ActionResult::Done(format!("{id}: pasted"))
    }

    fn paste_comment(&mut self, target: Range<usize>, text: &str, above: bool) -> ActionResult {
        let target = if above {
            self.block_above(target)
        } else {
            target
        };
        let key = range_text(&target);
        let last = target.end.saturating_sub(1).max(target.start);
        let quote = self
            .source
            .get(target.clone())
            .map(|slice| quote_of(slice, self.options.quote_chars))
            .unwrap_or_default();
        let entry = CommentEntry {
            key: key.clone(),
            turn: self
                .pending
                .comments
                .get(&key)
                .map(|entry| entry.turn.clone())
                .unwrap_or_default(),
            text: text.to_owned(),
            quote,
            start_line: line_of(&self.source, target.start),
            end_line: line_of(&self.source, last),
            target,
        };
        let before = self.pending.clone();
        self.pending.set_comment(entry);
        let after = self.pending.clone();
        self.history.record_pending(before, after);
        self.stale = true;
        self.focus = Some(Focus::Comment(key));
        ActionResult::Done("Comment pasted".into())
    }

    fn pick_option(&mut self, number: u8, stop: Option<&Range<usize>>) -> ActionResult {
        let Some(StopRef::Field(id)) = stop.map(|stop| self.classify(stop)) else {
            return ActionResult::Nothing("no question here".into());
        };
        let Some(field) = self.index.field(&id) else {
            return ActionResult::Nothing("no question here".into());
        };
        let Some(option) = usize::from(number)
            .checked_sub(1)
            .and_then(|at| field.options.get(at))
            .cloned()
        else {
            return ActionResult::Nothing(format!("{id} has no option {number}"));
        };
        let src = field.src.clone();
        let before = self.pending.clone();
        let has_saved = self.index.saved_reply(&id).is_some();
        self.pending.set_reply(&id, &option, has_saved);
        let after = self.pending.clone();
        self.history.record_pending(before, after);
        self.stale = true;
        self.focus = Some(Focus::Real(src));
        ActionResult::Done(format!("{id}: {option}"))
    }

    fn first_unanswered(&mut self) -> ActionResult {
        let answered = |field: &fields::FieldInfo| {
            let pending = self.pending.reply(&field.id);
            let text = match pending {
                Some(text) => text.to_owned(),
                None => self.saved_reply_text(&field.id),
            };
            !text.trim().is_empty()
        };
        let unanswered: Vec<&fields::FieldInfo> = self
            .index
            .fields
            .iter()
            .filter(|field| !answered(field))
            .collect();
        let Some(first) = unanswered.first() else {
            return ActionResult::Nothing("all questions answered".into());
        };
        let message = format!("{} unanswered, first {}", unanswered.len(), first.id);
        self.focus = Some(Focus::Real(first.src.clone()));
        ActionResult::Done(message)
    }

    /// Whether `1`-`9` pick an option on the stop at `stop`.
    pub fn digit_picks(&self, stop: &Range<usize>) -> bool {
        match self.classify(stop) {
            StopRef::Field(id) => self
                .index
                .field(&id)
                .is_some_and(|field| !field.options.is_empty()),
            _ => false,
        }
    }

    pub fn export(&mut self) -> ActionResult {
        if self.open.is_some() {
            return ActionResult::Failed("close the editor with :wq before exporting".into());
        }
        if self.pending.has_unsaved()
            && let Err(error) = self.save()
        {
            return ActionResult::Failed(format!("not saved: {error}"));
        }
        match replies::export_feedback(
            &self.feedback_page,
            &self.title,
            &self.settings.feedback.export_hook,
        ) {
            Ok(path) => ActionResult::Done(format!("Exported to {}", path.display())),
            Err(error) => ActionResult::Failed(error.to_string()),
        }
    }

    /// Save, then put the saved feedback, led by a link to the original
    /// file, on the system clipboard.
    pub fn copy_feedback(&mut self) -> ActionResult {
        if self.open.is_some() {
            return ActionResult::Failed("close the editor with :wq before copying".into());
        }
        if self.pending.has_unsaved()
            && let Err(error) = self.save()
        {
            return ActionResult::Failed(format!("not saved: {error}"));
        }
        let text = match replies::copy_feedback_text(&self.feedback_page, &self.title) {
            Ok(text) => text,
            Err(error) => return ActionResult::Failed(error.to_string()),
        };
        if let Err(error) = self.clipboard.copy(&text) {
            return ActionResult::Failed(format!("not copied: {error}"));
        }
        ActionResult::Done("Feedback copied".into())
    }

    pub fn write(&mut self) -> ActionResult {
        if !self.pending.has_unsaved() {
            if self.has_edits() {
                return if self.push_remote(false) {
                    ActionResult::Done("Edits saved locally, saving to the remote".into())
                } else {
                    ActionResult::Done("Edits saved".into())
                };
            }
            return ActionResult::Nothing("nothing to save".into());
        }
        match self.save() {
            Ok(()) if self.pushes.inflight > 0 => {
                ActionResult::Done("Saved locally, saving to the remote".into())
            }
            Ok(()) => ActionResult::Done("Saved".into()),
            Err(error) => ActionResult::Failed(format!("not saved: {error}")),
        }
    }

    // Save what is pending locally, then send it, unless the last send
    // reached no agent: then the feedback stays on disk and the page closes.
    // An open box is written first; `Pending` means the page closes itself
    // when that (or the send) is done.
    pub fn close(&mut self) -> ActionResult {
        self.begin_close(!self.delivery_failed)
    }

    fn begin_close(&mut self, send: bool) -> ActionResult {
        if self.closed {
            return ActionResult::Done(String::new());
        }
        if self.closing {
            let message = match (self.pushes.submitting, self.remote.is_some()) {
                (true, true) => "already sending to the remote session",
                (true, false) => "already sending",
                (false, _) => "already closing",
            };
            return ActionResult::Pending(message.into());
        }
        self.closing = true;
        self.close_sends = send;
        if self.open.is_some() {
            self.saving_box = true;
            self.host.borrow_mut().save(self.owner);
            return ActionResult::Pending("Saving the open box".into());
        }
        self.finish_close(false)
    }

    // `notify` is true when no caller waits for the answer (the box was
    // written first), so the page closes when it checks `take_close`.
    fn finish_close(&mut self, notify: bool) -> ActionResult {
        let result = if self.remote.is_some() {
            if self.pending.has_unsaved()
                && let Err(error) = self.save_locally()
            {
                self.closing = false;
                return ActionResult::Failed(format!("not saved: {error}"));
            }
            self.send_remote()
        } else {
            if self.pending.has_unsaved()
                && let Err(error) = self.save()
            {
                self.closing = false;
                return ActionResult::Failed(format!("not saved: {error}"));
            }
            if self.close_sends {
                self.send()
            } else {
                ActionResult::Done("Not sent, kept on disk".into())
            }
        };
        match &result {
            ActionResult::Done(_) | ActionResult::Nothing(_) if notify => self.closed = true,
            ActionResult::Failed(_) => self.closing = false,
            _ => {}
        }
        result
    }

    /// `:wq`: save and send, trying again after a send that failed.
    pub fn write_and_send(&mut self) -> ActionResult {
        self.begin_close(true)
    }

    pub fn has_unsaved(&self) -> bool {
        self.pending.has_unsaved() || self.open.is_some()
    }

    /// Where question `id` sits in the source, for tests outside this module.
    #[cfg(all(test, unix))]
    pub(crate) fn field_src(&self, id: &str) -> Option<Range<usize>> {
        self.index.field(id).map(|field| field.src.clone())
    }

    /// `:q!` and `:bd!`: close the open box and drop the edits that are not
    /// saved. Saved feedback, and drafts autosave already wrote, stay on
    /// disk. Returns whether anything was dropped.
    pub fn discard_unsaved(&mut self) -> bool {
        let had = self.has_unsaved();
        if self.open.is_some() {
            self.force_close();
        }
        if self.pending.has_unsaved() {
            self.pending = if self.file_backed {
                Pending::default()
            } else {
                replies::read_annotations_file(&self.feedback_page.path)
                    .map(|saved| Pending::from_saved(&saved))
                    .unwrap_or_default()
            };
            self.stale = true;
        }
        had
    }

    pub fn act(&mut self, action: FeedbackAction, stop: Option<&Range<usize>>) -> ActionResult {
        match action {
            FeedbackAction::PickOption(number) => self.pick_option(number, stop),
            FeedbackAction::OpenReply => self.open_reply(stop),
            FeedbackAction::OpenComment => self.open_comment(stop),
            FeedbackAction::OpenCommentAbove => self.open_comment_above(stop),
            FeedbackAction::EditBlock => self.open_block(stop),
            FeedbackAction::Edit(at) => self.edit_at(at, stop),
            FeedbackAction::DeleteComment | FeedbackAction::DeleteLine => self.cut(stop),
            FeedbackAction::PasteBelow => self.paste(stop, false),
            FeedbackAction::PasteAbove => self.paste(stop, true),
            FeedbackAction::Review => self.open_review(),
            FeedbackAction::FirstUnanswered => self.first_unanswered(),
            FeedbackAction::Undo => self.undo(),
            FeedbackAction::Redo => self.redo(),
        }
    }

    fn undo(&mut self) -> ActionResult {
        self.drain_editor(Instant::now());
        self.checkpoint_box();
        let Some(edit) = self.history.take_undo() else {
            return ActionResult::Nothing("nothing to undo".into());
        };
        match self.restore(&edit, true) {
            Ok(target) => {
                self.history.finish_undo(edit);
                self.sync_box(target);
                ActionResult::Done("Undone".into())
            }
            Err(error) => {
                self.history.abort_undo(edit);
                ActionResult::Failed(format!("not undone: {error}"))
            }
        }
    }

    fn redo(&mut self) -> ActionResult {
        self.drain_editor(Instant::now());
        self.checkpoint_box();
        let Some(edit) = self.history.take_redo() else {
            return ActionResult::Nothing("nothing to redo".into());
        };
        match self.restore(&edit, false) {
            Ok(target) => {
                self.history.finish_redo(edit);
                self.sync_box(target);
                ActionResult::Done("Redone".into())
            }
            Err(error) => {
                self.history.abort_redo(edit);
                ActionResult::Failed(format!("not redone: {error}"))
            }
        }
    }

    fn checkpoint_box(&mut self) {
        let Some(text) = self.draft.clone() else {
            return;
        };
        self.apply_buffer(&text);
    }

    fn sync_box(&mut self, target: Option<Range<usize>>) {
        self.draft = None;
        self.autosave = None;
        if let Some(target) = target
            && let Some(open) = self.open.as_mut()
            && let BoxTarget::Block {
                target: current,
                source,
            } = &mut open.plan.target
        {
            *current = target;
            *source = self.source.as_str().into();
        }
        let Some(open) = self.open.as_ref() else {
            return;
        };
        let target = open.plan.target.clone();
        let kind = match target {
            BoxTarget::Reply { .. } => BoxKind::Reply,
            BoxTarget::Comment { .. } => BoxKind::Comment,
            BoxTarget::Block { .. } => BoxKind::Block,
        };
        let text = self.box_text(&target);
        let content_rows = text.split('\n').count().min(usize::from(u16::MAX)) as u16;
        self.host.borrow_mut().replace(self.owner, &text, kind);
        if let Some(open) = self.open.as_mut() {
            open.content_rows = content_rows;
        }
        self.stale = true;
        self.fit_box_to_content();
    }

    fn box_text(&self, target: &BoxTarget) -> String {
        match target {
            BoxTarget::Reply { field } => self
                .pending
                .reply(field)
                .map(str::to_owned)
                .unwrap_or_else(|| self.saved_reply_text(field)),
            BoxTarget::Comment { key, .. } => self
                .pending
                .comments
                .get(key)
                .map(|entry| entry.text.clone())
                .or_else(|| {
                    self.index
                        .notes
                        .iter()
                        .find(|note| file_key(&note.src) == *key)
                        .map(|note| note.text.trim().to_owned())
                })
                .unwrap_or_default(),
            BoxTarget::Block { target, .. } => block_edit::buffer_text(&self.source, target),
        }
    }

    fn restore(
        &mut self,
        edit: &history::Edit,
        undo: bool,
    ) -> Result<Option<Range<usize>>, String> {
        let mut replaced = None;
        if let Some(source) = &edit.source {
            let (range, text, expected) = if undo {
                let range = source.target.start..source.target.start + source.after.len();
                (range, source.before.as_str(), source.after.as_str())
            } else {
                let range = source.target.start..source.target.start + source.before.len();
                (range, source.after.as_str(), source.before.as_str())
            };
            if self.source.get(range.clone()) != Some(expected) {
                return Err("the block changed since this edit".into());
            }
            let target = self.replace_source(range, text)?;
            self.focus = Some(Focus::Real(target.clone()));
            replaced = Some(target);
        }
        self.pending = if undo {
            edit.before.clone()
        } else {
            edit.after.clone()
        };
        self.stale = true;
        Ok(replaced)
    }

    /// The saved replies and comments as `limpid-core` has them on disk.
    pub fn saved(&self) -> Result<AgentReplies, String> {
        replies::saved_replies(&self.feedback_page).map_err(|error| error.to_string())
    }

    /// The key of a comment on the block at `range`; exposed for tests and
    /// for pages that show feedback some other way.
    pub fn comment_key(range: &Range<usize>) -> String {
        range_text(range)
    }

    /// Whether `key` names a comment already in the Markdown file.
    pub fn is_file_key(key: &str) -> bool {
        key.starts_with(FILE_KEY_PREFIX)
    }
}

/// The page's [`PageActions`]: the key table's feedback actions, `:w` and
/// `:wq`, forwarded to the shared [`Feedback`].
#[derive(Clone)]
pub struct FeedbackHandle(pub Rc<RefCell<Feedback>>);

impl PageActions for FeedbackHandle {
    fn yank_document(&self, doc: &limpid_core::doc::Doc) -> crate::nav::yank::Document {
        let saved = self
            .0
            .borrow()
            .index
            .notes
            .iter()
            .map(|note| note.src.clone())
            .collect::<Vec<_>>();
        crate::nav::yank::Document::new(doc, &saved)
    }

    fn export(&mut self) -> ActionResult {
        self.0.borrow_mut().export()
    }

    fn copy_feedback(&mut self) -> ActionResult {
        self.0.borrow_mut().copy_feedback()
    }

    fn origin(&self) -> Option<std::path::PathBuf> {
        let feedback = self.0.borrow();
        Some(
            feedback
                .feedback_page
                .source
                .clone()
                .unwrap_or_else(|| feedback.feedback_page.path.clone()),
        )
    }

    fn write(&mut self) -> ActionResult {
        self.0.borrow_mut().write()
    }

    fn write_and_send(&mut self) -> ActionResult {
        self.0.borrow_mut().write_and_send()
    }

    fn close(&mut self) -> ActionResult {
        self.0.borrow_mut().close()
    }

    fn has_unsaved(&self) -> bool {
        self.0.borrow().has_unsaved()
    }

    fn digit_selects_option(&self, stop: &Range<usize>) -> bool {
        self.0.borrow().digit_picks(stop)
    }

    fn feedback(&mut self, action: FeedbackAction, stop: Option<&Range<usize>>) -> ActionResult {
        self.0.borrow_mut().act(action, stop)
    }
}

#[cfg(test)]
mod tests;
