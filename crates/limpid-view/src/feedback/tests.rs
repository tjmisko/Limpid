//! Behaviour of [`Feedback`] against a scripted editor, so none of it needs
//! nvim or a display.

use super::boxes::EditorPort;
use super::*;
use crate::{
    clipboard::{Clipboard, Paste},
    editor::{EditorError, Grid},
};
use limpid_core::doc::{BlockKind, Doc, ListItem, Mode, parse};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

limpid_testkit::stub!();

const QUESTIONS: &str = "# Plan\n\nIntro paragraph.\n\n## Questions\n\n1. Which store?\n   - SQLite\n   - Postgres\n2. Why?\n";

#[derive(Default)]
struct Script {
    spawns: usize,
    refuse_spawn: bool,
    opened: Vec<(String, BoxKind)>,
    inputs: Vec<String>,
    events: VecDeque<EditorEvent>,
    running: bool,
    resizes: Vec<(u16, u16)>,
    grid: Option<Grid>,
}

struct Fake {
    script: Rc<RefCell<Script>>,
    grid: Grid,
}

impl EditorPort for Fake {
    fn open(&mut self, text: &str, kind: BoxKind) -> Result<(), EditorError> {
        self.script
            .borrow_mut()
            .opened
            .push((text.to_owned(), kind));
        Ok(())
    }

    fn input(&mut self, keys: &str) {
        self.script.borrow_mut().inputs.push(keys.to_owned());
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.script.borrow_mut().resizes.push((cols, rows));
    }

    fn poll(&mut self) -> Vec<EditorEvent> {
        let mut script = self.script.borrow_mut();
        if let Some(grid) = script.grid.take() {
            self.grid = grid;
        }
        script.events.drain(..).collect()
    }

    fn grid(&self) -> &Grid {
        &self.grid
    }

    fn is_running(&mut self) -> bool {
        self.script.borrow().running
    }
}

#[derive(Default)]
struct FakeClipboard {
    text: String,
}

impl Clipboard for FakeClipboard {
    fn copy(&mut self, text: &str) -> Result<(), String> {
        self.text = text.to_owned();
        Ok(())
    }
}

impl Paste for FakeClipboard {
    fn paste(&mut self) -> Result<String, String> {
        Ok(self.text.clone())
    }
}

struct ClipboardHandle(Rc<RefCell<FakeClipboard>>);

impl Clipboard for ClipboardHandle {
    fn copy(&mut self, text: &str) -> Result<(), String> {
        self.0.borrow_mut().copy(text)
    }
}

impl Paste for ClipboardHandle {
    fn paste(&mut self) -> Result<String, String> {
        self.0.borrow_mut().paste()
    }
}

struct Harness {
    dir: PathBuf,
    page: PathBuf,
    fb: Feedback,
    script: Rc<RefCell<Script>>,
    clipboard: Rc<RefCell<FakeClipboard>>,
    doc: Doc,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn scratch(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "limpid-feedback-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn harness_with(name: &str, source: &str, file_backed: bool, settings: &str) -> Harness {
    let dir = scratch(name);
    let page = dir.join("page.md");
    std::fs::write(&page, source).unwrap();
    let settings = Settings::parse(settings).unwrap();
    let feedback_page = FeedbackPage {
        path: page.clone(),
        source: file_backed.then(|| page.clone()),
        source_hash: None,
    };
    let script = Rc::new(RefCell::new(Script {
        running: true,
        ..Script::default()
    }));
    let spawn_script = script.clone();
    let spawner: EditorSpawner = Box::new(move |_config| {
        let mut script = spawn_script.borrow_mut();
        script.spawns += 1;
        if script.refuse_spawn {
            return Err(EditorError::Spawn(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no nvim",
            )));
        }
        script.running = true;
        Ok(Box::new(Fake {
            script: spawn_script.clone(),
            grid: Grid::new(40, 6),
        }) as Box<dyn EditorPort>)
    });
    let clipboard = Rc::new(RefCell::new(FakeClipboard::default()));
    // The delivery log goes under the scratch directory, never the user's.
    let paths = limpid_core::paths::Paths {
        data: Some(dir.join("data")),
        ..limpid_core::paths::Paths::default()
    };
    let mut fb = Feedback::new(feedback_page, "Plan".into(), &settings)
        .with_spawner(spawner)
        .with_clipboard(Box::new(ClipboardHandle(clipboard.clone())))
        .with_paths(paths);
    let doc = parse(source, Mode::File, &settings);
    fb.index_document(&doc.blocks, &doc.source);
    fb.overlay(&doc.blocks);
    Harness {
        dir,
        page,
        fb,
        script,
        clipboard,
        doc,
    }
}

fn harness(source: &str, file_backed: bool) -> Harness {
    harness_with("h", source, file_backed, "")
}

fn yank_document(h: &mut Harness) -> crate::nav::yank::Document {
    let mut doc = h.doc.clone();
    doc.blocks = h.fb.overlay(&h.doc.blocks);
    let saved =
        h.fb.index
            .notes
            .iter()
            .map(|note| note.src.clone())
            .collect::<Vec<_>>();
    crate::nav::yank::Document::new(&doc, &saved)
}

#[test]
fn yanks_current_replies_and_replaced_comments_without_deleted_or_stale_notes() {
    let source = format!(
        "{QUESTIONS}\n<!-- limpid reply q1\nold reply\n-->\n\n<!-- limpid comment\nold comment\n-->\n\n<!-- limpid comment\ndeleted comment\n-->\n"
    );
    let mut h = harness(&source, true);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(2), Some(&src));
    let notes = h.fb.index.notes.clone();
    h.fb.act(FeedbackAction::OpenComment, Some(&notes[1].src));
    h.say(EditorEvent::Save("new **comment**".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.fb.act(FeedbackAction::DeleteComment, Some(&notes[2].src));
    let text = yank_document(&mut h).page_text();
    assert!(
        text.contains("Postgres") && text.contains("new **comment**"),
        "{text}"
    );
    assert!(
        !text.contains("old reply")
            && !text.contains("old comment")
            && !text.contains("deleted comment"),
        "{text}"
    );
    assert_eq!(text.matches("<!-- limpid reply q1").count(), 1);
    assert_eq!(
        std::fs::read_to_string(&h.page).unwrap(),
        source,
        "yank must not save pending feedback"
    );
}

#[test]
fn yanks_nested_list_comments_at_their_items_and_keeps_saved_indentation() {
    let mut h = harness(
        "- one\n- two\n\n  <!-- limpid comment\n  old\n  -->\n- three\n",
        true,
    );
    let note = h.fb.index.notes[0].src.clone();
    h.fb.act(FeedbackAction::OpenComment, Some(&note));
    h.say(EditorEvent::Save("new\nmultiline".into()));
    h.say(EditorEvent::Quit { discard: false });
    let text = yank_document(&mut h).page_text();
    assert!(
        text.contains("<!-- limpid comment\n  new\n  multiline\n  -->"),
        "{text}"
    );
    let parsed = parse(&text, Mode::File, &Settings::default());
    let index = DocIndex::from_blocks(&parsed.blocks, &parsed.source);
    assert_eq!(index.notes.len(), 1);
    assert_eq!(index.notes[0].text, "new\nmultiline");
    assert!(text.find("- two").unwrap() < text.find("new").unwrap());
    assert!(text.find("multiline").unwrap() < text.find("- three").unwrap());
}

#[test]
fn yanks_multiple_new_comments_inside_nested_list_items_in_display_order() {
    let mut h = harness("- outer\n  - inner\n  - next\n- last\n", false);
    let BlockKind::List { items, .. } = &h.doc.blocks[0].kind else {
        panic!("list");
    };
    let BlockKind::List { items: nested, .. } = &items[0].blocks[1].kind else {
        panic!("nested list");
    };
    let target = crate::layout::list::item_source(&nested[0].blocks, &items[0].blocks[1].src);
    for (key, text) in [("first", "first note"), ("second", "second note")] {
        h.fb.pending.set_comment(CommentEntry {
            key: key.into(),
            text: text.into(),
            target: target.clone(),
            turn: String::new(),
            quote: String::new(),
            start_line: 1,
            end_line: 1,
        });
    }
    let text = yank_document(&mut h).page_text();
    assert!(
        text.find("inner").unwrap() < text.find("first note").unwrap(),
        "{text}"
    );
    assert!(
        text.find("first note").unwrap() < text.find("second note").unwrap(),
        "{text}"
    );
    assert!(
        text.find("second note").unwrap() < text.find("- next").unwrap(),
        "{text}"
    );
    let parsed = parse(&text, Mode::File, &Settings::default());
    let index = DocIndex::from_blocks(&parsed.blocks, &parsed.source);
    assert_eq!(index.notes.len(), 2, "{text}");
    assert_eq!(index.notes[0].text, "first note");
    assert_eq!(index.notes[1].text, "second note");
}

impl Harness {
    fn field_src(&self, id: &str) -> Range<usize> {
        self.fb.index.field(id).unwrap().src.clone()
    }

    fn paragraph_src(&self) -> Range<usize> {
        self.doc.blocks[1].src.clone()
    }

    fn rebuild(&mut self) {
        self.fb.overlay(&self.doc.blocks.clone());
    }

    fn say(&mut self, event: EditorEvent) {
        self.script.borrow_mut().events.push_back(event);
        self.fb.tick(Instant::now());
    }

    /// Tick as the window would until the send on the worker has answered.
    fn wait_for_send(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.fb.push_in_flight() {
            assert!(Instant::now() < deadline, "the send never answered");
            std::thread::sleep(Duration::from_millis(5));
            self.fb.tick(Instant::now());
        }
    }

    /// Point the page's meta at the agent listener `socket`, as `/read` does.
    #[cfg(unix)]
    fn point_at_socket(&self, socket: &std::path::Path) {
        std::fs::write(
            self.page.with_extension("meta.json"),
            serde_json::to_vec(&serde_json::json!({
                "agent": "claude", "session_id": "session-1", "turn_spec": "0",
                "title": "Plan", "feedback_sock": socket,
            }))
            .unwrap(),
        )
        .unwrap();
    }

    /// The lines of the delivery log, parsed.
    #[cfg(unix)]
    fn delivery_log(&self) -> Vec<serde_json::Value> {
        let log = self
            .dir
            .join("data")
            .join("limpid")
            .join(limpid_core::delivery_log::LOG_FILE);
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn reload(&mut self) {
        let bytes = std::fs::read(&self.page).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        self.doc = parse(&text, Mode::File, &Settings::default());
        self.fb.source_reloaded(&bytes);
        self.fb.index_document(&self.doc.blocks, &self.doc.source);
        self.fb.overlay(&self.doc.blocks.clone());
    }

    fn use_native(&mut self) {
        self.fb = Feedback::new(
            self.fb.feedback_page().clone(),
            "Plan".into(),
            &Settings::default(),
        )
        .with_spawner(super::boxes::native_spawner());
        self.fb.index_document(&self.doc.blocks, &self.doc.source);
        self.fb.overlay(&self.doc.blocks);
    }
}

#[test]
fn should_undo_and_redo_a_picked_reply() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    assert_eq!(h.fb.pending().reply("q1"), Some("SQLite"));
    assert_eq!(
        h.fb.act(FeedbackAction::Undo, None),
        ActionResult::Done("Undone".into())
    );
    assert_eq!(h.fb.pending().reply("q1"), None);
    assert!(!h.fb.has_unsaved());
    assert_eq!(
        h.fb.act(FeedbackAction::Redo, None),
        ActionResult::Done("Redone".into())
    );
    assert_eq!(h.fb.pending().reply("q1"), Some("SQLite"));
    assert!(h.fb.has_unsaved());
}

#[test]
fn should_undo_and_redo_an_edited_reply_as_one_box_step() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    h.say(EditorEvent::Save("Because we must.".into()));
    h.say(EditorEvent::Quit { discard: false });
    assert_eq!(
        h.fb.act(FeedbackAction::Undo, None),
        ActionResult::Done("Undone".into())
    );
    assert_eq!(h.fb.pending().reply("q1"), Some("SQLite"));
    assert_eq!(
        h.fb.act(FeedbackAction::Redo, None),
        ActionResult::Done("Redone".into())
    );
    assert_eq!(h.fb.pending().reply("q1"), Some("Because we must."));
}

