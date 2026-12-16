//! Replies, comments, the editor box and delivery, headless: the page is
//! driven with key presses, the editor is either scripted or a real nvim.

mod common;

use common::{assert_matches_snapshot, fixture, shot};
use limpid_core::{
    doc::{AnnotationKind, BlockKind},
    replies::{AgentReplies, sidecar_path},
    settings::Settings,
    transport::{Handoff, Scheme},
};
use limpid_view::{
    editor::{BoxKind, EditorConfig, EditorError, EditorEvent, Grid},
    feedback::{
        Feedback,
        boxes::{EditorPort, EditorSpawner},
    },
    nav::{CloseKind, UNSAVED_REFUSAL, keymap::KeyInput},
    page::{Closer, DocPage},
    window::Page,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};
use winit::{
    event::ElementState,
    keyboard::{Key, ModifiersState, NamedKey},
};

limpid_testkit::stub!();

#[derive(Default)]
struct Script {
    opened: Vec<(String, BoxKind)>,
    inputs: Vec<String>,
    events: VecDeque<EditorEvent>,
    cursor: Option<(u16, u16)>,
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
    fn resize(&mut self, _cols: u16, _rows: u16) {}
    fn poll(&mut self) -> Vec<EditorEvent> {
        let mut script = self.script.borrow_mut();
        if let Some(cursor) = script.cursor.take() {
            self.grid.cursor = cursor;
        }
        script.events.drain(..).collect()
    }
    fn grid(&self) -> &Grid {
        &self.grid
    }
    fn is_running(&mut self) -> bool {
        true
    }
}

struct Closes(Rc<Cell<Option<CloseKind>>>);

impl Closer for Closes {
    fn close(&self, kind: CloseKind) -> bool {
        self.0.set(Some(kind));
        true
    }
}