#[test]
fn should_attach_a_comment_to_the_block_before_when_opening_above() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenCommentAbove, Some(&src));
    h.say(EditorEvent::Save("Above the intro.".into()));
    h.say(EditorEvent::Quit { discard: false });
    let heading = h.doc.blocks[0].src.clone();
    let key = Feedback::comment_key(&heading);
    assert_eq!(h.fb.pending().comments[&key].text, "Above the intro.");
    assert!(
        !h.fb
            .pending()
            .comments
            .contains_key(&Feedback::comment_key(&src))
    );
}

#[test]
fn should_undo_and_redo_creating_and_deleting_a_comment() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("This is vague.".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.rebuild();
    let key = Feedback::comment_key(&src);
    let shown = h.fb.resolve_focus(&Focus::Comment(key.clone())).unwrap();
    h.fb.act(FeedbackAction::DeleteComment, Some(&shown));
    assert!(!h.fb.pending().comments.contains_key(&key));
    assert_eq!(
        h.fb.act(FeedbackAction::Undo, None),
        ActionResult::Done("Undone".into())
    );
    assert_eq!(h.fb.pending().comments[&key].text, "This is vague.");
    assert_eq!(
        h.fb.act(FeedbackAction::Redo, None),
        ActionResult::Done("Redone".into())
    );
    assert!(!h.fb.pending().comments.contains_key(&key));
    assert_eq!(
        h.fb.act(FeedbackAction::Undo, None),
        ActionResult::Done("Undone".into())
    );
    assert_eq!(
        h.fb.act(FeedbackAction::Undo, None),
        ActionResult::Done("Undone".into())
    );
    assert!(h.fb.pending().comments.is_empty());
}

#[test]
fn should_move_a_comment_when_it_is_cut_and_pasted_on_another_block() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("Move me.".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.rebuild();
    let old_key = Feedback::comment_key(&src);
    let shown =
        h.fb.resolve_focus(&Focus::Comment(old_key.clone()))
            .unwrap();
    assert_eq!(
        h.fb.act(FeedbackAction::DeleteComment, Some(&shown)),
        ActionResult::Done("Comment cut".into())
    );
    assert_eq!(h.clipboard.borrow().text, "Move me.");
    assert!(!h.fb.pending().comments.contains_key(&old_key));
    let target = h.doc.blocks[0].src.clone();
    assert_eq!(
        h.fb.act(FeedbackAction::PasteBelow, Some(&target)),
        ActionResult::Done("Comment pasted".into())
    );
    let new_key = Feedback::comment_key(&target);
    assert!(!h.fb.pending().comments.contains_key(&old_key));
    assert_eq!(h.fb.pending().comments[&new_key].text, "Move me.");
}

#[test]
fn should_set_a_question_answer_when_pasting_on_it() {
    let mut h = harness(QUESTIONS, false);
    h.clipboard.borrow_mut().text = "Because we must.".into();
    let src = h.field_src("q2");
    assert_eq!(
        h.fb.act(FeedbackAction::PasteBelow, Some(&src)),
        ActionResult::Done("q2: pasted".into())
    );
    assert_eq!(h.fb.pending().reply("q2"), Some("Because we must."));
    assert_eq!(
        h.fb.act(FeedbackAction::PasteAbove, Some(&src)),
        ActionResult::Done("q2: pasted".into())
    );
    assert_eq!(h.fb.pending().reply("q2"), Some("Because we must."));
}

#[test]
fn should_refuse_to_cut_an_agent_block_with_x_or_dd() {
    let mut h = harness(QUESTIONS, false);
    for src in [h.paragraph_src(), h.field_src("q1")] {
        for action in [FeedbackAction::DeleteComment, FeedbackAction::DeleteLine] {
            assert_eq!(
                h.fb.act(action, Some(&src)),
                ActionResult::Nothing("no comment here".into())
            );
        }
    }
    assert_eq!(h.clipboard.borrow().text, "");
}

#[test]
fn should_restore_a_cut_comment_when_undoing_it() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("Cut me.".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.rebuild();
    let key = Feedback::comment_key(&src);
    let shown = h.fb.resolve_focus(&Focus::Comment(key.clone())).unwrap();
    h.fb.act(FeedbackAction::DeleteComment, Some(&shown));
    assert!(!h.fb.pending().comments.contains_key(&key));
    assert_eq!(
        h.fb.act(FeedbackAction::Undo, None),
        ActionResult::Done("Undone".into())
    );
    assert_eq!(h.fb.pending().comments[&key].text, "Cut me.");
}

#[test]
fn should_undo_and_redo_a_block_edit_and_its_diff() {
    let mut h = harness("original\n\nuntouched\n", true);
    let src = h.doc.blocks[0].src.clone();
    h.fb.act(FeedbackAction::EditBlock, Some(&src));
    h.say(EditorEvent::Save("revised".into()));
    h.say(EditorEvent::Quit { discard: false });
    assert_eq!(
        std::fs::read_to_string(&h.page).unwrap(),
        "revised\n\nuntouched\n"
    );
    assert_eq!(h.fb.saved().unwrap().edits.len(), 1);
    assert_eq!(
        h.fb.act(FeedbackAction::Undo, None),
        ActionResult::Done("Undone".into())
    );
    assert_eq!(
        std::fs::read_to_string(&h.page).unwrap(),
        "original\n\nuntouched\n"
    );
    assert!(h.fb.saved().unwrap().edits.is_empty());
    assert!(!h.fb.has_edits());
    assert_eq!(
        h.fb.act(FeedbackAction::Redo, None),
        ActionResult::Done("Redone".into())
    );
    assert_eq!(
        std::fs::read_to_string(&h.page).unwrap(),
        "revised\n\nuntouched\n"
    );
    assert_eq!(h.fb.saved().unwrap().edits.len(), 1);
}

#[test]
fn should_undo_and_redo_typing_inside_a_native_box() {
    let mut h = harness(QUESTIONS, false);
    h.use_native();
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q1")));
    h.fb.input("one ");
    h.fb.input("two");
    assert_eq!(
        h.fb.act(FeedbackAction::Undo, None),
        ActionResult::Done("Undone".into())
    );
    assert_eq!(h.fb.pending().reply("q1"), Some("one"));
    assert!(h.fb.box_open());
    assert_eq!(
        h.fb.act(FeedbackAction::Redo, None),
        ActionResult::Done("Redone".into())
    );
    assert_eq!(h.fb.pending().reply("q1"), Some("one two"));
    assert!(h.fb.box_open());
}

#[test]
fn should_route_control_z_and_control_shift_z_inside_a_box_to_the_page_history() {
    use winit::keyboard::{Key, ModifiersState};

    let mut h = harness(QUESTIONS, false);
    h.use_native();
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q1")));
    h.fb.input("typed");
    let z = Key::Character("z".into());
    h.fb.input_key(&z, Some("z"), ModifiersState::CONTROL);
    assert_eq!(h.fb.pending().reply("q1"), None);
    assert!(h.fb.box_open());
    h.fb.input_key(
        &z,
        Some("z"),
        ModifiersState::CONTROL | ModifiersState::SHIFT,
    );
    assert_eq!(h.fb.pending().reply("q1"), Some("typed"));
    assert!(h.fb.box_open());
}

#[test]
fn should_record_one_history_step_per_word_when_typing_in_a_native_box() {
    let mut h = harness(QUESTIONS, false);
    h.use_native();
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q1")));
    h.fb.input("one ");
    h.fb.input("two ");
    h.fb.input("three");
    h.fb.input("<C-z>");
    assert_eq!(h.fb.pending().reply("q1"), Some("one two"));
    h.fb.input("<C-z>");
    assert_eq!(h.fb.pending().reply("q1"), Some("one"));
    h.fb.input("<C-z>");
    assert_eq!(h.fb.pending().reply("q1"), None);
    h.fb.input("<C-S-z>");
    assert_eq!(h.fb.pending().reply("q1"), Some("one"));
    h.fb.input("<C-S-z>");
    assert_eq!(h.fb.pending().reply("q1"), Some("one two"));
    h.fb.input("<C-S-z>");
    assert_eq!(h.fb.pending().reply("q1"), Some("one two three"));
}

#[test]
fn should_undo_typing_after_closing_and_reopening_a_native_box() {
    let mut h = harness(QUESTIONS, false);
    h.use_native();
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q1")));
    h.fb.input("draft");
    h.fb.input("<Esc>");
    h.fb.tick(Instant::now());
    assert!(!h.fb.box_open());
    assert_eq!(h.fb.pending().reply("q1"), Some("draft"));
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q1")));
    assert!(h.fb.box_open());
    h.fb.input("<C-z>");
    assert_eq!(h.fb.pending().reply("q1"), None);
    h.fb.input("<C-s>");
    h.fb.tick(Instant::now());
    h.fb.input("<Esc>");
    h.fb.tick(Instant::now());
    assert!(!h.fb.box_open());
    assert_eq!(h.fb.pending().reply("q1"), None);
}

#[test]
fn should_clear_the_redo_stack_when_a_new_edit_arrives() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    h.fb.act(FeedbackAction::Undo, None);
    h.fb.act(FeedbackAction::PickOption(2), Some(&src));
    assert_eq!(
        h.fb.act(FeedbackAction::Redo, None),
        ActionResult::Nothing("nothing to redo".into())
    );
}

#[test]
fn should_do_nothing_when_there_is_no_history_to_move_through() {
    let mut h = harness(QUESTIONS, false);
    assert_eq!(
        h.fb.act(FeedbackAction::Undo, None),
        ActionResult::Nothing("nothing to undo".into())
    );
    assert_eq!(
        h.fb.act(FeedbackAction::Redo, None),
        ActionResult::Nothing("nothing to redo".into())
    );
}

#[test]
fn should_pick_the_numbered_option_when_a_digit_is_pressed_on_a_field() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    let result = h.fb.act(FeedbackAction::PickOption(2), Some(&src));
    assert_eq!(result, ActionResult::Done("q1: Postgres".into()));
    assert_eq!(h.fb.pending().reply("q1"), Some("Postgres"));
    assert!(h.fb.has_unsaved());
    assert!(h.fb.take_stale());
}

#[test]
fn should_replace_the_choice_when_another_option_is_picked() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    h.fb.act(FeedbackAction::PickOption(2), Some(&src));
    assert_eq!(h.fb.pending().reply("q1"), Some("Postgres"));
}

#[test]
fn should_refuse_an_option_number_the_field_does_not_have() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    for number in [0u8, 3, 9] {
        let result = h.fb.act(FeedbackAction::PickOption(number), Some(&src));
        assert!(
            matches!(result, ActionResult::Nothing(_)),
            "{number}: {result:?}"
        );
    }
    assert_eq!(h.fb.pending().reply("q1"), None);
    assert!(!h.fb.has_unsaved());
}

#[test]
fn should_refuse_to_pick_when_the_stop_is_not_a_question() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    let result = h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    assert_eq!(result, ActionResult::Nothing("no question here".into()));
    assert!(matches!(
        h.fb.act(FeedbackAction::PickOption(1), None),
        ActionResult::Nothing(_)
    ));
}

#[test]
fn should_treat_digits_as_options_only_when_the_field_has_some() {
    let h = harness(QUESTIONS, false);
    assert!(h.fb.digit_picks(&h.field_src("q1")));
    assert!(
        !h.fb.digit_picks(&h.field_src("q2")),
        "a field without options leaves digits to counts"
    );
    assert!(!h.fb.digit_picks(&h.paragraph_src()));
    assert!(!h.fb.digit_picks(&(0..0)));
}

#[test]
fn should_number_fields_through_the_actions_handle_when_asked_by_the_page() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    let placeholder = Feedback::new(
        h.fb.feedback_page().clone(),
        "x".into(),
        &Settings::default(),
    );
    let fb = std::mem::replace(&mut h.fb, placeholder);
    let mut handle = FeedbackHandle(Rc::new(RefCell::new(fb)));
    assert!(handle.digit_selects_option(&src));
    assert_eq!(
        handle.feedback(FeedbackAction::PickOption(1), Some(&src)),
        ActionResult::Done("q1: SQLite".into())
    );
    assert!(handle.has_unsaved());
    assert_eq!(
        handle.write(),
        ActionResult::Done("Saved".into()),
        "the handle forwards :w"
    );
    assert!(!handle.has_unsaved());
}

#[test]
fn should_open_a_reply_box_with_the_pending_text_when_enter_is_pressed_on_a_field() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    let result = h.fb.act(FeedbackAction::OpenReply, Some(&src));
    assert!(matches!(result, ActionResult::Done(_)), "{result:?}");
    assert!(h.fb.box_open());
    assert_eq!(
        h.script.borrow().opened,
        [("SQLite".to_owned(), BoxKind::Reply)]
    );
    assert_eq!(h.fb.take_focus(), Some(Focus::Box));
}

#[test]
fn should_open_an_empty_reply_box_when_the_field_has_no_answer() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    assert_eq!(h.script.borrow().opened, [(String::new(), BoxKind::Reply)]);
}

#[test]
fn should_start_the_box_from_the_saved_reply_when_the_file_has_one() {
    let source = format!("{QUESTIONS}\n<!-- limpid reply q2\nBecause.\n-->\n");
    let mut h = harness(&source, true);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    assert_eq!(h.script.borrow().opened[0].0, "Because.");
}

#[test]
fn should_open_a_reply_box_when_a_comment_is_requested_on_a_question() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    let result = h.fb.act(FeedbackAction::OpenComment, Some(&src));
    assert!(matches!(result, ActionResult::Done(_)), "{result:?}");
    assert_eq!(
        h.script.borrow().opened,
        [("SQLite".to_owned(), BoxKind::Reply)]
    );
}

#[test]
fn should_refuse_a_reply_box_when_the_stop_is_not_a_question() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    let result = h.fb.act(FeedbackAction::OpenReply, Some(&src));
    assert_eq!(result, ActionResult::Nothing("no question here".into()));
    assert!(!h.fb.box_open());
    assert_eq!(h.script.borrow().spawns, 0, "no editor for nothing");
}

#[test]
fn should_flash_editor_open_when_a_second_box_is_requested() {
    let mut h = harness(QUESTIONS, false);
    let q1 = h.field_src("q1");
    h.fb.act(FeedbackAction::OpenReply, Some(&q1));
    let again =
        h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    assert_eq!(
        again,
        ActionResult::Nothing("editor open: :wq or :q!".into())
    );
    let comment =
        h.fb.act(FeedbackAction::OpenComment, Some(&h.paragraph_src()));
    assert_eq!(
        comment,
        ActionResult::Nothing("editor open: :wq or :q!".into())
    );
    assert_eq!(h.script.borrow().opened.len(), 1);
}

#[test]
fn should_fail_without_a_box_when_the_editor_cannot_start() {
    let mut h = harness(QUESTIONS, false);
    h.script.borrow_mut().refuse_spawn = true;
    h.script.borrow_mut().running = false;
    let result =
        h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q1")));
    let ActionResult::Failed(message) = result else {
        panic!("expected a failure");
    };
    assert!(message.contains("no nvim"), "{message}");
    assert!(message.contains("[editor] command"), "{message}");
    assert!(!h.fb.box_open());
}

#[test]
fn should_reuse_the_running_editor_when_a_second_box_opens_later() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q1")));
    h.say(EditorEvent::Quit { discard: false });
    assert!(!h.fb.box_open());
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    assert_eq!(h.script.borrow().spawns, 1);
    assert_eq!(h.script.borrow().opened.len(), 2);
}

#[test]
fn should_restart_the_editor_when_it_died_between_boxes() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q1")));
    h.say(EditorEvent::Quit { discard: false });
    h.script.borrow_mut().running = false;
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    assert_eq!(h.script.borrow().spawns, 2);
    assert!(h.fb.box_open());
}

#[test]
fn should_save_once_after_a_burst_of_typing_when_autosaving() {
    use winit::keyboard::{Key, ModifiersState};

    let mut h = harness(QUESTIONS, false);
    h.use_native();
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    for ch in "draft".chars() {
        let text = ch.to_string();
        h.fb.input_key(
            &Key::Character(text.clone().into()),
            Some(&text),
            ModifiersState::empty(),
        );
    }
    let start = Instant::now();
    h.fb.tick(start);
    let sidecar = limpid_core::replies::sidecar_path(&h.page);
    assert!(!sidecar.exists(), "typing alone does not write at once");
    h.fb.tick(start + Duration::from_millis(400));
    assert!(!sidecar.exists(), "the debounce has not passed yet");
    h.fb.tick(start + Duration::from_millis(600));
    let saved = AgentReplies::load(&sidecar).unwrap();
    assert_eq!(saved.replies["q2"], "draft");
}

#[test]
fn should_not_write_when_autosaving_without_changes() {
    let mut h = harness(QUESTIONS, false);
    h.use_native();
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    let start = Instant::now();
    h.fb.tick(start);
    h.fb.tick(start + Duration::from_millis(600));
    assert!(
        !limpid_core::replies::sidecar_path(&h.page).exists(),
        "an unchanged box has nothing to write"
    );
}

#[test]
fn should_not_wake_the_agent_when_autosaving() {
    let dir = scratch("autosave-quiet");
    let delivered = dir.join("delivered.txt");
    let settings = stub_reply_settings(&format!("append={}", delivered.display()));
    let mut h = harness_with("autosave-quiet-page", QUESTIONS, false, &settings);
    h.use_native();
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.fb.input("x");
    let start = Instant::now();
    h.fb.tick(start);
    h.fb.tick(start + Duration::from_millis(600));
    assert!(
        limpid_core::replies::sidecar_path(&h.page).exists(),
        "the draft was written locally"
    );
    assert!(!delivered.exists(), "autosave must not wake the agent");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_type_and_save_a_reply_with_the_native_port() {
    use winit::keyboard::{Key, ModifiersState};

    let mut h = harness(QUESTIONS, false);
    h.fb = Feedback::new(
        h.fb.feedback_page().clone(),
        "Plan".into(),
        &Settings::default(),
    )
    .with_spawner(super::boxes::native_spawner());
    h.fb.index_document(&h.doc.blocks, &h.doc.source);
    h.fb.overlay(&h.doc.blocks);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q1")));
    h.fb.input_key(
        &Key::Character("x".into()),
        Some("x"),
        ModifiersState::empty(),
    );
    h.fb.tick(Instant::now());
    assert_eq!(h.fb.open_box().unwrap().mode, "insert");
    h.fb.input_key(
        &Key::Character("s".into()),
        Some("s"),
        ModifiersState::CONTROL,
    );
    h.fb.tick(Instant::now());
    assert_eq!(h.fb.pending().reply("q1"), Some("x"));
}

#[test]
fn should_store_the_buffer_as_the_reply_when_the_editor_saves() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.say(EditorEvent::Save("Because we must.\n".into()));
    assert_eq!(h.fb.pending().reply("q2"), Some("Because we must."));
    assert!(h.fb.box_open(), ":w keeps the box open");
    h.say(EditorEvent::Quit { discard: false });
    assert!(!h.fb.box_open());
    assert_eq!(
        h.fb.take_focus(),
        Some(Focus::Real(h.field_src("q2"))),
        "focus returns to the question"
    );
}

#[test]
fn should_keep_the_old_reply_when_the_box_closes_without_saving() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    h.say(EditorEvent::Quit { discard: true });
    assert_eq!(h.fb.pending().reply("q1"), Some("SQLite"));
}

#[test]
fn should_show_the_box_in_the_overlay_while_it_is_open() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    assert!(h.fb.take_stale());
    h.rebuild();
    let src = h.fb.box_src().expect("a placeholder block for the box");
    assert_eq!(h.fb.resolve_focus(&Focus::Box), Some(src.clone()));
    assert_eq!(h.fb.classify(&src), StopRef::Box);
    h.say(EditorEvent::Quit { discard: false });
    h.rebuild();
    assert!(h.fb.box_src().is_none());
}

#[test]
fn should_follow_the_whole_buffer_height_when_the_editor_reports_it() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.fb.take_stale();
    h.say(EditorEvent::ContentRows(5));
    assert_eq!(h.fb.open_box().unwrap().plan.rows, 6);
    assert!(
        h.fb.take_stale(),
        "the page must re-lay out for the new height"
    );
    h.say(EditorEvent::Redraw);
    assert!(!h.fb.take_stale(), "no change, no re-layout");
    h.say(EditorEvent::ContentRows(5));
    assert!(!h.fb.take_stale(), "identical metrics do not re-layout");
    h.say(EditorEvent::ContentRows(2));
    assert_eq!(
        h.fb.open_box().unwrap().plan.rows,
        3,
        "deleting shrinks the box"
    );
}

#[test]
fn should_give_the_footer_its_own_row_when_a_message_or_command_line_shows() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.say(EditorEvent::ContentRows(5));
    let plain = h.fb.open_box().unwrap().plan.rows;
    h.say(EditorEvent::Message(
        "unsaved changes: :wq to save, :q! to discard".into(),
    ));
    assert_eq!(h.fb.open_box().unwrap().plan.rows, plain + 1);
    h.fb.input("i");
    h.say(EditorEvent::Redraw);
    assert_eq!(h.fb.open_box().unwrap().plan.rows, plain);
    h.say(EditorEvent::CmdlineShow(":q".into()));
    assert_eq!(h.fb.open_box().unwrap().plan.rows, plain + 1);
    h.say(EditorEvent::CmdlineHide);
    assert_eq!(h.fb.open_box().unwrap().plan.rows, plain);
}

#[test]
fn should_cap_growth_at_the_viewport_and_refit_after_the_viewport_changes() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.fb.viewport_rows = Some(20);
    h.say(EditorEvent::ContentRows(200));
    assert_eq!(h.fb.open_box().unwrap().plan.rows, 20);
    h.fb.viewport_rows = Some(8);
    h.fb.fit_box_to_content();
    assert_eq!(h.fb.open_box().unwrap().plan.rows, 8);
    h.fb.viewport_rows = Some(30);
    h.fb.fit_box_to_content();
    assert_eq!(h.fb.open_box().unwrap().plan.rows, 30);
    h.say(EditorEvent::ContentRows(3));
    assert_eq!(h.fb.open_box().unwrap().plan.rows, 4);
    h.fb.viewport_rows = Some(1);
    h.fb.fit_box_to_content();
    assert_eq!(
        h.fb.open_box().unwrap().plan.rows,
        1,
        "tiny viewports override the usual minimum"
    );
}

#[test]
fn should_track_mode_command_line_and_messages_when_the_editor_reports_them() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.say(EditorEvent::Mode("insert".into()));
    h.say(EditorEvent::CmdlineShow(":wq".into()));
    h.say(EditorEvent::Message("written".into()));
    let open = h.fb.open_box().unwrap();
    assert_eq!(open.mode, "insert");
    assert_eq!(open.cmdline.as_deref(), Some(":wq"));
    assert_eq!(
        open.footer(),
        Some((":wq", true)),
        "the line being typed wins"
    );
    assert!(h.fb.take_flashes().is_empty(), "messages stay in the box");
    h.say(EditorEvent::CmdlineHide);
    let open = h.fb.open_box().unwrap();
    assert_eq!(open.cmdline, None);
    assert_eq!(open.footer(), Some(("written", false)));
    h.fb.input("j");
    assert_eq!(
        h.fb.open_box().unwrap().footer(),
        None,
        "the next key clears it"
    );
    h.say(EditorEvent::Error("boom".into()));
    assert_eq!(h.fb.take_flashes(), ["editor: boom"]);
}