struct World {
    dir: PathBuf,
    file: PathBuf,
    page: DocPage,
    script: Rc<RefCell<Script>>,
    closed: Rc<Cell<Option<CloseKind>>>,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Point this process's clipboard at a scratch file, so cuts and copies
/// neither need a display nor touch the user's real clipboard.
fn use_scratch_clipboard() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let file = std::env::temp_dir().join(format!(
            "limpid-feedback-it-{}-clipboard",
            std::process::id()
        ));
        limpid_platform::clipboard::configure(limpid_platform::clipboard::Commands {
            copy: stub(&format!("cat={}", file.display())).shell_line(),
            paste: format!("cat '{}'", file.display()),
        });
    });
}

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("limpid-feedback-it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Sends are logged under the test's own directory, never the user's.
fn log_paths(dir: &std::path::Path) -> limpid_core::paths::Paths {
    limpid_core::paths::Paths {
        data: Some(dir.join("data")),
        ..limpid_core::paths::Paths::default()
    }
}

fn fake_spawner(script: &Rc<RefCell<Script>>) -> EditorSpawner {
    let script = script.clone();
    Box::new(move |_config: &EditorConfig| {
        Ok(Box::new(Fake {
            script: script.clone(),
            grid: Grid::new(60, 8),
        }) as Box<dyn EditorPort>)
    })
}

fn world(name: &str, file_backed: bool, settings: &str, spawner: Option<EditorSpawner>) -> World {
    world_from(
        name,
        &fixture("questions.md"),
        file_backed,
        settings,
        spawner,
    )
}

fn world_from(
    name: &str,
    source: &str,
    file_backed: bool,
    settings: &str,
    spawner: Option<EditorSpawner>,
) -> World {
    use_scratch_clipboard();
    let dir = scratch(name);
    let file = dir.join("questions.md");
    std::fs::write(&file, source).unwrap();
    let settings = Settings::parse(settings).unwrap();
    let script = Rc::new(RefCell::new(Script::default()));
    let handoff = Handoff {
        path: file.clone(),
        theme: Scheme::Dark,
        source: file_backed.then(|| file.clone()),
        source_hash: None,
        source_backed: false,
        args: Vec::new(),
        cwd: None,
    };
    let closed = Rc::new(Cell::new(None));
    let page = DocPage::open(&file, &settings, Scheme::Dark, common::fonts()).unwrap();
    let title = page.title();
    let spawner = spawner.unwrap_or_else(|| fake_spawner(&script));
    let feedback = Feedback::new(handoff, title, &settings)
        .with_spawner(spawner)
        .with_paths(log_paths(&dir));
    let mut page = page
        .with_feedback(feedback)
        .with_closer(Box::new(Closes(closed.clone())));
    paint(&mut page);
    World {
        dir,
        file,
        page,
        script,
        closed,
    }
}

fn paint(page: &mut DocPage) -> Vec<u32> {
    let (width, height) = (900u32, 700u32);
    let mut pixels = vec![0u32; (width * height) as usize];
    page.paint(
        &mut limpid_view::paint::Canvas::new(&mut pixels, width, height),
        1.0,
    );
    pixels
}

#[test]
fn e_edits_only_the_focused_block_and_returns_focus_to_its_replacement() {
    let mut world = world_from(
        "edit-block",
        "# Title\n\nOriginal *wording*.\n\nLeave this alone.\n",
        true,
        "",
        None,
    );
    world.press("j");
    world.press("e");
    assert_eq!(
        world.script.borrow().opened.last(),
        Some(&("Original *wording*.".into(), BoxKind::Block))
    );
    world.say(EditorEvent::Save("Improved **wording**.".into()));
    world.say(EditorEvent::Quit { discard: false });
    let expected = "# Title\n\nImproved **wording**.\n\nLeave this alone.\n";
    assert_eq!(std::fs::read_to_string(&world.file).unwrap(), expected);
    assert_eq!(world.page.doc().source, expected);
    assert!(!world.page.box_open());
    let stop = world
        .page
        .nav()
        .cursor()
        .stop(world.page.layout().unwrap())
        .unwrap();
    assert_eq!(
        world.page.doc().source[stop.src].trim(),
        "Improved **wording**."
    );
    assert!(world.annotations().is_empty());
}

#[test]
fn edit_only_pages_review_export_and_submit_the_diff_as_an_edit() {
    for file_backed in [false, true] {
        let name = format!("edit-submission-{file_backed}");
        let dir =
            std::env::temp_dir().join(format!("limpid-feedback-it-{}-{name}", std::process::id()));
        let output = dir.join("submitted.txt");
        let config = stub_reply_settings(&format!("cat={}", output.display()));
        let mut world = world_from(
            &name,
            "original wording\n\nuntouched\n",
            file_backed,
            &config,
            None,
        );
        world.press("e");
        world.say(EditorEvent::Save("revised wording".into()));
        world.say(EditorEvent::Quit { discard: false });
        let saved = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
        assert!(saved.has_feedback());
        assert!(saved.replies.is_empty() && saved.comments.is_empty());
        assert_eq!(saved.edits.len(), 1);
        assert_eq!(saved.edits[0].before, "original wording\n");
        assert_eq!(saved.edits[0].after, "revised wording\n");
        // Reopen from disk: the edit marker and original wording survive.
        let settings = Settings::parse(&config).unwrap();
        let handoff = Handoff {
            path: world.file.clone(),
            theme: Scheme::Dark,
            source: file_backed.then(|| world.file.clone()),
            source_hash: None,
            source_backed: false,
            args: Vec::new(),
            cwd: None,
        };
        let reopened =
            DocPage::open(&world.file, &settings, Scheme::Dark, common::fonts()).unwrap();
        let feedback = Feedback::new(handoff, reopened.title(), &settings)
            .with_spawner(fake_spawner(&world.script))
            .with_paths(log_paths(&world.dir));
        assert!(feedback.has_edits());
        world.page = reopened
            .with_feedback(feedback)
            .with_closer(Box::new(Closes(world.closed.clone())));
        paint(&mut world.page);
        world.press("S");
        assert!(
            world.page.review_open(),
            "edits alone are reviewable feedback"
        );
        world.press("escape");
        world.command("export");
        let exported =
            std::fs::read_to_string(format!("{}.feedback.md", world.file.display())).unwrap();
        assert!(
            exported
                .contains("User edits (already saved in the viewer's copy; diffs in save order):")
        );
        assert!(exported.contains("-original wording\n+revised wording\n"));
        world.command("wq");
        let message = std::fs::read_to_string(&output).unwrap();
        assert!(message.contains("User edits"), "{message}");
        assert!(message.contains("```diff\n"), "{message}");
        assert!(
            message.contains("-original wording\n+revised wording\n"),
            "{message}"
        );
        assert_eq!(world.closed.get(), Some(CloseKind::Window));
    }
}

#[test]
fn undoing_a_block_edit_removes_its_diff_before_sending() {
    let dir = scratch("undo-block");
    let output = dir.join("submitted.txt");
    let config = stub_reply_settings(&format!("cat={}", output.display()));
    let mut world = world_from(
        "undo-block-page",
        "original wording\n\nuntouched\n",
        true,
        &config,
        None,
    );
    world.press("e");
    world.say(EditorEvent::Save("revised wording".into()));
    world.say(EditorEvent::Quit { discard: false });
    assert_eq!(
        std::fs::read_to_string(&world.file).unwrap(),
        "revised wording\n\nuntouched\n"
    );
    world.press("u");
    assert_eq!(
        std::fs::read_to_string(&world.file).unwrap(),
        "original wording\n\nuntouched\n"
    );
    world.command("wq");
    assert_eq!(world.closed.get(), Some(CloseKind::Window));
    assert!(!output.exists(), "the undone diff must not be sent");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn comment_saves_preserve_the_edit_journal() {
    for file_backed in [false, true] {
        let mut world = world_from(
            &format!("edit-then-comment-{file_backed}"),
            "original\n\nuntouched\n",
            file_backed,
            "",
            None,
        );
        world.press("e");
        world.say(EditorEvent::Save("revised".into()));
        world.say(EditorEvent::Quit { discard: false });
        world.press("j");
        world.press("c");
        world.say(EditorEvent::Save("comment on untouched".into()));
        world.say(EditorEvent::Quit { discard: false });
        world.command("w");
        let saved = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
        assert_eq!(saved.edits.len(), 1);
        assert_eq!(saved.edits[0].before, "original\n");
        assert_eq!(saved.edits[0].after, "revised\n");
    }
}

#[test]
fn reverting_a_block_edit_preserves_comments_that_move_back_to_their_original_keys() {
    let mut world = world_from(
        "edit-revert-comments",
        "original\n\nuntouched\n",
        false,
        "",
        None,
    );
    world.press("j");
    world.press("c");
    world.say(EditorEvent::Save("keep this comment".into()));
    world.say(EditorEvent::Quit { discard: false });
    world.command("w");
    world.press("g");
    world.press("g");
    world.press("e");
    world.say(EditorEvent::Save("a much longer revision".into()));
    world.say(EditorEvent::Quit { discard: false });
    world.press("e");
    world.say(EditorEvent::Save("original".into()));
    world.say(EditorEvent::Quit { discard: false });
    world.command("w");
    let saved = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
    assert!(saved.edits.is_empty(), "the source edit was reverted");
    assert_eq!(saved.comments.len(), 1);
    assert_eq!(
        saved.comments.values().next().unwrap().text,
        "keep this comment"
    );
}

#[test]
fn block_editing_retains_code_fences_list_markers_and_crlf_endings() {
    let cases = [
        (
            "```rust\nold();\n```\n\nafter\n",
            "```rust\nold();\n```",
            "```rust\nnew();\n```",
            "```rust\nnew();\n```\n\nafter\n",
            0,
        ),
        (
            "- old wording\n- untouched\n",
            "old wording",
            "new wording\ncontinued",
            "- new wording\n  continued\n- untouched\n",
            0,
        ),
        (
            "- outer\n  - old wording\n  - untouched\n",
            "old wording",
            "new wording\ncontinued",
            "- outer\n  - new wording\n    continued\n  - untouched\n",
            1,
        ),
        (
            "old wording\r\n\r\nuntouched\r\n",
            "old wording",
            "new wording\ncontinued",
            "new wording\r\ncontinued\r\n\r\nuntouched\r\n",
            0,
        ),
    ];
    for (index, (source, initial, revised, expected, moves)) in cases.into_iter().enumerate() {
        let mut world = world_from(&format!("block-format-{index}"), source, true, "", None);
        for _ in 0..moves {
            world.press("j");
        }
        world.press("e");
        assert_eq!(
            world.script.borrow().opened.last(),
            Some(&(initial.into(), BoxKind::Block)),
            "case {index}"
        );
        world.say(EditorEvent::Save(revised.into()));
        world.say(EditorEvent::Quit { discard: false });
        assert_eq!(
            std::fs::read_to_string(&world.file).unwrap(),
            expected,
            "case {index}"
        );
        assert!(!world.page.box_open());
    }
}

#[test]
fn discarding_a_block_edit_leaves_the_markdown_unchanged() {
    let source = "original\n\nuntouched\n";
    let mut world = world_from("block-discard", source, true, "", None);
    world.press("e");
    world.say(EditorEvent::Quit { discard: true });
    assert_eq!(std::fs::read_to_string(&world.file).unwrap(), source);
    assert_eq!(world.page.doc().source, source);
    assert!(!world.page.box_open());
}

#[test]
fn a_stale_block_save_preserves_the_file_and_reopens_the_unsaved_wording() {
    let mut world = world_from("block-stale", "original\n", true, "", None);
    world.press("e");
    std::fs::write(&world.file, "edited elsewhere\n").unwrap();
    // A watcher may replace the page before the editor sends its save.
    world.page.replace_source("edited elsewhere\n");
    world.say(EditorEvent::Save("my revised wording".into()));
    assert_eq!(
        world.script.borrow().opened.len(),
        1,
        "wait for the old buffer's quit before reopening"
    );
    world.say(EditorEvent::Quit { discard: false });
    assert_eq!(
        std::fs::read_to_string(&world.file).unwrap(),
        "edited elsewhere\n"
    );
    assert!(world.page.box_open());
    assert_eq!(
        world.script.borrow().opened.last(),
        Some(&("my revised wording".into(), BoxKind::Block))
    );
    assert!(
        world
            .script
            .borrow()
            .inputs
            .iter()
            .any(|input| input.contains("setlocal modified"))
    );
    world.say(EditorEvent::Quit { discard: true });
    assert!(!world.page.box_open());
}

#[test]
fn block_edits_rebase_pending_comments_before_a_file_save() {
    let mut world = world_from(
        "block-pending-comment",
        "one\n\ntwo\n\nthree\n",
        true,
        "",
        None,
    );
    world.press("j");
    world.press("c");
    world.say(EditorEvent::Save("note on two".into()));
    world.say(EditorEvent::Quit { discard: false });
    world.press("g");
    world.press("g");
    world.press("e");
    world.say(EditorEvent::Save("one revised\n\nextra paragraph".into()));
    world.say(EditorEvent::Quit { discard: false });
    world.command("w");
    let saved = std::fs::read_to_string(&world.file).unwrap();
    assert!(saved.contains("one revised\n\nextra paragraph"));
    let note = saved.find("note on two").unwrap();
    assert!(
        saved.find("two\n").unwrap() < note && note < saved.find("three\n").unwrap(),
        "{saved}"
    );
    assert_eq!(
        world.annotations(),
        vec![(AnnotationKind::Comment, "note on two".into())]
    );
}

#[test]
fn editing_cached_markdown_rekeys_saved_sidecar_comments() {
    let mut world = world_from("block-sidecar", "one\n\ntwo\n\nthree\n", false, "", None);
    world.press("j");
    world.press("c");
    world.say(EditorEvent::Save("note on two".into()));
    world.say(EditorEvent::Quit { discard: false });
    world.command("w");
    let old = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
    let old_key = old.comments.keys().next().unwrap().clone();
    world.press("g");
    world.press("g");
    world.press("e");
    world.say(EditorEvent::Save("one revised\n\nextra paragraph".into()));
    world.say(EditorEvent::Quit { discard: false });
    world.command("w");
    let saved = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
    assert_eq!(saved.comments.len(), 1);
    assert!(!saved.comments.contains_key(&old_key));
    let comment = saved.comments.values().next().unwrap();
    assert_eq!(comment.text, "note on two");
    assert_eq!(comment.quote, "two");
    assert_eq!(comment.start_line, 5);
    assert_eq!(
        std::fs::read_to_string(&world.file).unwrap(),
        "one revised\n\nextra paragraph\n\ntwo\n\nthree\n"
    );
}

#[test]
fn a_real_nvim_can_rewrite_a_focused_block_with_wq() {
    if std::process::Command::new("nvim")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let mut world = world_from(
        "block-real-nvim",
        "old wording\n\nuntouched\n",
        true,
        "[editor]\ninit = 'clean'\n",
        Some(limpid_view::feedback::boxes::nvim_spawner()),
    );
    world.press("e");
    for ch in "ggcGnew wording".chars() {
        let text = ch.to_string();
        let key = if ch == ' ' {
            Key::Named(NamedKey::Space)
        } else {
            Key::Character(text.as_str().into())
        };
        world
            .page
            .editor_key(&key, Some(&text), ModifiersState::empty());
    }
    world
        .page
        .editor_key(&Key::Named(NamedKey::Escape), None, ModifiersState::empty());
    for ch in ":wq".chars() {
        let text = ch.to_string();
        world.page.editor_key(
            &Key::Character(text.as_str().into()),
            Some(&text),
            ModifiersState::empty(),
        );
    }
    world
        .page
        .editor_key(&Key::Named(NamedKey::Enter), None, ModifiersState::empty());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while world.page.box_open() && std::time::Instant::now() < deadline {
        world.page.tick();
        paint(&mut world.page);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!world.page.box_open());
    assert_eq!(
        std::fs::read_to_string(&world.file).unwrap(),
        "new wording\n\nuntouched\n"
    );
}

impl World {
    fn press(&mut self, key: &str) -> bool {
        let changed = self.page.handle_input(&KeyInput::named(key));
        self.settle();
        paint(&mut self.page);
        changed
    }

    /// Tick as the window does until no send waits on its worker.
    fn settle(&mut self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while self
            .page
            .feedback()
            .is_some_and(|feedback| feedback.push_in_flight())
        {
            assert!(
                std::time::Instant::now() < deadline,
                "a send never answered"
            );
            std::thread::sleep(Duration::from_millis(5));
            self.page.tick();
        }
    }

    fn type_line(&mut self, text: &str) {
        for character in text.chars() {
            let name = if character == ' ' {
                "space".to_owned()
            } else {
                character.to_string()
            };
            self.press(&name);
        }
    }

    fn command(&mut self, line: &str) {
        self.press(":");
        self.type_line(line);
        self.press("enter");
        self.act_as_window();
    }

    fn act_as_window(&mut self) {
        common::act_as_window(&mut self.page);
        self.settle();
        paint(&mut self.page);
    }

    fn field(&mut self, number: usize) {
        // The title, the paragraph and the questions heading come first.
        for _ in 0..number + 2 {
            self.press("j");
        }
    }

    fn say(&mut self, event: EditorEvent) {
        self.script.borrow_mut().events.push_back(event);
        self.page.tick();
        self.settle();
        paint(&mut self.page);
    }

    fn annotations(&self) -> Vec<(AnnotationKind, String)> {
        self.page
            .doc()
            .blocks
            .iter()
            .filter_map(|block| match &block.kind {
                BlockKind::Annotation { kind, text, .. } => Some((*kind, text.clone())),
                _ => None,
            })
            .collect()
    }

    fn flash(&self) -> String {
        self.page.nav().status_view(self.page.elapsed_ms()).message
    }
}

#[test]
fn should_match_the_snapshot_when_questions_have_numbered_options() {
    let mut world = world("snap", false, "", None);
    let image = shot(&mut world.page, 900, 600, 1.0);
    assert_matches_snapshot(&image, "questions-fields");
}

#[test]
fn should_match_the_snapshot_when_an_option_is_picked_and_a_comment_is_pending() {
    let mut world = world("snap-picked", false, "", None);
    world.field(1);
    world.press("2");
    world.press("k");
    world.press("k");
    world.press("c");
    world.say(EditorEvent::Save("Say which store matters here.".into()));
    world.say(EditorEvent::Quit { discard: false });
    let image = shot(&mut world.page, 900, 600, 1.0);
    assert_matches_snapshot(&image, "questions-answered");
}

#[test]
fn should_show_the_reply_under_the_question_when_a_digit_picks_an_option() {
    let mut world = world("pick", false, "", None);
    world.field(1);
    assert!(world.press("2"));
    assert_eq!(
        world.annotations(),
        [(AnnotationKind::Reply, "Postgres, shared".to_owned())]
    );
    assert!(world.flash().contains("q1"), "{}", world.flash());
}

#[test]
fn should_treat_a_digit_as_a_count_when_the_question_has_no_options() {
    let mut world = world("count", false, "", None);
    world.field(2);
    world.press("1");
    assert!(world.annotations().is_empty());
}

#[test]
fn should_refuse_q_with_a_pending_reply_and_send_once_after_w() {
    let delivered = scratch("quit-send").join("message.txt");
    let settings = stub_reply_settings(&format!("cat={}", delivered.display()));
    let mut world = world("quit-send", false, &settings, None);
    world.field(1);
    world.press("1");
    world.command("q");
    assert_eq!(world.closed.get(), None, "unsaved: :q refuses");
    assert_eq!(world.flash(), UNSAVED_REFUSAL);
    assert!(!delivered.exists(), "a refused close sends nothing");
    world.command("w");
    world.command("q");
    assert_eq!(world.closed.get(), Some(CloseKind::Window));
    let message = std::fs::read_to_string(&delivered).unwrap();
    assert!(
        message.contains("q1: SQLite, one file per workspace"),
        "{message}"
    );
    assert!(
        sidecar_path(&world.file).exists(),
        "saved before it was sent"
    );
    let _ = std::fs::remove_dir_all(delivered.parent().unwrap());
}

#[test]
fn should_save_and_send_when_the_window_close_button_is_used() {
    let delivered = scratch("close-send").join("message.txt");
    let settings = stub_reply_settings(&format!("cat={}", delivered.display()));
    let mut world = world("close-send", false, &settings, None);
    world.field(1);
    world.press("2");
    world.page.close_requested();
    world.settle();
    assert_eq!(world.closed.get(), Some(CloseKind::Window));
    let message = std::fs::read_to_string(&delivered).unwrap();
    assert!(message.contains("q1: Postgres, shared"), "{message}");
    assert!(sidecar_path(&world.file).exists());
    let _ = std::fs::remove_dir_all(delivered.parent().unwrap());
}

#[test]
fn should_write_the_open_box_before_sending_on_window_close() {
    let delivered = scratch("close-box").join("message.txt");
    let settings = stub_reply_settings(&format!("cat={}", delivered.display()));
    let mut world = world("close-box", false, &settings, None);
    world.field(1);
    world.press("enter");
    world.page.close_requested();
    assert!(world.page.box_open());
    assert_eq!(world.closed.get(), None, "the box is written first");
    assert!(
        world
            .script
            .borrow()
            .inputs
            .iter()
            .any(|keys| keys.contains(":w<CR>"))
    );
    world.say(EditorEvent::Save("Files, because they are simple.".into()));
    world.say(EditorEvent::Quit { discard: false });
    assert!(!world.page.box_open());
    assert_eq!(world.closed.get(), Some(CloseKind::Window));
    let message = std::fs::read_to_string(&delivered).unwrap();
    assert!(
        message.contains("q1: Files, because they are simple."),
        "{message}"
    );
    let _ = std::fs::remove_dir_all(delivered.parent().unwrap());
}

#[test]
fn should_close_and_leave_nothing_behind_when_quitting_with_force() {
    let mut world = world("force", false, "", None);
    world.field(1);
    world.press("1");
    world.command("q!");
    assert_eq!(world.closed.get(), Some(CloseKind::Window));
    assert!(!sidecar_path(&world.file).exists());
}

#[test]
fn should_write_the_sidecar_when_the_page_saves_with_w() {
    // Deliver to a file, not the default command, which needs a display
    // for the clipboard.
    let delivered = scratch("save-delivered").join("message.txt");
    let settings = stub_reply_settings(&format!("cat={}", delivered.display()));
    let mut world = world("save", false, &settings, None);
    world.field(1);
    world.press("1");
    world.command("w");
    assert_eq!(world.closed.get(), None);
    let saved = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
    assert_eq!(saved.replies["q1"], "SQLite, one file per workspace");
    world.command("q");
    assert_eq!(
        world.closed.get(),
        Some(CloseKind::Window),
        "nothing unsaved now"
    );
}

#[test]
fn should_write_the_reply_into_the_file_when_the_page_is_a_markdown_file() {
    let mut world = world("file", true, "", None);
    world.field(1);
    world.press("2");
    world.command("w");
    let written = std::fs::read_to_string(&world.file).unwrap();
    assert!(written.contains("limpid reply q1"), "{written}");
    assert!(written.contains("Postgres, shared"), "{written}");
    assert_eq!(
        world.annotations(),
        [(AnnotationKind::Reply, "Postgres, shared".to_owned())],
        "the saved reply now comes from the file"
    );
}

#[test]
fn should_deliver_and_close_when_writing_and_quitting() {
    let delivered = scratch("delivered-out").join("message.txt");
    let settings = stub_reply_settings(&format!("cat={}", delivered.display()));
    let mut world = world("send", false, &settings, None);
    world.field(1);
    world.press("1");
    world.command("wq");
    let message = std::fs::read_to_string(&delivered).unwrap();
    assert!(
        message.contains("q1: SQLite, one file per workspace"),
        "{message}"
    );
    assert_eq!(world.closed.get(), Some(CloseKind::Window));
    assert!(
        sidecar_path(&world.file).exists(),
        "saved before it was sent"
    );
    let _ = std::fs::remove_dir_all(delivered.parent().unwrap());
}

#[test]
fn should_stay_open_say_not_sent_and_close_unsent_on_q_when_delivery_fails() {
    let mut world = world("sendfail", false, "[reply]\ncommand = \"exit 7\"\n", None);
    world.field(1);
    world.press("1");
    world.command("wq");
    assert_eq!(world.closed.get(), None, "the page stays open");
    assert!(
        world.flash().starts_with("Not sent, kept on disk"),
        "{}",
        world.flash()
    );
    let notice = world.page.feedback().unwrap().notice().unwrap();
    assert_eq!(notice.text, "disconnected from agent session");
    assert!(sidecar_path(&world.file).exists());
    world.command("q");
    assert_eq!(world.closed.get(), Some(CloseKind::Window));
    assert!(sidecar_path(&world.file).exists(), "the feedback stays");
}

#[test]
fn should_close_after_wq_when_there_is_no_feedback_to_send() {
    let mut world = world("nothing", false, "", None);
    world.command("wq");
    assert_eq!(world.closed.get(), Some(CloseKind::Window));
    assert!(world.flash().contains("no feedback"), "{}", world.flash());
}

#[test]
fn should_review_the_message_and_send_it_on_ctrl_enter_when_s_is_pressed() {
    let delivered = scratch("review-out").join("message.txt");
    let settings = stub_reply_settings(&format!("cat={}", delivered.display()));
    let mut world = world("review", false, &settings, None);
    world.press("shift+s");
    assert!(!world.page.review_open(), "nothing to review yet");
    world.field(1);
    world.press("2");
    world.press("shift+s");
    assert!(world.page.review_open());
    world.press("j");
    assert!(world.page.review_open(), "scrolling keeps it open");
    world.press("escape");
    assert!(!world.page.review_open());
    assert!(!delivered.exists(), "dismissing sends nothing");
    world.press("shift+s");
    world.press("enter");
    assert!(world.page.review_open(), "plain enter does not send");
    world.press("ctrl+enter");
    assert!(!world.page.review_open());
    let message = std::fs::read_to_string(&delivered).unwrap();
    assert!(message.contains("q1: Postgres, shared"), "{message}");
    assert_eq!(world.closed.get(), Some(CloseKind::Window));
    let _ = std::fs::remove_dir_all(delivered.parent().unwrap());
}

#[test]
fn should_not_move_the_page_while_the_review_is_open() {
    let mut world = world("reviewlock", false, "", None);
    world.field(1);
    world.press("1");
    world.press("shift+s");
    let before = world.page.scroll();
    world.press("c");
    world.press("shift+g");
    assert_eq!(world.page.scroll(), before);
    assert!(!world.page.box_open());
}

#[test]
fn should_jump_to_the_first_unanswered_question_when_shift_q_is_pressed() {
    let mut world = world("unanswered", false, "", None);
    world.field(1);
    world.press("1");
    world.press("shift+g");
    world.press("shift+q");
    let focused = world.page.nav().cursor().src.clone().unwrap();
    let source = &world.page.doc().source;
    assert!(
        source[focused].contains("How long"),
        "q2 is the first unanswered"
    );
}

#[test]
fn should_open_the_reply_box_and_route_every_key_to_the_editor_when_enter_is_pressed() {
    let mut world = world("box", false, "", None);
    world.field(1);
    let before = paint(&mut world.page);
    world.press("enter");
    assert!(world.page.box_open());
    assert_eq!(
        world.script.borrow().opened,
        [(String::new(), BoxKind::Reply)]
    );
    assert_ne!(
        before,
        paint(&mut world.page),
        "the box takes room on the page"
    );
    // Page keys are not page keys now: j must reach the editor, not the cursor.
    let cursor = world.page.nav().cursor().src.clone();
    let none = ModifiersState::empty();
    world
        .page
        .editor_key(&Key::Character("j".into()), Some("j"), none);
    world
        .page
        .editor_key(&Key::Character("<".into()), Some("<"), none);
    world
        .page
        .editor_key(&Key::Named(NamedKey::Escape), None, none);
    world.page.editor_key(
        &Key::Character("d".into()),
        Some("d"),
        ModifiersState::CONTROL,
    );
    assert_eq!(
        world.script.borrow().inputs,
        ["j", "<lt>", "<Esc>", "<C-d>"]
    );
    assert_eq!(world.page.nav().cursor().src, cursor);
    assert!(!world.press(":"), "the page command line is unreachable");
    assert!(world.page.box_open());
}

#[test]
fn should_flash_editor_open_and_keep_one_box_when_enter_is_pressed_twice() {
    let mut world = world("onebox", false, "", None);
    world.field(1);
    world.press("enter");
    assert!(!world.page.box_open() || world.script.borrow().opened.len() == 1);
    let none = ModifiersState::empty();
    world
        .page
        .editor_key(&Key::Named(NamedKey::Enter), None, none);
    assert_eq!(world.script.borrow().opened.len(), 1);
}

#[test]
fn should_show_the_saved_text_and_return_to_the_page_when_the_editor_saves_and_quits() {
    let mut world = world("roundtrip", false, "", None);
    world.field(1);
    world.press("enter");
    world.say(EditorEvent::Save("Neither: plain files.".into()));
    assert!(world.page.box_open(), ":w keeps the box open");
    world.say(EditorEvent::Quit { discard: false });
    assert!(!world.page.box_open());
    assert_eq!(
        world.annotations(),
        [(AnnotationKind::Reply, "Neither: plain files.".to_owned())]
    );
    let focused = world.page.nav().cursor().src.clone().unwrap();
    assert!(
        world.page.doc().source[focused].contains("Which store"),
        "focus returns to the question"
    );
    world.press("j");
    world.press("k");
    world.command("w");
    let saved = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
    assert_eq!(saved.replies["q1"], "Neither: plain files.");
}

#[test]
fn should_force_close_the_box_when_ctrl_shift_q_is_pressed() {
    let mut world = world("force-close", false, "", None);
    world.field(1);
    world.press("enter");
    let modifiers = ModifiersState::CONTROL | ModifiersState::SHIFT;
    world
        .page
        .editor_key(&Key::Character("Q".into()), Some("Q"), modifiers);
    assert!(!world.page.box_open());
    assert!(
        world
            .script
            .borrow()
            .inputs
            .iter()
            .all(|keys| keys != "Q" && keys != "<C-Q>"),
        "the chord is not for nvim"
    );
}

#[test]
fn should_want_ticks_only_while_an_editor_exists() {
    let mut world = world("ticks", false, "", None);
    assert!(!world.page.wants_ticks());
    world.field(1);
    world.press("enter");
    assert!(world.page.wants_ticks());
    world.say(EditorEvent::Quit { discard: false });
    assert!(world.page.wants_ticks(), "the idle timer is still running");
}

#[test]
fn should_put_a_comment_on_any_block_when_c_is_pressed_and_remove_it_with_x() {
    let mut world = world("comment", false, "", None);
    world.press("c");
    assert_eq!(
        world.script.borrow().opened,
        [(String::new(), BoxKind::Comment)]
    );
    world.say(EditorEvent::Save("Too vague.".into()));
    world.say(EditorEvent::Quit { discard: false });
    assert_eq!(
        world.annotations(),
        [(AnnotationKind::Comment, "Too vague.".to_owned())]
    );
    world.press("j");
    assert!(
        world
            .page
            .doc()
            .source
            .get(world.page.nav().cursor().src.clone().unwrap())
            .is_some(),
        "the cursor rests on the comment"
    );
    world.press("k");
    world.press("x");
    assert!(world.annotations().is_empty(), "removed from the page");
    world.command("w");
    let saved = AgentReplies::load(&sidecar_path(&world.file));
    assert!(saved.is_ok_and(|saved| saved.comments.is_empty()));
}

#[test]
fn should_keep_a_comment_on_a_list_item_inside_the_item_when_o_is_pressed() {
    let mut world = world_from("item", "- one\n- two\n", false, "", None);
    world.press("o");
    assert_eq!(
        world.script.borrow().opened,
        [(String::new(), BoxKind::Comment)]
    );
    world.say(EditorEvent::Save("About one.".into()));
    world.say(EditorEvent::Quit { discard: false });
    assert_eq!(world.page.doc().blocks.len(), 1, "still one list");
    let BlockKind::List { items, .. } = &world.page.doc().blocks[0].kind else {
        panic!("not a list");
    };
    assert_eq!(items.len(), 2, "the comment is not a list element");
    assert!(matches!(
        items[0].blocks.last().map(|block| &block.kind),
        Some(BlockKind::Annotation {
            kind: AnnotationKind::Comment,
            ..
        })
    ));
    let on_comment = world.page.nav().cursor().src.clone().unwrap();
    assert_eq!(on_comment.start, on_comment.end, "the comment is the stop");
    world.press("j");
    let on_second = world.page.nav().cursor().src.clone().unwrap();
    assert!(
        on_second.start > on_comment.start,
        "the next stop is item two"
    );
    world.press("k");
    assert_eq!(world.page.nav().cursor().src.clone().unwrap(), on_comment);
}

/// The real thing: nvim embedded, a comment typed, saved with `:wq`, then the
/// page saved. Skipped when nvim is not installed.
#[test]
fn should_write_the_sidecar_when_a_comment_is_typed_in_a_real_nvim() {
    if std::process::Command::new("nvim")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: nvim is not installed");
        return;
    }
    let mut world = world(
        "nvim",
        false,
        "[editor]\ninit = 'clean'\n",
        Some(limpid_view::feedback::boxes::nvim_spawner()),
    );
    world.press("j");
    world.press("c");
    assert!(world.page.box_open());
    let none = ModifiersState::empty();
    for character in "needs an example".chars() {
        let text = character.to_string();
        let key = if character == ' ' {
            Key::Named(NamedKey::Space)
        } else {
            Key::Character(text.as_str().into())
        };
        world.page.editor_key(&key, Some(&text), none);
    }
    world
        .page
        .editor_key(&Key::Named(NamedKey::Escape), None, none);
    for character in ":wq".chars() {
        let text = character.to_string();
        world
            .page
            .editor_key(&Key::Character(text.as_str().into()), Some(&text), none);
    }
    world
        .page
        .editor_key(&Key::Named(NamedKey::Enter), None, none);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while world.page.box_open() && std::time::Instant::now() < deadline {
        world.page.tick();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!world.page.box_open(), "nvim closed the box");
    paint(&mut world.page);
    world.command("w");
    let saved = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
    assert_eq!(saved.comments.len(), 1, "{saved:?}");
    let comment = saved.comments.values().next().unwrap();
    assert_eq!(comment.text, "needs an example");
    assert!(
        comment.quote.starts_with("We need somewhere"),
        "{}",
        comment.quote
    );
}

#[test]
fn should_edit_save_and_leave_a_reply_with_the_native_editor() {
    let mut world = world(
        "native",
        false,
        "",
        Some(limpid_view::feedback::boxes::native_spawner()),
    );
    world.field(1);
    world.press("enter");
    assert!(world.page.box_open());
    let none = ModifiersState::empty();
    for character in "native answer".chars() {
        let text = character.to_string();
        let key = if character == ' ' {
            Key::Named(NamedKey::Space)
        } else {
            Key::Character(text.as_str().into())
        };
        world.page.editor_key(&key, Some(&text), none);
    }
    world.page.tick();
    world.page.editor_key(
        &Key::Character("s".into()),
        Some("s"),
        ModifiersState::CONTROL,
    );
    world.page.tick();
    assert!(world.page.box_open(), "saving keeps the native box open");
    world
        .page
        .editor_key(&Key::Named(NamedKey::Escape), None, none);
    world.page.tick();
    assert!(!world.page.box_open(), "leaving closes the native box");
    world.press("j");
    world.command("w");
    let saved = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
    assert_eq!(saved.replies["q1"], "native answer");
}

fn click_at(page: &mut DocPage, position: (f32, f32)) {
    page.pointer(limpid_view::window::PointerEvent::Moved {
        x: position.0,
        y: position.1,
    });
    for state in [ElementState::Pressed, ElementState::Released] {
        page.pointer(limpid_view::window::PointerEvent::Button {
            button: winit::event::MouseButton::Left,
            state,
        });
        page.tick();
        paint(page);
    }
}

fn drag_to(page: &mut DocPage, from: (f32, f32), to: (f32, f32)) {
    page.pointer(limpid_view::window::PointerEvent::Moved {
        x: from.0,
        y: from.1,
    });
    page.pointer(limpid_view::window::PointerEvent::Button {
        button: winit::event::MouseButton::Left,
        state: ElementState::Pressed,
    });
    page.tick();
    page.pointer(limpid_view::window::PointerEvent::Moved { x: to.0, y: to.1 });
    page.pointer(limpid_view::window::PointerEvent::Button {
        button: winit::event::MouseButton::Left,
        state: ElementState::Released,
    });
    page.tick();
    paint(page);
}

fn box_cell(page: &DocPage, row: u16, column: u16) -> (f32, f32) {
    use limpid_view::{
        editor::paint::cell_size, layout::field::box_inner, text::Fonts, theme::Theme,
    };
    let layout = page.layout().unwrap();
    let src = page.feedback().unwrap().box_src().unwrap();
    let block = layout.blocks.iter().find(|block| block.src == src).unwrap();
    let outer = limpid_view::paint::Rect::new(
        layout.column_x + block.rect.x,
        block.rect.y - page.scroll(),
        block.rect.w,
        block.rect.h,
    );
    let inner = box_inner(outer, layout.scale());
    let theme = limpid_view::feedback::boxes::scaled_theme(
        &Theme::from_settings(&Settings::default(), Scheme::Dark),
        layout.scale(),
    );
    let (width, height) = cell_size(&mut Fonts::new(), &theme);
    (
        inner.x + (f32::from(column) + 0.5) * width,
        inner.y + (f32::from(row) + 0.5) * height,
    )
}

fn native_type(page: &mut DocPage, text: &str) {
    let none = ModifiersState::empty();
    for character in text.chars() {
        let text = character.to_string();
        let key = if character == ' ' {
            Key::Named(NamedKey::Space)
        } else {
            Key::Character(text.as_str().into())
        };
        page.editor_key(&key, Some(&text), none);
    }
    page.tick();
    paint(page);
}

fn native_save_and_quit(page: &mut DocPage) {
    page.editor_key(
        &Key::Character("s".into()),
        Some("s"),
        ModifiersState::CONTROL,
    );
    page.tick();
    page.editor_key(&Key::Named(NamedKey::Escape), None, ModifiersState::empty());
    page.tick();
    paint(page);
}

#[test]
fn should_open_a_reply_or_comment_in_place_when_it_is_clicked() {
    use winit::event::MouseButton;
    for (name, key, kind) in [
        ("click-reply", "enter", BoxKind::Reply),
        ("click-comment", "c", BoxKind::Comment),
    ] {
        let mut world = world_from(
            name,
            "# Title\n\nbody\n\n## Questions\n\n1. Which?\n   - Yes\n",
            false,
            "",
            None,
        );
        if key == "c" {
            world.press("j");
        } else {
            world.field(1);
        }
        world.press(key);
        world.say(EditorEvent::Save("saved text".into()));
        world.say(EditorEvent::Quit { discard: false });
        paint(&mut world.page);
        let index = world
            .page
            .doc()
            .blocks
            .iter()
            .position(|block| matches!(block.kind, BlockKind::Annotation { .. }))
            .unwrap();
        let layout = world.page.layout().unwrap();
        let rect = layout.blocks[index].rect;
        let position = (
            layout.column_x + rect.x + 10.0,
            rect.y + rect.h / 2.0 - world.page.scroll(),
        );
        world
            .page
            .pointer(limpid_view::window::PointerEvent::Moved {
                x: position.0,
                y: position.1,
            });
        world
            .page
            .pointer(limpid_view::window::PointerEvent::Button {
                button: MouseButton::Left,
                state: ElementState::Pressed,
            });
        assert!(world.page.box_open(), "{name}");
        assert_eq!(
            world.script.borrow().opened.last().map(|opened| opened.1),
            Some(kind),
            "{name}"
        );
    }
}

#[test]
fn should_place_the_cursor_select_a_drag_and_select_a_word_with_the_native_box_mouse() {
    use limpid_view::feedback::boxes::native_spawner;
    for (name, action, typed, expected) in [
        ("mouse-click", "click", "X", "Xone two"),
        ("mouse-drag", "drag", "X", "X two"),
        ("mouse-word", "word", "X", "one X"),
    ] {
        let mut world = world(name, false, "", Some(native_spawner()));
        world.field(1);
        world.press("enter");
        native_type(&mut world.page, "one two");
        match action {
            "click" => {
                let at = box_cell(&world.page, 0, 0);
                click_at(&mut world.page, at);
            }
            "drag" => {
                let from = box_cell(&world.page, 0, 0);
                let to = box_cell(&world.page, 0, 3);
                drag_to(&mut world.page, from, to);
            }
            _ => {
                let at = box_cell(&world.page, 0, 4);
                click_at(&mut world.page, at);
                click_at(&mut world.page, at);
            }
        }
        native_type(&mut world.page, typed);
        native_save_and_quit(&mut world.page);
        world.press("j");
        world.command("w");
        let saved = AgentReplies::load(&sidecar_path(&world.file)).unwrap();
        assert_eq!(saved.replies["q1"], expected, "{name}");
    }
}

#[test]
fn should_scroll_to_the_box_when_a_reply_box_opens_far_down_the_page() {
    let filler: String = (0..120)
        .map(|n| format!("Paragraph number {n}.\n\n"))
        .collect();
    let source = format!("# Long\n\n{filler}## Questions\n\n1. Which?\n   - A\n   - B\n");
    let mut world = world_from("scroll", &source, false, "", None);
    world.press("shift+g");
    assert!(world.page.scroll() > 0.0);
    let before = world.page.scroll();
    world.press("enter");
    assert!(world.page.box_open());
    paint(&mut world.page);
    let layout = world.page.layout().unwrap();
    let focused = world
        .page
        .nav()
        .cursor()
        .stop(layout)
        .expect("the box is a stop");
    let window_top = focused.rect.y - world.page.scroll();
    assert!(
        (0.0..700.0).contains(&window_top),
        "the box must be on screen: top {window_top} at scroll {} (was {before})",
        world.page.scroll()
    );
    assert!(
        world.page.doc().source.get(focused.src.clone()) == Some(""),
        "the cursor is on the added box, not the question"
    );
}

#[test]
fn should_scroll_as_a_comment_box_grows_near_the_bottom_of_the_window() {
    let filler: String = (0..40).map(|n| format!("Paragraph {n}.\n\n")).collect();
    let mut world = world_from("growing-comment", &filler, false, "", None);
    world.press("shift+g");
    world.press("c");
    assert!(world.page.box_open());
    paint(&mut world.page);
    let before = world.page.scroll();
    {
        let mut script = world.script.borrow_mut();
        script.cursor = Some((7, 0));
        script.events.push_back(EditorEvent::ContentRows(8));
    }
    world.page.tick();
    paint(&mut world.page);
    let stop = world
        .page
        .nav()
        .cursor()
        .stop(world.page.layout().unwrap())
        .unwrap();
    assert!(world.page.scroll() > before, "growth must scroll the page");
    assert!(
        stop.rect.bottom() - world.page.scroll() < 680.0,
        "the editor must remain above the status bar"
    );
    world
        .script
        .borrow_mut()
        .events
        .push_back(EditorEvent::ContentRows(200));
    world.page.tick();
    paint(&mut world.page);
    let stop = world
        .page
        .nav()
        .cursor()
        .stop(world.page.layout().unwrap())
        .unwrap();
    assert!(
        stop.rect.h <= 700.0 * 0.7 + 1.0,
        "long buffers fit within the viewport cap"
    );
    assert!(stop.rect.bottom() - world.page.scroll() < 680.0);
    let height = stop.rect.h;
    world
        .script
        .borrow_mut()
        .events
        .push_back(EditorEvent::Redraw);
    world.page.tick();
    paint(&mut world.page);
    let stop = world
        .page
        .nav()
        .cursor()
        .stop(world.page.layout().unwrap())
        .unwrap();
    assert_eq!(
        stop.rect.h, height,
        "a redraw cannot change the buffer height"
    );
}

#[test]
fn right_click_question_offers_answer_and_opens_the_reply_box() {
    let mut world = world_from(
        "menu-answer",
        "# Plan\n\nIntro.\n\n## Questions\n\n1. Which?\n   - Yes\n   - No\n",
        true,
        "",
        None,
    );
    let index = world
        .page
        .doc()
        .blocks
        .iter()
        .position(|block| matches!(block.kind, BlockKind::Field { .. }))
        .unwrap();
    let layout = world.page.layout().unwrap();
    let rect = layout.blocks[index].rect;
    let position = (layout.column_x + 10.0, rect.y + rect.h / 2.0);
    use limpid_view::window::PointerEvent;
    use winit::event::{ElementState, MouseButton};
    world.page.pointer(PointerEvent::Moved {
        x: position.0,
        y: position.1,
    });
    world.page.pointer(PointerEvent::Button {
        button: MouseButton::Right,
        state: ElementState::Pressed,
    });
    paint(&mut world.page);
    assert!(!world.page.box_open());
    world.press("enter");
    assert!(world.page.box_open());
    assert_eq!(
        world.script.borrow().opened.last().map(|opened| &opened.1),
        Some(&BoxKind::Reply)
    );
}