#[test]
fn should_ignore_editor_events_when_no_box_is_open() {
    let mut h = harness(QUESTIONS, false);
    h.say(EditorEvent::Save("stray".into()));
    h.say(EditorEvent::Quit { discard: true });
    h.say(EditorEvent::Mode("insert".into()));
    assert!(!h.fb.has_unsaved());
    assert!(h.fb.pending().replies.is_empty());
}

#[test]
fn should_forward_keys_to_the_editor_when_a_box_is_open() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.fb.input("<Esc>");
    h.fb.input("");
    assert_eq!(
        h.script.borrow().inputs,
        ["<Esc>"],
        "empty keys are not sent"
    );
}

#[test]
fn should_drop_keys_when_there_is_no_editor() {
    let mut h = harness(QUESTIONS, false);
    h.fb.input("a");
    assert!(h.script.borrow().inputs.is_empty());
}

#[test]
fn should_discard_the_buffer_and_close_when_force_closing() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.fb.force_close();
    assert!(!h.fb.box_open());
    assert!(
        h.script
            .borrow()
            .inputs
            .iter()
            .any(|keys| keys.contains(":q!")),
        "{:?}",
        h.script.borrow().inputs
    );
    assert!(
        h.fb.host.borrow().grid(h.fb.owner).is_none(),
        "an abandoned editor cannot be reused with late events"
    );
    assert_eq!(h.fb.take_flashes(), ["editor closed, buffer discarded"]);
    h.fb.force_close();
    assert!(
        h.fb.take_flashes().is_empty(),
        "nothing open, nothing to say"
    );
}

#[test]
fn should_close_the_box_when_the_editor_process_dies() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.script.borrow_mut().running = false;
    assert!(h.fb.tick(Instant::now()));
    assert!(!h.fb.box_open());
    assert_eq!(h.fb.take_flashes(), ["the editor exited"]);
    assert!(!h.fb.wants_ticks());
}

#[test]
fn should_stop_the_editor_when_it_has_been_idle_past_the_limit() {
    let mut h = harness_with("idle", QUESTIONS, false, "[editor]\nidle_seconds = 10\n");
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.say(EditorEvent::Quit { discard: false });
    assert!(h.fb.wants_ticks());
    h.fb.tick(Instant::now() + Duration::from_secs(5));
    assert!(h.fb.wants_ticks(), "not idle long enough");
    h.fb.tick(Instant::now() + Duration::from_secs(11));
    assert!(!h.fb.wants_ticks(), "stopped");
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    assert_eq!(h.script.borrow().spawns, 2, "respawned on the next box");
}

#[test]
fn should_not_stop_the_editor_while_a_box_is_open() {
    let mut h = harness_with("busy", QUESTIONS, false, "[editor]\nidle_seconds = 1\n");
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.fb.tick(Instant::now() + Duration::from_secs(3600));
    assert!(h.fb.box_open());
    assert!(h.fb.wants_ticks());
}

#[test]
fn should_save_to_the_sidecar_when_the_page_is_not_a_file_source() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(2), Some(&src));
    assert_eq!(h.fb.write(), ActionResult::Done("Saved".into()));
    assert!(!h.fb.has_unsaved());
    let sidecar = limpid_core::replies::sidecar_path(&h.page);
    let saved = AgentReplies::load(&sidecar).unwrap();
    assert_eq!(saved.replies["q1"], "Postgres");
    assert_eq!(
        std::fs::read_to_string(&h.page).unwrap(),
        QUESTIONS,
        "the page is untouched"
    );
    assert_eq!(
        h.fb.write(),
        ActionResult::Nothing("nothing to save".into())
    );
}

#[test]
fn should_show_what_the_sidecar_already_holds_when_the_page_opens() {
    let dir = scratch("preload");
    let page = dir.join("page.md");
    std::fs::write(&page, QUESTIONS).unwrap();
    let mut saved = AgentReplies::default();
    saved.replies.insert("q2".into(), "earlier".into());
    saved
        .save(&limpid_core::replies::sidecar_path(&page))
        .unwrap();
    let feedback_page = FeedbackPage {
        path: page,
        source: None,
        source_hash: None,
    };
    let fb = Feedback::new(feedback_page, "t".into(), &Settings::default());
    assert_eq!(fb.pending().reply("q2"), Some("earlier"));
    assert!(!fb.has_unsaved(), "saved feedback is not unsaved");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_write_into_the_markdown_and_ask_for_a_reload_when_the_page_is_a_file() {
    let mut h = harness(QUESTIONS, true);
    assert!(h.fb.is_file_backed());
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    assert_eq!(h.fb.write(), ActionResult::Done("Saved".into()));
    let written = std::fs::read_to_string(&h.page).unwrap();
    assert!(written.starts_with("# Plan"), "{written}");
    assert!(written.contains("limpid reply q1"), "{written}");
    assert!(written.contains("SQLite"), "{written}");
    assert!(h.fb.take_reload());
    assert!(!h.fb.take_reload(), "the request is consumed");
    assert!(
        h.fb.pending().replies.is_empty(),
        "the file is now the record"
    );
}

#[test]
fn should_refuse_to_save_when_the_file_changed_on_disk() {
    let mut h = harness(QUESTIONS, true);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    std::fs::write(&h.page, format!("{QUESTIONS}\nExternal edit.\n")).unwrap();
    let result = h.fb.write();
    assert!(matches!(result, ActionResult::Failed(_)), "{result:?}");
    assert!(h.fb.has_unsaved(), "nothing is lost when a save fails");
    assert!(
        !std::fs::read_to_string(&h.page)
            .unwrap()
            .contains("limpid reply"),
        "the external edit is left alone"
    );
}

#[test]
fn should_save_again_after_reloading_when_the_file_was_changed_outside() {
    let mut h = harness(QUESTIONS, true);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::PickOption(1), Some(&src));
    std::fs::write(&h.page, format!("{QUESTIONS}\nExternal edit.\n")).unwrap();
    assert!(matches!(h.fb.write(), ActionResult::Failed(_)));
    h.reload();
    assert_eq!(h.fb.write(), ActionResult::Done("Saved".into()));
}

#[test]
fn should_refuse_to_quit_while_anything_is_unsaved() {
    let mut h = harness(QUESTIONS, false);
    assert!(!h.fb.has_unsaved());
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    assert!(h.fb.has_unsaved());
    h.fb.write();
    assert!(!h.fb.has_unsaved());
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    assert!(h.fb.has_unsaved(), "an open box counts");
}

#[test]
fn should_save_and_deliver_when_writing_and_sending() {
    let dir = scratch("send-target");
    let delivered = dir.join("delivered.txt");
    let settings = stub_reply_settings(&format!("cat={}", delivered.display()));
    let mut h = harness_with("send", QUESTIONS, false, &settings);
    h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));
    let result = h.fb.write_and_send();
    assert_eq!(result, ActionResult::Pending(String::new()));
    h.wait_for_send();
    assert_eq!(h.fb.take_flashes(), ["Sent"]);
    assert!(h.fb.take_close(), "a delivered page closes");
    let message = std::fs::read_to_string(&delivered).unwrap();
    assert!(message.starts_with("re: Plan"), "{message}");
    assert!(message.contains("q1: Postgres"), "{message}");
    assert!(
        limpid_core::replies::sidecar_path(&h.page).exists(),
        "saved before delivery"
    );
    assert!(!h.fb.has_unsaved());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_not_wake_the_agent_when_saving_only() {
    let dir = scratch("save-quiet");
    let delivered = dir.join("delivered.txt");
    let settings = stub_reply_settings(&format!("append={}", delivered.display()));
    let mut h = harness_with("save-quiet-page", QUESTIONS, false, &settings);
    h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));
    assert_eq!(h.fb.write(), ActionResult::Done("Saved".into()));
    assert!(!delivered.exists(), "saving alone must not wake the agent");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_save_and_send_once_when_the_page_closes() {
    let dir = scratch("close-send");
    let delivered = dir.join("delivered.txt");
    let settings = stub_reply_settings(&format!("append={}", delivered.display()));
    let mut h = harness_with("close-send-page", QUESTIONS, false, &settings);
    h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));
    assert_eq!(h.fb.close(), ActionResult::Pending(String::new()));
    assert!(matches!(h.fb.close(), ActionResult::Pending(_)));
    h.wait_for_send();
    assert!(h.fb.take_close());
    assert!(matches!(h.fb.close(), ActionResult::Pending(_)));
    assert!(!h.fb.push_in_flight(), "closing again sends nothing");
    let message = std::fs::read_to_string(&delivered).unwrap();
    assert_eq!(message.matches("re: Plan").count(), 1);
    assert!(message.contains("q1: Postgres"));
    assert!(limpid_core::replies::sidecar_path(&h.page).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_not_wake_the_agent_when_closing_without_feedback() {
    let dir = scratch("close-quiet");
    let delivered = dir.join("delivered.txt");
    let settings = stub_reply_settings(&format!("append={}", delivered.display()));
    let mut h = harness_with("close-quiet-page", QUESTIONS, false, &settings);
    assert_eq!(
        h.fb.close(),
        ActionResult::Nothing("no feedback to send".into())
    );
    assert!(
        !delivered.exists(),
        "closing with nothing to send is silent"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_write_the_open_box_before_closing() {
    let dir = scratch("close-box");
    let delivered = dir.join("delivered.txt");
    let settings = stub_reply_settings(&format!("append={}", delivered.display()));
    let mut h = harness_with("close-box-page", QUESTIONS, false, &settings);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    assert_eq!(
        h.fb.close(),
        ActionResult::Pending("Saving the open box".into())
    );
    assert!(
        h.script
            .borrow()
            .inputs
            .last()
            .is_some_and(|keys| keys.contains(":w<CR>")),
        "the box must be written first"
    );
    assert!(!delivered.exists(), "nothing is sent before the save");
    h.say(EditorEvent::Save("Because the test says so.".into()));
    h.wait_for_send();
    assert!(h.fb.take_close(), "the page closes once the box is saved");
    let message = std::fs::read_to_string(&delivered).unwrap();
    assert!(
        message.contains("q2: Because the test says so."),
        "{message}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn should_keep_the_page_open_with_disconnected_from_agent_session_when_socket_and_pane_both_fail() {
    // Reading stdin first keeps the write from racing the exit (EPIPE).
    let settings = &stub_reply_settings("drain;exit=3");
    let mut h = harness_with("fail", QUESTIONS, false, settings);
    h.point_at_socket(&h.dir.join("gone.sock"));
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));

    assert_eq!(h.fb.write_and_send(), ActionResult::Pending(String::new()));
    assert_eq!(h.fb.notice().unwrap().text, "sending…");
    h.wait_for_send();

    assert!(!h.fb.take_close(), "the page stays open");
    let notice = h.fb.notice().unwrap();
    assert_eq!(notice.text, "disconnected from agent session");
    assert_eq!(notice.tone, NoticeTone::Error);
    let flashes = h.fb.take_flashes();
    assert!(
        flashes
            .iter()
            .any(|flash| flash.starts_with("Not sent, kept on disk")),
        "{flashes:?}"
    );
    h.fb.tick(Instant::now());
    assert!(h.fb.notice().is_some(), "the notice outlives the next tick");
    let saved = limpid_core::replies::saved_replies(&h.fb.feedback_page().clone()).unwrap();
    assert!(saved.has_feedback(), "recover and a reopen still find it");
    assert!(
        limpid_core::replies::feedback_changed(h.fb.feedback_page()).unwrap(),
        "nothing was recorded as delivered"
    );
    assert!(!h.fb.has_unsaved(), "the save went through");
    let log = h.delivery_log();
    assert_eq!(log.len(), 1, "the attempt is logged once");
    assert_eq!(log[0]["via"], "none");
    assert_eq!(log[0]["socket"], "not_delivered");
}

#[cfg(unix)]
#[test]
fn should_close_the_page_and_record_delivery_when_the_reply_command_succeeds() {
    let dir = scratch("command-fallback");
    let delivered = dir.join("delivered.txt");
    let settings = stub_reply_settings(&format!("cat={}", delivered.display()));
    let mut h = harness_with("command-fallback-page", QUESTIONS, false, &settings);
    h.point_at_socket(&h.dir.join("gone.sock"));
    h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));

    assert_eq!(h.fb.write_and_send(), ActionResult::Pending(String::new()));
    h.wait_for_send();

    assert!(h.fb.take_close(), "a delivered page closes");
    assert_eq!(h.fb.notice(), None);
    assert!(
        std::fs::read_to_string(&delivered)
            .unwrap()
            .contains("q1: Postgres")
    );
    assert!(
        !limpid_core::replies::feedback_changed(h.fb.feedback_page()).unwrap(),
        "the delivery is recorded"
    );
    let log = h.delivery_log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["via"], "command");
    std::fs::remove_dir_all(dir).unwrap();
}

/// An agent listener that takes one frame and holds its answer until
/// released (or a few seconds pass), then accepts it.
#[cfg(unix)]
fn held_listener(socket: &std::path::Path) -> (Sender<()>, std::thread::JoinHandle<String>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    let (release, released) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut frame = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut frame)
            .unwrap();
        let _ = released.recv_timeout(Duration::from_secs(8));
        stream.write_all(b"{\"ok\":true}\n").unwrap();
        frame
    });
    (release, server)
}

#[cfg(unix)]
#[test]
fn should_not_block_the_event_loop_while_a_send_waits_for_the_agent() {
    let dir = scratch("held-send");
    let delivered = dir.join("delivered.txt");
    let settings = stub_reply_settings(&format!("cat={}", delivered.display()));
    let mut h = harness_with("held-send-page", QUESTIONS, false, &settings);
    let socket = h.dir.join("agent.sock");
    h.point_at_socket(&socket);
    let (release, server) = held_listener(&socket);
    h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));

    let started = Instant::now();
    assert_eq!(h.fb.write_and_send(), ActionResult::Pending(String::new()));
    for _ in 0..20 {
        h.fb.tick(Instant::now());
        h.fb.act(FeedbackAction::FirstUnanswered, None);
    }
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "keys and ticks answered at once, took {:?}",
        started.elapsed()
    );
    assert!(h.fb.push_in_flight(), "the agent has not answered yet");
    assert!(
        h.fb.wants_ticks(),
        "the window keeps polling for the answer"
    );
    assert_eq!(h.fb.notice().unwrap().text, "sending…");
    assert!(!h.fb.take_close());

    release.send(()).unwrap();
    h.wait_for_send();
    let frame = server.join().unwrap();

    assert!(frame.contains("Postgres"), "{frame}");
    assert!(h.fb.take_close(), "the agent accepted: the page closes");
    assert!(!delivered.exists(), "the socket took it; no reply command");
    assert_eq!(h.delivery_log()[0]["via"], "socket");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn should_answer_already_sending_to_a_second_wq_while_one_is_in_flight() {
    let mut h = harness_with("second-wq", QUESTIONS, false, "");
    let socket = h.dir.join("agent.sock");
    h.point_at_socket(&socket);
    let (release, server) = held_listener(&socket);
    h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));

    assert_eq!(h.fb.write_and_send(), ActionResult::Pending(String::new()));
    assert_eq!(
        h.fb.write_and_send(),
        ActionResult::Pending("already sending".into())
    );
    assert_eq!(
        h.fb.close(),
        ActionResult::Pending("already sending".into())
    );

    release.send(()).unwrap();
    h.wait_for_send();
    server.join().unwrap();
    assert!(h.fb.take_close());
    assert_eq!(h.delivery_log().len(), 1, "one send, one attempt");
}

#[cfg(unix)]
#[test]
fn should_clear_the_disconnected_error_when_a_later_wq_is_delivered() {
    let settings = &stub_reply_settings("drain;exit=3");
    let mut h = harness_with("retry", QUESTIONS, false, settings);
    let socket = h.dir.join("agent.sock");
    h.point_at_socket(&socket);
    h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));
    h.fb.write_and_send();
    h.wait_for_send();
    assert!(h.fb.notice().is_some(), "the first send reached no agent");
    assert!(!h.fb.take_close());

    // The agent's listener comes back.
    let (release, server) = held_listener(&socket);
    release.send(()).unwrap();
    assert_eq!(h.fb.write_and_send(), ActionResult::Pending(String::new()));
    h.wait_for_send();
    server.join().unwrap();

    assert_eq!(h.fb.notice(), None, "the error is gone");
    assert!(h.fb.take_close(), "delivered: the page closes");
    assert!(!limpid_core::replies::feedback_changed(h.fb.feedback_page()).unwrap());
    let log = h.delivery_log();
    assert_eq!(log.len(), 2);
    assert_eq!(
        (&log[0]["via"], &log[1]["via"]),
        (&"none".into(), &"socket".into())
    );
}

#[cfg(unix)]
#[test]
fn should_close_without_sending_when_q_follows_a_failed_send() {
    let settings = &stub_reply_settings("drain;exit=3");
    let mut h = harness_with("quit-after-fail", QUESTIONS, false, settings);
    h.point_at_socket(&h.dir.join("gone.sock"));
    h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));
    h.fb.write_and_send();
    h.wait_for_send();
    assert!(h.fb.notice().is_some());

    assert_eq!(
        h.fb.close(),
        ActionResult::Done("Not sent, kept on disk".into())
    );

    assert!(!h.fb.push_in_flight(), "no second attempt");
    assert_eq!(h.delivery_log().len(), 1);
    assert!(limpid_core::replies::sidecar_path(&h.page).exists());
    assert!(
        limpid_core::replies::feedback_changed(h.fb.feedback_page()).unwrap(),
        "the feedback stays on disk, undelivered"
    );
}

#[test]
fn should_send_nothing_when_there_is_no_feedback() {
    let mut h = harness(QUESTIONS, false);
    assert_eq!(
        h.fb.write_and_send(),
        ActionResult::Nothing("no feedback to send".into())
    );
}

#[test]
fn should_send_nothing_when_every_reply_is_blank() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.say(EditorEvent::Save("   \n".into()));
    h.say(EditorEvent::Quit { discard: false });
    assert_eq!(
        h.fb.write_and_send(),
        ActionResult::Nothing("no feedback to send".into())
    );
}

#[test]
fn should_comment_on_a_block_with_a_quote_and_lines_when_the_editor_saves() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    assert_eq!(
        h.script.borrow().opened,
        [(String::new(), BoxKind::Comment)]
    );
    h.say(EditorEvent::Save("This is vague.\n".into()));
    let key = Feedback::comment_key(&src);
    let entry = &h.fb.pending().comments[&key];
    assert_eq!(entry.text, "This is vague.");
    assert_eq!(entry.quote, "Intro paragraph.");
    assert_eq!((entry.start_line, entry.end_line), (3, 3));
    assert_eq!(entry.target, src);
    h.say(EditorEvent::Quit { discard: false });
    assert_eq!(h.fb.take_focus(), Some(Focus::Comment(key.clone())));
    h.rebuild();
    let shown = h.fb.resolve_focus(&Focus::Comment(key.clone())).unwrap();
    assert_eq!(h.fb.classify(&shown), StopRef::Comment(key));
}

#[test]
fn should_save_a_comment_in_the_sidecar_under_the_block_range() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("Check this.".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.fb.write();
    let saved = AgentReplies::load(&limpid_core::replies::sidecar_path(&h.page)).unwrap();
    let comment = &saved.comments[&Feedback::comment_key(&src)];
    assert_eq!(comment.text, "Check this.");
    assert_eq!(comment.quote, "Intro paragraph.");
}

#[test]
fn should_edit_the_existing_comment_when_commenting_on_a_commented_block() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("first".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    assert_eq!(h.script.borrow().opened[1].0, "first");
}

#[test]
fn should_remove_a_comment_that_is_saved_empty() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("temporary".into()));
    h.say(EditorEvent::Save("".into()));
    assert!(h.fb.pending().comments.is_empty());
}

#[test]
fn should_save_a_reply_not_a_comment_when_c_is_pressed_on_a_field() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q1");
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("Neither, use files.".into()));
    assert!(h.fb.pending().comments.is_empty());
    assert_eq!(h.fb.pending().reply("q1"), Some("Neither, use files."));
}

#[test]
fn should_delete_a_saved_comment_from_the_file_when_x_is_pressed_and_saved() {
    let source = "para one\n\n<!-- limpid comment\nleaks\n-->\n\npara two\n";
    let mut h = harness(source, true);
    let note = h.fb.index.notes[0].src.clone();
    let result = h.fb.act(FeedbackAction::DeleteComment, Some(&note));
    assert!(matches!(result, ActionResult::Done(_)), "{result:?}");
    assert!(h.fb.has_unsaved());
    assert_eq!(h.fb.write(), ActionResult::Done("Saved".into()));
    let written = std::fs::read_to_string(&h.page).unwrap();
    assert!(!written.contains("limpid comment"), "{written}");
    assert!(written.contains("para one") && written.contains("para two"));
}

#[test]
fn should_delete_a_sidecar_comment_when_x_is_pressed_and_saved() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("bad".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.fb.write();
    h.rebuild();
    let shown =
        h.fb.resolve_focus(&Focus::Comment(Feedback::comment_key(&src)))
            .unwrap();
    let result = h.fb.act(FeedbackAction::DeleteComment, Some(&shown));
    assert!(matches!(result, ActionResult::Done(_)), "{result:?}");
    h.fb.write();
    let saved = AgentReplies::load(&limpid_core::replies::sidecar_path(&h.page)).unwrap();
    assert!(saved.comments.is_empty());
    assert_eq!(h.fb.take_focus(), Some(Focus::Real(src)));
}

#[test]
fn should_refuse_to_delete_when_the_stop_is_not_a_comment() {
    let mut h = harness(QUESTIONS, false);
    let result =
        h.fb.act(FeedbackAction::DeleteComment, Some(&h.paragraph_src()));
    assert_eq!(result, ActionResult::Nothing("no comment here".into()));
    assert!(!h.fb.has_unsaved());
}

#[test]
fn should_edit_a_saved_file_comment_in_place_and_replace_it_on_save() {
    let source = "para one\n\n<!-- limpid comment\nleaks\n-->\n\npara two\n";
    let mut h = harness(source, true);
    let note = h.fb.index.notes[0].src.clone();
    h.fb.act(FeedbackAction::OpenComment, Some(&note));
    assert_eq!(h.script.borrow().opened[0].0, "leaks");
    h.say(EditorEvent::Save("leaks on error".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.fb.write();
    let written = std::fs::read_to_string(&h.page).unwrap();
    assert!(written.contains("leaks on error"), "{written}");
    assert_eq!(written.matches("limpid comment").count(), 1, "{written}");
}

#[test]
fn should_write_a_comment_into_the_file_and_reload_it_as_an_annotation() {
    let mut h = harness(QUESTIONS, true);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("Say more.".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.fb.write();
    h.reload();
    let notes = &h.fb.index.notes;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].text.trim(), "Say more.");
    assert_eq!(notes[0].kind, limpid_core::doc::AnnotationKind::Comment);
}

#[test]
fn should_find_the_first_unanswered_question_when_t_is_pressed() {
    let mut h = harness(QUESTIONS, false);
    let result = h.fb.act(FeedbackAction::FirstUnanswered, None);
    assert_eq!(result, ActionResult::Done("2 unanswered, first q1".into()));
    assert_eq!(h.fb.take_focus(), Some(Focus::Real(h.field_src("q1"))));
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    h.fb.take_focus();
    let result = h.fb.act(FeedbackAction::FirstUnanswered, None);
    assert_eq!(result, ActionResult::Done("1 unanswered, first q2".into()));
    assert_eq!(h.fb.take_focus(), Some(Focus::Real(h.field_src("q2"))));
}

#[test]
fn should_count_a_saved_file_reply_as_an_answer_when_looking_for_unanswered() {
    let mut h = harness(QUESTIONS, true);
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    assert_eq!(h.fb.write(), ActionResult::Done("Saved".into()));
    h.reload();
    assert!(
        h.fb.pending().replies.is_empty(),
        "only the file holds it now"
    );
    let result = h.fb.act(FeedbackAction::FirstUnanswered, None);
    assert_eq!(result, ActionResult::Done("1 unanswered, first q2".into()));
}

#[test]
fn should_report_all_answered_when_nothing_is_left() {
    let mut h = harness("just prose\n", false);
    assert_eq!(
        h.fb.act(FeedbackAction::FirstUnanswered, None),
        ActionResult::Nothing("all questions answered".into())
    );
}

#[test]
fn should_open_a_review_of_the_pending_message_when_s_is_pressed() {
    let mut h = harness(QUESTIONS, false);
    assert_eq!(
        h.fb.act(FeedbackAction::Review, None),
        ActionResult::Nothing("no feedback yet".into())
    );
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    let result = h.fb.act(FeedbackAction::Review, None);
    assert!(matches!(result, ActionResult::Done(_)), "{result:?}");
    let review = h.fb.review().expect("the overlay is open");
    assert!(review.message.starts_with("re: Plan"), "{}", review.message);
    assert!(review.message.contains("q1: SQLite"), "{}", review.message);
    h.fb.close_review();
    assert!(h.fb.review().is_none());
}

#[test]
fn should_include_saved_file_feedback_in_the_review_when_more_is_pending() {
    let source = format!("{QUESTIONS}\n<!-- limpid reply q2\nBecause.\n-->\n");
    let mut h = harness(&source, true);
    h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));
    h.fb.act(FeedbackAction::Review, None);
    let message = &h.fb.review().unwrap().message;
    assert!(message.contains("q1: Postgres"), "{message}");
    assert!(message.contains("q2: Because."), "{message}");
}

#[test]
fn should_hold_the_stop_identity_across_a_rebuild_when_a_comment_appears_above() {
    let mut h = harness(QUESTIONS, false);
    let field = h.field_src("q1");
    let before = h.fb.identify(&field);
    h.fb.act(FeedbackAction::OpenComment, Some(&h.paragraph_src()));
    h.say(EditorEvent::Save("above".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.rebuild();
    assert_eq!(before, Focus::Real(field.clone()));
    assert_eq!(h.fb.resolve_focus(&before), Some(field));
}

#[test]
fn should_pass_the_configured_command_and_size_to_the_spawner() {
    let dir = scratch("config");
    let page = dir.join("p.md");
    std::fs::write(&page, QUESTIONS).unwrap();
    let settings = Settings::parse("[editor]\ncommand = '/opt/nvim'\ninit = 'clean'\n").unwrap();
    let seen: Rc<RefCell<Vec<EditorConfig>>> = Rc::default();
    let seen_in = seen.clone();
    let spawner: EditorSpawner = Box::new(move |config| {
        seen_in.borrow_mut().push(config.clone());
        Err(EditorError::Spawn(std::io::Error::other("stop here")))
    });
    let feedback_page = FeedbackPage {
        path: page,
        source: None,
        source_hash: None,
    };
    let mut fb = Feedback::new(feedback_page, "t".into(), &settings).with_spawner(spawner);
    let doc = parse(QUESTIONS, Mode::File, &settings);
    fb.index_document(&doc.blocks, &doc.source);
    fb.overlay(&doc.blocks);
    let field = fb.index.fields[0].src.clone();
    fb.act(FeedbackAction::OpenReply, Some(&field));
    let configs = seen.borrow();
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].command, "/opt/nvim");
    assert_eq!(configs[0].init, crate::editor::InitMode::Clean);
    assert!(configs[0].cols > 0 && configs[0].rows > 0);
    drop(configs);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_start_from_sane_options_when_built_from_settings() {
    let options = FeedbackOptions::from_settings(&Settings::default());
    assert_eq!(options.idle, Duration::from_secs(300));
    assert_eq!(options.quote_chars, 100);
    assert!(options.limits.min_rows <= options.limits.max_rows);
}

#[test]
fn should_flash_a_problem_when_the_sidecar_cannot_be_read() {
    let dir = scratch("badsidecar");
    let page = dir.join("p.md");
    std::fs::write(&page, QUESTIONS).unwrap();
    std::fs::write(limpid_core::replies::sidecar_path(&page), "{ not json").unwrap();
    let feedback_page = FeedbackPage {
        path: page,
        source: None,
        source_hash: None,
    };
    let mut fb = Feedback::new(feedback_page, "t".into(), &Settings::default());
    let flashes = fb.take_flashes();
    assert_eq!(flashes.len(), 1);
    assert!(
        flashes[0].contains("could not read saved feedback"),
        "{flashes:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

// ---- concurrent editors, idle ticks, key path, IME ----

/// A second window's feedback sharing `h`'s editor host.
fn second_window(h: &Harness) -> Feedback {
    let settings = Settings::default();
    let feedback_page = FeedbackPage {
        path: h.page.clone(),
        source: None,
        source_hash: None,
    };
    let mut other =
        Feedback::new(feedback_page, "Other".into(), &settings).with_host(h.fb.host.clone());
    let doc = parse(QUESTIONS, Mode::File, &settings);
    other.index_document(&doc.blocks, &doc.source);
    other.overlay(&doc.blocks);
    other
}

#[test]
fn should_start_one_editor_when_two_windows_open_boxes_in_turn() {
    let mut h = harness(QUESTIONS, false);
    let mut other = second_window(&h);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    h.say(EditorEvent::Quit { discard: false });
    let result = other.act(FeedbackAction::OpenReply, Some(&src));
    assert_eq!(result, ActionResult::Done(String::new()));
    assert_eq!(h.script.borrow().spawns, 1, "the second window reuses nvim");
    assert_eq!(h.script.borrow().opened.len(), 2);
}

type SpawnedScripts = Rc<RefCell<Vec<Rc<RefCell<Script>>>>>;

/// Give each spawned process an independent script, just like real Neovim.
fn pooled_harness() -> (Harness, SpawnedScripts) {
    let mut h = harness(QUESTIONS, false);
    let scripts = Rc::new(RefCell::new(Vec::new()));
    let spawned = scripts.clone();
    let first = h.script.clone();
    let spawner: EditorSpawner = Box::new(move |_| {
        let script = if spawned.borrow().is_empty() {
            first.clone()
        } else {
            Rc::new(RefCell::new(Script {
                running: true,
                ..Script::default()
            }))
        };
        script.borrow_mut().spawns += 1;
        spawned.borrow_mut().push(script.clone());
        Ok(Box::new(Fake {
            script,
            grid: Grid::new(40, 6),
        }) as Box<dyn EditorPort>)
    });
    h.fb = Feedback::new(
        h.fb.feedback_page().clone(),
        "Plan".into(),
        &Settings::default(),
    )
    .with_spawner(spawner);
    h.fb.index_document(&h.doc.blocks, &h.doc.source);
    h.fb.overlay(&h.doc.blocks);
    (h, scripts)
}

#[test]
fn should_edit_save_and_resize_two_windows_independently() {
    let (mut h, scripts) = pooled_harness();
    let mut other = second_window(&h);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    assert_eq!(
        other.act(FeedbackAction::OpenReply, Some(&src)),
        ActionResult::Done(String::new())
    );
    assert!(h.fb.box_open() && other.box_open());
    assert_eq!(scripts.borrow().len(), 2);
    let second = scripts.borrow()[1].clone();
    h.fb.input("first");
    other.input("second");
    assert_eq!(h.script.borrow().inputs, ["first"]);
    assert_eq!(second.borrow().inputs, ["second"]);
    h.fb.host.borrow_mut().resize(h.fb.owner, 100, 8);
    other.host.borrow_mut().resize(other.owner, 60, 12);
    assert_eq!(h.script.borrow().resizes, [(100, 8)]);
    assert_eq!(second.borrow().resizes, [(60, 12)]);
    h.script
        .borrow_mut()
        .events
        .push_back(EditorEvent::Save("mine".into()));
    second
        .borrow_mut()
        .events
        .push_back(EditorEvent::Save("theirs".into()));
    other.tick(Instant::now());
    assert_eq!(
        h.script.borrow().events.len(),
        1,
        "another window cannot consume our events"
    );
    assert_eq!(other.pending().reply("q2"), Some("theirs"));
    assert_eq!(h.fb.pending().reply("q2"), None);
    h.fb.tick(Instant::now());
    assert_eq!(h.fb.pending().reply("q2"), Some("mine"));
    h.fb.force_close();
    other.input("still editing");
    assert!(other.box_open());
    assert_eq!(second.borrow().inputs, ["second", "still editing"]);
    assert_eq!(other.pending().reply("q2"), Some("theirs"));
}

#[test]
fn should_ignore_abandoned_editors_late_events_when_reopening_immediately() {
    let (mut h, scripts) = pooled_harness();
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    h.fb.force_close();
    h.script.borrow_mut().events.extend([
        EditorEvent::Save("abandoned".into()),
        EditorEvent::Quit { discard: true },
    ]);
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    h.fb.tick(Instant::now());
    assert_eq!(
        scripts.borrow().len(),
        2,
        "forced close must retire its process"
    );
    assert!(h.fb.box_open(), "a delayed quit cannot close the new box");
    assert_eq!(h.fb.pending().reply("q2"), None);
}

#[test]
fn should_edit_and_save_in_two_real_neovims_at_the_same_time() {
    if std::process::Command::new("nvim")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipping: nvim is not installed");
        return;
    }
    let mut h = harness(QUESTIONS, false);
    let settings = Settings::parse("[editor]\nmode = 'nvim'\ninit = 'clean'\n").unwrap();
    h.fb = Feedback::new(h.fb.feedback_page().clone(), "Plan".into(), &settings);
    h.fb.index_document(&h.doc.blocks, &h.doc.source);
    h.fb.overlay(&h.doc.blocks);
    let mut other = second_window(&h);
    other.settings = settings;
    let src = h.field_src("q2");
    assert_eq!(
        h.fb.act(FeedbackAction::OpenReply, Some(&src)),
        ActionResult::Done(String::new())
    );
    assert_eq!(
        other.act(FeedbackAction::OpenReply, Some(&src)),
        ActionResult::Done(String::new())
    );
    // Input is queued even while both processes are still starting.
    h.fb.input("first window<Esc>:wq<CR>");
    other.input("second window");
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.fb.box_open() && Instant::now() < deadline {
        h.fb.tick(Instant::now());
        other.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!h.fb.box_open());
    assert_eq!(h.fb.pending().reply("q2"), Some("first window"));
    assert!(
        other.box_open(),
        "saving one box leaves the other editor open"
    );
    assert_eq!(other.pending().reply("q2"), None);
    // Reopen the first editor, then abandon it while the second stays live.
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    h.fb.input("A abandoned");
    h.fb.force_close();
    other.input("<Esc>A remains<Esc>:wq<CR>");
    let deadline = Instant::now() + Duration::from_secs(5);
    while other.box_open() && Instant::now() < deadline {
        other.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!other.box_open());
    assert_eq!(h.fb.pending().reply("q2"), Some("first window"));
    assert_eq!(other.pending().reply("q2"), Some("second window remains"));
}

#[test]
fn should_paint_only_the_owning_windows_grid() {
    let (mut h, scripts) = pooled_harness();
    let mut other = second_window(&h);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    other.act(FeedbackAction::OpenReply, Some(&src));
    h.script.borrow_mut().grid = Some(Grid::new(100, 8));
    scripts.borrow()[1].borrow_mut().grid = Some(Grid::new(60, 12));
    h.fb.tick(Instant::now());
    other.tick(Instant::now());
    let host = h.fb.host.borrow();
    assert_eq!(host.grid(h.fb.owner).unwrap().cols, 100);
    assert_eq!(host.grid(other.owner).unwrap().cols, 60);
}

#[test]
fn should_expire_an_idle_editor_while_another_window_keeps_editing() {
    let (mut h, scripts) = pooled_harness();
    let mut other = second_window(&h);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    other.act(FeedbackAction::OpenReply, Some(&src));
    h.say(EditorEvent::Quit { discard: false });
    let now = Instant::now();
    let deadline = h.fb.host.borrow().idle_deadline(Duration::from_secs(300));
    assert!(
        deadline.is_some(),
        "an active editor must not hide another editor's deadline"
    );
    other.tick(now + Duration::from_secs(301));
    assert!(h.fb.host.borrow().grid(h.fb.owner).is_none());
    assert!(other.box_open());
    other.input("still here");
    assert_eq!(scripts.borrow()[1].borrow().inputs, ["still here"]);
}

#[test]
fn should_not_hand_one_windows_events_to_another_when_both_tick() {
    let mut h = harness(QUESTIONS, false);
    let mut other = second_window(&h);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.script
        .borrow_mut()
        .events
        .push_back(EditorEvent::Save("mine".into()));
    other.tick(Instant::now());
    assert_eq!(
        h.script.borrow().events.len(),
        1,
        "the bystander must not consume the owner's events"
    );
    h.fb.tick(Instant::now());
    assert_eq!(h.fb.pending().reply("q2"), Some("mine"));
}

#[test]
fn should_let_the_other_window_open_when_the_first_box_closes() {
    let mut h = harness(QUESTIONS, false);
    let mut other = second_window(&h);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    h.fb.force_close();
    let result = other.act(FeedbackAction::OpenReply, Some(&src));
    assert_eq!(result, ActionResult::Done(String::new()));
}

#[test]
fn should_stop_the_shared_editor_for_every_window_when_idle() {
    let mut h = harness_with("idle2", QUESTIONS, false, "[editor]\nidle_seconds = 10\n");
    let other = second_window(&h);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.say(EditorEvent::Quit { discard: false });
    assert!(other.wants_ticks(), "the idle timer is process-wide");
    h.fb.tick(Instant::now() + Duration::from_secs(11));
    assert!(!other.wants_ticks());
    assert!(!h.fb.wants_ticks());
}

/// A port whose answers come late: any call to `poll` costs `lag`.
struct Late {
    lag: Duration,
    polls: Rc<std::cell::Cell<usize>>,
    sent: Rc<RefCell<Vec<String>>>,
    grid: Grid,
}

impl EditorPort for Late {
    fn open(&mut self, _text: &str, _kind: BoxKind) -> Result<(), EditorError> {
        Ok(())
    }
    fn input(&mut self, keys: &str) {
        self.sent.borrow_mut().push(keys.to_owned());
    }
    fn resize(&mut self, _cols: u16, _rows: u16) {}
    fn poll(&mut self) -> Vec<EditorEvent> {
        self.polls.set(self.polls.get() + 1);
        std::thread::sleep(self.lag);
        Vec::new()
    }
    fn grid(&self) -> &Grid {
        &self.grid
    }
    fn is_running(&mut self) -> bool {
        true
    }
}

#[test]
fn should_return_from_input_at_once_when_the_editor_answers_late() {
    let polls = Rc::new(std::cell::Cell::new(0));
    let sent = Rc::new(RefCell::new(Vec::new()));
    let (late_polls, late_sent) = (polls.clone(), sent.clone());
    let spawner: EditorSpawner = Box::new(move |_| {
        Ok(Box::new(Late {
            lag: Duration::from_millis(400),
            polls: late_polls.clone(),
            sent: late_sent.clone(),
            grid: Grid::new(40, 6),
        }) as Box<dyn EditorPort>)
    });
    let mut h = harness(QUESTIONS, false);
    h.fb = Feedback::new(
        h.fb.feedback_page().clone(),
        "x".into(),
        &Settings::default(),
    )
    .with_spawner(spawner);
    let doc = parse(QUESTIONS, Mode::File, &Settings::default());
    h.fb.index_document(&doc.blocks, &doc.source);
    h.fb.overlay(&doc.blocks);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    let started = Instant::now();
    for _ in 0..5 {
        h.fb.input("a");
    }
    let spent = started.elapsed();
    assert!(
        spent < Duration::from_millis(100),
        "five keys took {spent:?}"
    );
    assert_eq!(polls.get(), 0, "the key path never waits on the editor");
    assert_eq!(sent.borrow().len(), 5);
}

#[test]
fn should_tick_every_frame_only_while_a_box_is_open() {
    let mut h = harness_with("period", QUESTIONS, false, "[editor]\nidle_seconds = 300\n");
    let now = Instant::now();
    assert!(
        h.fb.tick_period(now) >= Duration::from_secs(1),
        "no editor, no fast ticks"
    );
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    assert_eq!(h.fb.tick_period(now), TICK_INTERVAL);
    h.say(EditorEvent::Quit { discard: false });
    let period = h.fb.tick_period(Instant::now());
    assert!(
        period > Duration::from_secs(250) && period <= Duration::from_secs(300),
        "idle period should run to the deadline: {period:?}"
    );
}

#[test]
fn should_wake_in_a_millisecond_not_spin_when_the_deadline_has_passed() {
    let mut h = harness_with("past", QUESTIONS, false, "[editor]\nidle_seconds = 1\n");
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.say(EditorEvent::Quit { discard: false });
    let period = h.fb.tick_period(Instant::now() + Duration::from_secs(60));
    assert_eq!(period, Duration::from_millis(1));
}

#[test]
fn should_sleep_long_when_another_windows_box_has_the_editor() {
    let mut h = harness(QUESTIONS, false);
    let other = second_window(&h);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    assert!(other.tick_period(Instant::now()) >= Duration::from_secs(1));
}

#[test]
fn should_type_committed_text_into_the_box_when_an_ime_commits() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.fb.ime_commit("a<b>\u{3042}");
    assert_eq!(h.script.borrow().inputs, ["a<lt>b>\u{3042}"]);
}

#[test]
fn should_ignore_an_ime_commit_when_no_box_is_open_or_the_text_is_empty() {
    let mut h = harness(QUESTIONS, false);
    h.fb.ime_commit("x");
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    h.fb.ime_commit("");
    assert!(h.script.borrow().inputs.is_empty());
}

#[test]
fn should_show_the_composition_in_the_status_line_while_preediting() {
    let mut h = harness(QUESTIONS, false);
    assert!(!h.fb.ime_preedit(Some("ka")), "no box, nothing to show");
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    assert!(h.fb.ime_preedit(Some("ka")));
    assert!(!h.fb.ime_preedit(Some("ka")), "unchanged is not a repaint");
    assert_eq!(h.fb.open_box().unwrap().status_label(), "ka | NORMAL");
    assert!(h.fb.ime_preedit(Some("")));
    assert_eq!(h.fb.open_box().unwrap().status_label(), "NORMAL");
}

#[test]
fn should_escape_only_less_than_when_converting_ime_text() {
    assert_eq!(ime_keys("<Esc> & <lt>"), "<lt>Esc> & <lt>lt>");
    assert_eq!(ime_keys("plain"), "plain");
    assert_eq!(ime_keys(""), "");
}

#[test]
fn should_keep_another_windows_editor_when_an_active_window_is_dropped() {
    let (mut h, scripts) = pooled_harness();
    let mut other = second_window(&h);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    other.act(FeedbackAction::OpenReply, Some(&src));
    let first_owner = h.fb.owner;
    let host = h.fb.host.clone();
    drop(h);
    assert!(host.borrow().grid(first_owner).is_none());
    assert!(host.borrow().grid(other.owner).is_some());
    other.input("survived");
    let second = scripts.borrow()[1].clone();
    assert_eq!(second.borrow().inputs, ["survived"]);
    second
        .borrow_mut()
        .events
        .push_back(EditorEvent::Save("saved after close".into()));
    other.tick(Instant::now());
    assert_eq!(other.pending().reply("q2"), Some("saved after close"));
}

#[test]
fn should_resize_the_editor_when_ownership_passes_to_a_window_with_its_old_size() {
    let mut h = harness(QUESTIONS, false);
    let other = second_window(&h);
    let src = h.field_src("q2");
    let host = h.fb.host.clone();
    let size_for = |fb: &Feedback, cols: u16| {
        fb.host.borrow_mut().resize(fb.owner, cols, 6);
    };
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    size_for(&h.fb, 100);
    h.say(EditorEvent::Quit { discard: false });
    let mut other = other;
    other.act(FeedbackAction::OpenReply, Some(&src));
    size_for(&other, 60);
    h.script
        .borrow_mut()
        .events
        .push_back(EditorEvent::Quit { discard: false });
    other.tick(Instant::now());
    h.fb.act(FeedbackAction::OpenReply, Some(&src));
    size_for(&h.fb, 100);
    drop(host);
    assert_eq!(h.script.borrow().resizes, vec![(100, 6), (60, 6), (100, 6)]);
}

#[test]
fn should_not_resend_the_size_when_the_same_window_paints_again() {
    let mut h = harness(QUESTIONS, false);
    h.fb.act(FeedbackAction::OpenReply, Some(&h.field_src("q2")));
    for _ in 0..3 {
        h.fb.host.borrow_mut().resize(h.fb.owner, 80, 6);
    }
    assert_eq!(h.script.borrow().resizes, vec![(80, 6)]);
}

#[test]
fn should_resize_an_open_editor_when_the_page_font_changes() {
    use crate::{layout::lay_out, paint::Canvas};

    let mut h = harness("A paragraph.\n", false);
    let src = h.doc.blocks[0].src.clone();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    let mut fonts = Fonts::new();
    let mut pixels = vec![0; 900 * 700];
    let mut heights = Vec::new();
    for zoom in [1.0, 1.3, 0.7, 1.0] {
        let mut theme = Theme::dark();
        theme.font_size *= zoom;
        let mut doc = h.doc.clone();
        doc.blocks = h.fb.overlay(&h.doc.blocks);
        // Use a window narrower than the text column at every zoom. In a wider one the
        // column grows with the font, so the editor always has the same columns.
        let layout = lay_out(&doc, 500.0, &theme, 1.0, &mut fonts);
        let src = h.fb.box_src().unwrap();
        heights.push(find_block(&layout.blocks, &src).unwrap().rect.h);
        h.fb.paint_box(
            &mut Canvas::new(&mut pixels, 900, 700),
            &layout,
            0.0,
            &theme,
            &mut fonts,
        );
    }
    let script = h.script.borrow();
    assert_eq!(script.resizes.len(), 4);
    assert!(script.resizes[1].0 < script.resizes[0].0);
    assert!(script.resizes[2].0 > script.resizes[0].0);
    assert_eq!(script.resizes[3], script.resizes[0]);
    assert!(
        script
            .resizes
            .iter()
            .all(|size| size.1 == script.resizes[0].1)
    );
    assert!(heights[1] > heights[0] && heights[2] < heights[0]);
    assert_eq!(heights[3], heights[0]);
    assert_eq!(script.spawns, 1);
    assert!(h.fb.box_open());
}

#[test]
fn should_send_insert_at_start_keys_when_capital_i_opens_a_comment() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    let result = h.fb.act(FeedbackAction::Edit(EditAt::Start), Some(&src));
    assert!(matches!(result, ActionResult::Done(_)), "{result:?}");
    assert_eq!(h.script.borrow().opened[0].1, BoxKind::Comment);
    assert_eq!(h.script.borrow().inputs, ["<C-\\><C-n>ggI"]);
}

#[test]
fn should_send_append_at_end_keys_when_capital_a_opens_a_reply() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::Edit(EditAt::End), Some(&src));
    assert_eq!(h.script.borrow().opened[0].1, BoxKind::Reply);
    assert_eq!(h.script.borrow().inputs, ["<C-\\><C-n>GA"]);
}

#[test]
fn should_send_no_keys_when_plain_i_opens_a_reply() {
    let mut h = harness(QUESTIONS, false);
    let src = h.field_src("q2");
    h.fb.act(FeedbackAction::Edit(EditAt::Keep), Some(&src));
    assert!(h.fb.box_open());
    assert!(h.script.borrow().inputs.is_empty());
}

#[test]
fn should_insert_at_start_when_plain_i_opens_a_saved_comment() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("Vague.".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.rebuild();
    let key = Feedback::comment_key(&src);
    let shown = h.fb.resolve_focus(&Focus::Comment(key)).unwrap();
    h.script.borrow_mut().inputs.clear();
    h.fb.act(FeedbackAction::Edit(EditAt::Keep), Some(&shown));
    assert!(h.fb.box_open());
    assert_eq!(h.script.borrow().inputs, ["<C-\\><C-n>ggI"]);
}

#[test]
fn should_edit_the_comment_when_enter_is_pressed_on_a_comment() {
    let mut h = harness(QUESTIONS, false);
    let src = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&src));
    h.say(EditorEvent::Save("Vague.".into()));
    h.say(EditorEvent::Quit { discard: false });
    h.rebuild();
    let key = Feedback::comment_key(&src);
    let shown = h.fb.resolve_focus(&Focus::Comment(key)).unwrap();
    let result = h.fb.act(FeedbackAction::OpenReply, Some(&shown));
    assert!(matches!(result, ActionResult::Done(_)), "{result:?}");
    assert_eq!(
        h.script.borrow().opened.last().unwrap(),
        &("Vague.".to_owned(), BoxKind::Comment)
    );
}

#[test]
fn export_saves_pending_file_and_sidecar_feedback_and_replaces_snapshot() {
    for file_backed in [true, false] {
        let mut h = harness(QUESTIONS, file_backed);
        let path = h.dir.join("page.md.feedback.md");
        assert!(matches!(h.fb.export(), ActionResult::Failed(_)));
        assert!(!path.exists());
        h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
        let paragraph = h.paragraph_src();
        h.fb.act(FeedbackAction::OpenComment, Some(&paragraph));
        assert!(matches!(h.fb.export(), ActionResult::Failed(_)));
        h.say(EditorEvent::Save("Please expand this. λ".into()));
        h.say(EditorEvent::Quit { discard: false });
        assert!(matches!(h.fb.export(), ActionResult::Done(_)));
        assert!(!h.fb.has_unsaved());
        let exported = std::fs::read_to_string(&path).unwrap();
        assert!(exported.contains("q1: SQLite"), "{exported}");
        assert!(exported.contains(&format!("Original file: {}", h.page.display())));
        assert!(exported.contains("only read the original file if something is unclear"));
        assert!(exported.contains("Please expand this. λ"), "{exported}");
        assert!(exported.contains("Intro paragraph."), "{exported}");
        if file_backed {
            h.reload();
        }
        h.fb.act(FeedbackAction::PickOption(2), Some(&h.field_src("q1")));
        assert!(matches!(h.fb.export(), ActionResult::Done(_)));
        let exported = std::fs::read_to_string(&path).unwrap();
        assert!(exported.contains("q1: Postgres"), "{exported}");
        assert!(!exported.contains("q1: SQLite"), "{exported}");
    }
}

#[test]
fn export_hook_receives_exact_file_content_and_preserves_export_on_failure() {
    let mut h = harness(QUESTIONS, true);
    let path = h.dir.join("page.md.feedback.md");
    let copied = h.dir.join("clipboard");
    h.fb.settings.feedback.export_hook = stub(&format!("cat={}", copied.display())).shell_line();
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    assert!(matches!(h.fb.export(), ActionResult::Done(_)));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        std::fs::read(&copied).unwrap()
    );
    h.fb.settings.feedback.export_hook = stub("drain;exit=7").shell_line();
    let ActionResult::Failed(error) = h.fb.export() else {
        panic!("expected hook failure")
    };
    assert!(error.contains("export hook failed"), "{error}");
    assert!(error.contains(path.to_str().unwrap()), "{error}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        std::fs::read(&copied).unwrap()
    );
}

#[test]
fn export_refuses_stale_file_without_running_hook_or_replacing_export() {
    let mut h = harness(QUESTIONS, true);
    let path = h.dir.join("page.md.feedback.md");
    std::fs::write(&path, "previous export").unwrap();
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    std::fs::write(&h.page, format!("{QUESTIONS}External change")).unwrap();
    assert!(matches!(h.fb.export(), ActionResult::Failed(_)));
    assert!(h.fb.has_unsaved());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "previous export");
}

#[test]
fn export_write_failure_keeps_feedback_saved_and_skips_hook() {
    let mut h = harness(QUESTIONS, true);
    let path = h.dir.join("page.md.feedback.md");
    std::fs::create_dir(&path).unwrap();
    let copied = h.dir.join("clipboard");
    h.fb.settings.feedback.export_hook = stub(&format!("cat={}", copied.display())).shell_line();
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    assert!(matches!(h.fb.export(), ActionResult::Failed(_)));
    assert!(!h.fb.has_unsaved());
    assert_eq!(h.fb.saved().unwrap().replies["q1"], "SQLite");
    assert!(!copied.exists());
}

struct BrokenClipboard;

impl Clipboard for BrokenClipboard {
    fn copy(&mut self, _text: &str) -> Result<(), String> {
        Err("no wl-copy".into())
    }
}

impl Paste for BrokenClipboard {
    fn paste(&mut self) -> Result<String, String> {
        Err("no wl-paste".into())
    }
}

#[test]
fn should_copy_saved_feedback_led_by_a_link_to_the_original_file_when_copying() {
    for file_backed in [true, false] {
        let mut h = harness(QUESTIONS, file_backed);
        h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
        let paragraph = h.paragraph_src();
        h.fb.act(FeedbackAction::OpenComment, Some(&paragraph));
        h.say(EditorEvent::Save("Please expand this. λ".into()));
        h.say(EditorEvent::Quit { discard: false });
        let result = h.fb.copy_feedback();
        assert!(matches!(result, ActionResult::Done(_)), "{result:?}");
        assert!(!h.fb.has_unsaved(), "copy saves pending feedback first");
        let copied = h.clipboard.borrow().text.clone();
        let link = format!("{}\n\n", limpid_core::replies::file_link(&h.page));
        assert!(copied.starts_with(&link), "{copied}");
        assert!(copied.contains("q1: SQLite"), "{copied}");
        assert!(copied.contains("Please expand this. λ"), "{copied}");
        assert!(!copied.contains("Original file:"), "{copied}");
    }
}

#[test]
fn should_write_no_file_and_run_no_hook_when_copying() {
    let mut h = harness(QUESTIONS, true);
    let hooked = h.dir.join("hooked");
    h.fb.settings.feedback.export_hook = stub(&format!("cat={}", hooked.display())).shell_line();
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    assert!(matches!(h.fb.copy_feedback(), ActionResult::Done(_)));
    assert!(!h.dir.join("page.md.feedback.md").exists());
    assert!(!hooked.exists());
}

#[test]
fn should_fail_and_leave_the_clipboard_alone_when_there_is_no_feedback_to_copy() {
    let mut h = harness(QUESTIONS, true);
    h.clipboard.borrow_mut().text = "earlier".into();
    let ActionResult::Failed(error) = h.fb.copy_feedback() else {
        panic!("expected failure")
    };
    assert!(error.contains("no feedback to copy"), "{error}");
    assert_eq!(h.clipboard.borrow().text, "earlier");
}

#[test]
fn should_refuse_to_copy_when_the_editor_is_open() {
    let mut h = harness(QUESTIONS, true);
    let paragraph = h.paragraph_src();
    h.fb.act(FeedbackAction::OpenComment, Some(&paragraph));
    let ActionResult::Failed(error) = h.fb.copy_feedback() else {
        panic!("expected failure")
    };
    assert!(error.contains("before copying"), "{error}");
    assert_eq!(h.clipboard.borrow().text, "");
}

#[test]
fn should_keep_feedback_saved_and_report_the_error_when_the_clipboard_fails() {
    let mut h = harness(QUESTIONS, true);
    h.fb.clipboard = Box::new(BrokenClipboard);
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    let ActionResult::Failed(error) = h.fb.copy_feedback() else {
        panic!("expected failure")
    };
    assert!(error.contains("not copied: no wl-copy"), "{error}");
    assert!(!h.fb.has_unsaved());
    assert_eq!(h.fb.saved().unwrap().replies["q1"], "SQLite");
}

#[test]
fn should_refuse_to_copy_without_touching_the_clipboard_when_the_file_changed_on_disk() {
    let mut h = harness(QUESTIONS, true);
    h.fb.act(FeedbackAction::PickOption(1), Some(&h.field_src("q1")));
    std::fs::write(&h.page, format!("{QUESTIONS}External change")).unwrap();
    assert!(matches!(h.fb.copy_feedback(), ActionResult::Failed(_)));
    assert!(h.fb.has_unsaved());
    assert_eq!(h.clipboard.borrow().text, "");
}

const NESTED_CODE: &str = "1. one\n2. set it to:\n\n   ```\n   x\n   ```\n\n   after\n3. three\n";

fn items_of(doc: &Doc) -> &[ListItem] {
    let BlockKind::List { items, .. } = &doc.blocks[0].kind else {
        panic!("a list leads the document");
    };
    items
}

#[test]
fn should_save_the_comment_inside_the_item_when_it_is_about_nested_code() {
    let mut h = harness(NESTED_CODE, true);
    let code = items_of(&h.doc)[1].blocks[1].src.clone();
    h.fb.act(FeedbackAction::OpenComment, Some(&code));
    h.say(EditorEvent::Save("why?".into()));
    h.say(EditorEvent::Quit { discard: false });
    assert_eq!(h.fb.write(), ActionResult::Done("Saved".into()));
    let written = std::fs::read_to_string(&h.page).unwrap();
    let doc = parse(&written, Mode::File, &Settings::default());
    assert_eq!(doc.blocks.len(), 1, "{written}");
    let items = items_of(&doc);
    assert_eq!(items.len(), 3, "{written}");
    let blocks = &items[1].blocks;
    assert_eq!(blocks.len(), 4, "{written}");
    assert!(matches!(blocks[1].kind, BlockKind::Code { .. }));
    assert!(
        matches!(&blocks[2].kind, BlockKind::Annotation { text, target, .. }
            if text.trim() == "why?" && *target == blocks[1].src),
        "{written}"
    );
}

#[test]
fn should_show_the_box_and_the_comment_under_the_code_when_it_is_nested() {
    let mut h = harness(NESTED_CODE, false);
    let code = items_of(&h.doc)[1].blocks[1].src.clone();
    let base = h.doc.blocks.clone();
    let mut doc = h.doc.clone();
    h.fb.act(FeedbackAction::OpenComment, Some(&code));
    doc.blocks = h.fb.overlay(&base);
    let boxed = items_of(&doc)[1].blocks[2].src.clone();
    assert_eq!(h.fb.box_src(), Some(boxed));
    h.say(EditorEvent::Save("why?".into()));
    h.say(EditorEvent::Quit { discard: false });
    doc.blocks = h.fb.overlay(&base);
    assert_eq!(doc.blocks.len(), 1);
    let blocks = &items_of(&doc)[1].blocks;
    assert_eq!(blocks.len(), 4);
    assert!(matches!(h.fb.classify(&blocks[2].src), StopRef::Comment(_)));
}

#[test]
fn should_show_one_comment_when_an_item_is_only_code() {
    let mut h = harness("- a\n- ```\n  x\n  ```\n", false);
    let code = items_of(&h.doc)[1].blocks[0].src.clone();
    let base = h.doc.blocks.clone();
    h.fb.act(FeedbackAction::OpenComment, Some(&code));
    h.say(EditorEvent::Save("why?".into()));
    h.say(EditorEvent::Quit { discard: false });
    let mut doc = h.doc.clone();
    doc.blocks = h.fb.overlay(&base);
    assert_eq!(items_of(&doc)[1].blocks.len(), 2);
}
