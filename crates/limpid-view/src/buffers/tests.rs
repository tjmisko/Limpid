use super::*;
use crate::{
    nav::{Position, command::ArgMove},
    paint::Canvas,
};
use limpid_core::transport::Scheme;
use std::{cell::RefCell, rc::Rc};
use winit::event::KeyEvent;

/// What a fake page did, shared with the test after the page moves into the
/// list.
#[derive(Debug, Default)]
struct Log {
    modified: bool,
    closing: bool,
    /// `close_requested` calls.
    closes: usize,
    discards: usize,
    ticks: usize,
    shown: usize,
    messages: Vec<String>,
    lists: Vec<FixedList>,
    wants_ticks: bool,
    period: Option<Duration>,
    requests: Vec<WindowRequest>,
    last_message: Option<String>,
    writes: usize,
    write_error: Option<String>,
    position: Position,
    restored: Vec<Position>,
    jumps: Vec<Position>,
    arg_position: Option<(usize, usize)>,
    working_dir: Option<PathBuf>,
    path_bar: Option<bool>,
}

type Shared = Rc<RefCell<Log>>;

struct Fake {
    title: String,
    path: Option<PathBuf>,
    log: Shared,
}

impl Page for Fake {
    fn title(&self) -> String {
        self.title.clone()
    }
    fn paint(&mut self, _canvas: &mut Canvas, _scale: f32) {}
    fn key(&mut self, _event: &KeyEvent) -> bool {
        false
    }
    fn close_requested(&mut self) {
        let mut log = self.log.borrow_mut();
        log.closes += 1;
        // A page with unsaved work saves it before it closes.
        log.modified = false;
        log.closing = true;
    }
    fn closing(&self) -> bool {
        self.log.borrow().closing
    }
    fn wants_ticks(&self) -> bool {
        self.log.borrow().wants_ticks
    }
    fn tick_period(&self) -> Duration {
        self.log
            .borrow()
            .period
            .unwrap_or(crate::window::TICK_INTERVAL)
    }
    fn tick(&mut self) -> bool {
        self.log.borrow_mut().ticks += 1;
        true
    }
    fn take_requests(&mut self) -> Vec<WindowRequest> {
        std::mem::take(&mut self.log.borrow_mut().requests)
    }
    fn show_message(&mut self, message: String) {
        self.log.borrow_mut().messages.push(message);
    }
    fn take_message(&mut self) -> Option<String> {
        self.log.borrow_mut().last_message.take()
    }
    fn show_list(&mut self, _kind: ListKind, list: FixedList) {
        self.log.borrow_mut().lists.push(list);
    }
    fn modified(&self) -> bool {
        self.log.borrow().modified
    }
    fn buffer_path(&self) -> Option<PathBuf> {
        self.path.clone()
    }
    fn became_visible(&mut self) {
        self.log.borrow_mut().shown += 1;
    }
    fn discard_unsaved(&mut self) {
        let mut log = self.log.borrow_mut();
        log.discards += 1;
        log.modified = false;
    }
    fn set_arg_position(&mut self, position: Option<(usize, usize)>) {
        self.log.borrow_mut().arg_position = position;
    }
    fn set_working_dir(&mut self, dir: &Path) {
        self.log.borrow_mut().working_dir = Some(dir.to_path_buf());
    }
    fn set_path_bar(&mut self, shown: bool) {
        self.log.borrow_mut().path_bar = Some(shown);
    }
    fn take_jumps(&mut self) -> Vec<Position> {
        std::mem::take(&mut self.log.borrow_mut().jumps)
    }
    fn position(&self) -> Option<Position> {
        Some(self.log.borrow().position)
    }
    fn restore(&mut self, position: Position) {
        let mut log = self.log.borrow_mut();
        log.restored.push(position);
        log.position = position;
    }
    fn write(&mut self) -> Result<(), String> {
        let mut log = self.log.borrow_mut();
        if let Some(error) = log.write_error.clone() {
            return Err(error);
        }
        log.writes += 1;
        log.modified = false;
        Ok(())
    }
}

fn fake(title: &str, path: &str) -> (Box<dyn Page>, Shared) {
    let log = Shared::default();
    let page = Fake {
        title: title.into(),
        path: Some(PathBuf::from(path)),
        log: log.clone(),
    };
    (Box::new(page), log)
}

fn handoff(path: &str) -> Handoff {
    Handoff {
        path: PathBuf::from(path),
        theme: Scheme::Dark,
        source: None,
        source_hash: None,
        source_backed: false,
        args: Vec::new(),
        cwd: None,
    }
}

/// A factory that makes fake pages titled after their file, and keeps their
/// logs by path.
fn factory(logs: Rc<RefCell<Vec<(PathBuf, Shared)>>>) -> PageFactory {
    Box::new(move |request: &Handoff| {
        if request.path.to_string_lossy().contains("missing") {
            return Err("no such file".into());
        }
        let title = request
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (page, log) = fake(&title, &request.path.to_string_lossy());
        logs.borrow_mut().push((request.path.clone(), log));
        Ok(page)
    })
}

struct World {
    buffers: Buffers,
    first: Shared,
    logs: Rc<RefCell<Vec<(PathBuf, Shared)>>>,
    factory: PageFactory,
}

impl World {
    fn new() -> Self {
        let (page, first) = fake("a", "/nowhere/a.md");
        let logs = Rc::new(RefCell::new(Vec::new()));
        World {
            buffers: Buffers::new(page),
            first,
            factory: factory(logs.clone()),
            logs,
        }
    }

    /// [`World::new`] with the window started in `dir`.
    fn in_dir(dir: &Path) -> Self {
        let World {
            buffers,
            first,
            logs,
            factory,
        } = World::new();
        World {
            buffers: buffers.with_working_dir(dir.to_path_buf()),
            first,
            logs,
            factory,
        }
    }

    fn open(&mut self, path: &str) -> BufferId {
        self.buffers
            .open(&handoff(path), &mut self.factory)
            .expect("the fake opens")
    }

    fn log(&self, path: &str) -> Shared {
        if path == "/nowhere/a.md" {
            return self.first.clone();
        }
        self.logs
            .borrow()
            .iter()
            .find(|(at, _)| at == Path::new(path))
            .map(|(_, log)| log.clone())
            .expect("a page was made for the path")
    }

    fn run(&mut self, command: BufferCommand) {
        self.buffers
            .handle(WindowRequest::Command(command), &mut self.factory);
        self.buffers.reap();
    }

    fn messages(&self) -> Vec<String> {
        let id = self.buffers.current_id();
        let path = self.buffers.get(id).unwrap().path.clone().unwrap();
        self.log(&path.to_string_lossy()).borrow().messages.clone()
    }
}

#[test]
fn should_make_one_buffer_per_path_when_a_page_is_opened_again() {
    let mut world = World::new();
    let b = world.open("/nowhere/b.md");
    assert_eq!(b, 2);
    let a = world.open("/nowhere/a.md");
    assert_eq!(a, 1, "the first page's buffer is reused");
    assert_eq!(world.buffers.len(), 2);
    assert_eq!(world.buffers.current_id(), 1);
    assert_eq!(world.buffers.alternate_id(), Some(2));
    assert_eq!(world.logs.borrow().len(), 1, "no second page for a");
}

#[test]
fn should_keep_the_old_page_alive_and_unclosed_when_another_opens() {
    let mut world = World::new();
    world.first.borrow_mut().modified = true;
    world.open("/nowhere/b.md");
    let first = world.first.borrow();
    assert_eq!(first.closes, 0, "leaving a page must not close or send it");
    assert!(first.modified, "its unsaved work is kept");
}

#[test]
fn should_tell_a_page_to_look_at_its_file_when_it_is_shown_again() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.open("/nowhere/a.md");
    assert_eq!(world.first.borrow().shown, 1);
}

#[test]
fn should_number_buffers_in_order_and_never_reuse_a_number() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.run(BufferCommand::Delete {
        target: Some(BufferTarget::Number(2)),
        force: false,
    });
    assert_eq!(world.buffers.ids(), vec![1]);
    assert_eq!(world.open("/nowhere/c.md"), 3);
}

#[test]
fn should_switch_by_number_name_and_motion() {
    let mut world = World::new();
    world.open("/nowhere/beta.md");
    world.open("/nowhere/gamma.md");
    world.run(BufferCommand::Go(BufferTarget::Number(1)));
    assert_eq!(world.buffers.current_id(), 1);
    world.run(BufferCommand::Go(BufferTarget::Name("gam".into())));
    assert_eq!(world.buffers.current_id(), 3);
    world.run(BufferCommand::Go(BufferTarget::Next));
    assert_eq!(world.buffers.current_id(), 1, ":bn wraps to the first");
    world.run(BufferCommand::Go(BufferTarget::Previous));
    assert_eq!(world.buffers.current_id(), 3, ":bp wraps to the last");
    world.run(BufferCommand::Go(BufferTarget::First));
    assert_eq!(world.buffers.current_id(), 1);
    world.run(BufferCommand::Go(BufferTarget::Last));
    assert_eq!(world.buffers.current_id(), 3);
}

#[test]
fn should_refuse_a_missing_number_or_an_ambiguous_name_with_vims_message() {
    let mut world = World::new();
    world.open("/nowhere/notes-one.md");
    world.open("/nowhere/notes-two.md");
    world.run(BufferCommand::Go(BufferTarget::Number(9)));
    assert_eq!(world.buffers.current_id(), 3);
    world.run(BufferCommand::Go(BufferTarget::Name("notes".into())));
    world.run(BufferCommand::Go(BufferTarget::Name("zzz".into())));
    assert_eq!(
        world.messages(),
        vec![
            "E86: Buffer 9 does not exist".to_owned(),
            "E93: More than one match for notes".to_owned(),
            "E94: No matching buffer for zzz".to_owned(),
        ]
    );
}

#[test]
fn should_prefer_an_exact_title_when_a_name_also_matches_others_in_part() {
    let mut world = World::new();
    world.open("/nowhere/ab.md");
    world.run(BufferCommand::Go(BufferTarget::Name("A".into())));
    assert_eq!(world.buffers.current_id(), 1, "title \"a\" matches exactly");
}

#[test]
fn should_toggle_between_the_last_two_buffers_when_switching_to_the_alternate() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.open("/nowhere/c.md");
    let alternate = || BufferCommand::Go(BufferTarget::Alternate);
    world.run(alternate());
    assert_eq!(world.buffers.current_id(), 2);
    assert_eq!(world.buffers.alternate_id(), Some(3));
    world.run(alternate());
    assert_eq!(world.buffers.current_id(), 3);
    world.run(alternate());
    assert_eq!(world.buffers.current_id(), 2);
}

#[test]
fn should_say_there_is_no_alternate_and_stay_when_only_one_buffer_exists() {
    let mut world = World::new();
    world.run(BufferCommand::Go(BufferTarget::Alternate));
    assert_eq!(world.buffers.current_id(), 1);
    assert_eq!(
        world.first.borrow().messages,
        vec!["E23: No alternate buffer".to_owned()]
    );
}

// The quit and write table.

#[test]
fn should_refuse_q_with_e37_when_the_current_buffer_is_modified() {
    let mut world = World::new();
    world.first.borrow_mut().modified = true;
    world.run(BufferCommand::Quit {
        force: false,
        write: false,
    });
    assert_eq!(world.buffers.len(), 1);
    assert_eq!(world.first.borrow().closes, 0);
    assert_eq!(
        world.first.borrow().messages,
        vec![crate::nav::UNSAVED_REFUSAL.to_owned()]
    );
}

#[test]
fn should_refuse_q_with_e162_naming_a_modified_hidden_buffer() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.first.borrow_mut().modified = true;
    world.run(BufferCommand::Quit {
        force: false,
        write: false,
    });
    let b = world.log("/nowhere/b.md");
    assert_eq!(b.borrow().closes, 0, "nothing closes, nothing sends");
    assert_eq!(world.first.borrow().closes, 0);
    assert_eq!(
        b.borrow().messages,
        vec!["E162: No write since last change for buffer 1 \"a\" (add ! to override)".to_owned()]
    );
}

#[test]
fn should_close_every_buffer_and_the_window_on_q_when_nothing_is_unsaved() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.buffers.handle(
        WindowRequest::Command(BufferCommand::Quit {
            force: false,
            write: false,
        }),
        &mut world.factory,
    );
    assert_eq!(
        world.first.borrow().closes,
        1,
        "the hidden buffer closes too"
    );
    assert_eq!(world.log("/nowhere/b.md").borrow().closes, 1);
    assert!(world.buffers.reap());
    assert!(world.buffers.is_empty(), "the window closes");
}

#[test]
fn should_discard_unsaved_changes_in_every_buffer_then_close_on_q_bang() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.first.borrow_mut().modified = true;
    world.log("/nowhere/b.md").borrow_mut().modified = true;
    world.buffers.handle(
        WindowRequest::Command(BufferCommand::Quit {
            force: true,
            write: false,
        }),
        &mut world.factory,
    );
    for log in [world.first.clone(), world.log("/nowhere/b.md")] {
        assert_eq!(log.borrow().discards, 1);
        assert_eq!(log.borrow().closes, 1, "saved feedback is still sent");
    }
    assert!(world.buffers.reap());
}

#[test]
fn should_save_the_current_buffer_instead_of_refusing_on_wq() {
    let mut world = World::new();
    world.first.borrow_mut().modified = true;
    world.run(BufferCommand::Quit {
        force: false,
        write: true,
    });
    assert_eq!(world.first.borrow().closes, 1, "closing saves and sends");
    assert!(world.buffers.is_empty());
}

#[test]
fn should_refuse_wq_naming_a_modified_hidden_buffer() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.first.borrow_mut().modified = true;
    world.run(BufferCommand::Quit {
        force: false,
        write: true,
    });
    assert_eq!(world.log("/nowhere/b.md").borrow().closes, 0);
    assert!(world.log("/nowhere/b.md").borrow().messages[0].starts_with("E162"));
}

#[test]
fn should_keep_the_current_buffers_changes_and_discard_the_rest_on_wq_bang() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.first.borrow_mut().modified = true;
    world.log("/nowhere/b.md").borrow_mut().modified = true;
    world.run(BufferCommand::Quit {
        force: true,
        write: true,
    });
    assert_eq!(world.first.borrow().discards, 1, "the hidden buffer drops");
    let current = world.log("/nowhere/b.md");
    assert_eq!(current.borrow().discards, 0, "the current one is saved");
    assert_eq!(current.borrow().closes, 1);
}

#[test]
fn should_pass_qa_wa_and_wqa_up_to_the_app() {
    let mut world = World::new();
    for (command, request) in [
        (
            BufferCommand::QuitAll { force: false },
            AppRequest::QuitAll { force: false },
        ),
        (
            BufferCommand::QuitAll { force: true },
            AppRequest::QuitAll { force: true },
        ),
        (BufferCommand::WriteAll, AppRequest::WriteAll),
        (BufferCommand::WriteQuitAll, AppRequest::WriteQuitAll),
    ] {
        world.run(command);
        assert_eq!(world.buffers.take_app_requests(), vec![request]);
    }
    assert_eq!(world.first.borrow().closes, 0, "the app decides");
}

/// Two windows: the asking one with `a` and `b`, another with `c`.
struct Two {
    asking: World,
    other: Buffers,
    c: Shared,
}

fn two_windows() -> Two {
    let mut asking = World::new();
    asking.open("/nowhere/b.md");
    let (page, c) = fake("c", "/nowhere/c.md");
    Two {
        asking,
        other: Buffers::new(page),
        c,
    }
}

impl Two {
    fn run(&mut self, request: AppRequest) -> Option<String> {
        let mut windows = [&mut self.asking.buffers, &mut self.other];
        crate::window::app_request(&mut windows, request)
    }
}

#[test]
fn should_refuse_qa_naming_a_modified_buffer_in_another_window() {
    let mut two = two_windows();
    two.c.borrow_mut().modified = true;
    let message = two.run(AppRequest::QuitAll { force: false });
    assert_eq!(
        message.as_deref(),
        Some("E162: No write since last change for buffer 1 \"c\" (add ! to override)")
    );
    assert_eq!(two.c.borrow().closes, 0);
    assert_eq!(two.asking.first.borrow().closes, 0);
}

#[test]
fn should_refuse_qa_with_e37_when_the_asking_buffer_is_modified() {
    let mut two = two_windows();
    two.asking.log("/nowhere/b.md").borrow_mut().modified = true;
    let message = two.run(AppRequest::QuitAll { force: false });
    assert_eq!(message.as_deref(), Some(crate::nav::UNSAVED_REFUSAL));
}

#[test]
fn should_close_every_buffer_of_every_window_on_qa() {
    let mut two = two_windows();
    assert_eq!(two.run(AppRequest::QuitAll { force: false }), None);
    assert_eq!(two.c.borrow().closes, 1);
    assert_eq!(two.asking.first.borrow().closes, 1);
    assert_eq!(two.asking.log("/nowhere/b.md").borrow().closes, 1);
    assert!(two.other.reap() && two.asking.buffers.reap());
}

#[test]
fn should_discard_everywhere_then_close_on_qa_bang() {
    let mut two = two_windows();
    two.c.borrow_mut().modified = true;
    assert_eq!(two.run(AppRequest::QuitAll { force: true }), None);
    assert_eq!(two.c.borrow().discards, 1);
    assert_eq!(two.c.borrow().closes, 1);
}

#[test]
fn should_write_only_modified_buffers_in_every_window_on_wa() {
    let mut two = two_windows();
    two.c.borrow_mut().modified = true;
    two.asking.first.borrow_mut().modified = true;
    let message = two.run(AppRequest::WriteAll);
    assert_eq!(message.as_deref(), Some("Wrote 2 buffers"));
    assert_eq!(two.c.borrow().writes, 1);
    assert_eq!(two.asking.first.borrow().writes, 1);
    assert_eq!(two.asking.log("/nowhere/b.md").borrow().writes, 0);
    assert_eq!(two.c.borrow().closes, 0, ":wa never closes or sends");
    assert_eq!(
        two.run(AppRequest::WriteAll).as_deref(),
        Some("Nothing to write")
    );
}

#[test]
fn should_write_then_quit_everything_on_wqa() {
    let mut two = two_windows();
    two.c.borrow_mut().modified = true;
    assert_eq!(two.run(AppRequest::WriteQuitAll), None);
    assert_eq!(two.c.borrow().writes, 1);
    assert_eq!(two.c.borrow().closes, 1);
    assert_eq!(two.asking.first.borrow().closes, 1);
}

#[test]
fn should_stop_wqa_and_close_nothing_when_a_write_fails() {
    let mut two = two_windows();
    two.c.borrow_mut().modified = true;
    two.c.borrow_mut().write_error = Some("disk full".into());
    let message = two.run(AppRequest::WriteQuitAll);
    assert_eq!(
        message.as_deref(),
        Some("E212: Cannot write buffer 1 \"c\": disk full")
    );
    assert_eq!(two.c.borrow().closes, 0);
    assert_eq!(two.asking.first.borrow().closes, 0);
}

#[test]
fn should_refuse_to_delete_a_modified_buffer_unless_forced() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.log("/nowhere/b.md").borrow_mut().modified = true;
    world.run(BufferCommand::Delete {
        target: None,
        force: false,
    });
    assert_eq!(world.buffers.len(), 2);
    assert_eq!(world.log("/nowhere/b.md").borrow().closes, 0);
    assert_eq!(
        world.messages(),
        vec!["E89: No write since last change for buffer 2 (add ! to override)".to_owned()]
    );
    world.run(BufferCommand::Delete {
        target: None,
        force: true,
    });
    let b = world.log("/nowhere/b.md");
    assert_eq!(b.borrow().discards, 1, ":bd! drops the unsaved edits");
    assert_eq!(b.borrow().closes, 1, "and closes, sending saved feedback");
    assert_eq!(world.buffers.ids(), vec![1]);
}

#[test]
fn should_show_the_alternate_when_the_current_buffer_closes() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.open("/nowhere/c.md");
    world.run(BufferCommand::Go(BufferTarget::Number(1)));
    world.run(BufferCommand::Go(BufferTarget::Number(3)));
    // Current 3, alternate 1.
    world.run(BufferCommand::Delete {
        target: None,
        force: false,
    });
    assert_eq!(world.buffers.current_id(), 1);
    assert_eq!(world.buffers.alternate_id(), None);
}

#[test]
fn should_show_the_previous_number_when_there_is_no_alternate() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.open("/nowhere/c.md");
    world.run(BufferCommand::Delete {
        target: Some(BufferTarget::Number(2)),
        force: false,
    });
    // Current 3, its alternate (2) is gone.
    world.run(BufferCommand::Delete {
        target: None,
        force: false,
    });
    assert_eq!(world.buffers.current_id(), 1);
}

#[test]
fn should_leave_the_window_empty_when_its_last_buffer_closes() {
    let mut world = World::new();
    world.buffers.delete(None, false).unwrap();
    assert!(world.buffers.reap());
    assert!(world.buffers.is_empty());
}

#[test]
fn should_carry_the_closed_pages_last_message_to_the_buffer_shown_next() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.log("/nowhere/b.md").borrow_mut().last_message = Some("Sent".into());
    world.run(BufferCommand::Delete {
        target: None,
        force: false,
    });
    assert_eq!(world.first.borrow().messages, vec!["Sent".to_owned()]);
}

#[test]
fn should_list_buffers_with_current_alternate_and_modified_flags() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.open("/nowhere/c.md");
    world.log("/nowhere/b.md").borrow_mut().modified = true;
    world.run(BufferCommand::Go(BufferTarget::Number(2)));
    world.run(BufferCommand::List(ListKind::Buffers));
    let lists = world.log("/nowhere/b.md").borrow().lists.clone();
    let list = lists.last().expect(":ls draws a list");
    let labels: Vec<&str> = list.rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, vec!["  1    a", "  2 %+ b", "  3 #  c"]);
    assert_eq!(list.selected, 1, "the current buffer is selected");
    assert_eq!(list.noun, "buffers");
}

#[test]
fn should_switch_to_the_buffer_whose_row_was_chosen() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.buffers.handle(
        WindowRequest::Chose(ListKind::Buffers, 0),
        &mut world.factory,
    );
    assert_eq!(world.buffers.current_id(), 1);
    world.buffers.handle(
        WindowRequest::Chose(ListKind::Buffers, 7),
        &mut world.factory,
    );
    assert_eq!(world.buffers.current_id(), 1, "a stale row does nothing");
}

#[test]
fn should_report_a_page_that_cannot_open_and_stay_on_the_current_buffer() {
    let mut world = World::new();
    world.buffers.handle(
        WindowRequest::Open(handoff("/nowhere/missing.md")),
        &mut world.factory,
    );
    assert_eq!(world.buffers.len(), 1);
    assert_eq!(
        world.first.borrow().messages,
        vec!["Could not open the page: no such file".to_owned()]
    );
}

#[test]
fn should_carry_out_requests_from_hidden_pages_too() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.first.borrow_mut().requests = vec![WindowRequest::Command(BufferCommand::Go(
        BufferTarget::Number(1),
    ))];
    assert!(world.buffers.drain_requests(&mut world.factory));
    assert_eq!(world.buffers.current_id(), 1);
}

#[test]
fn should_tick_hidden_buffers_slowly_unless_they_hold_unsaved_work() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    let a = world.first.clone();
    let b = world.log("/nowhere/b.md");
    for log in [&a, &b] {
        log.borrow_mut().wants_ticks = true;
        log.borrow_mut().period = Some(Duration::from_millis(300));
    }
    let start = Instant::now();
    world.buffers.tick(start);
    let later = start + Duration::from_millis(500);
    let ticked = world.buffers.tick(later);
    assert_eq!(b.borrow().ticks, 2, "the current page ticks every time");
    assert_eq!(a.borrow().ticks, 1, "a hidden page waits two seconds");
    assert_eq!(
        ticked.next,
        Some(Duration::from_millis(300)),
        "the current page sets the wake-up"
    );
    world.buffers.tick(start + HIDDEN_TICK_PERIOD);
    assert_eq!(a.borrow().ticks, 2);

    a.borrow_mut().modified = true;
    world
        .buffers
        .tick(start + HIDDEN_TICK_PERIOD + Duration::from_millis(300));
    assert_eq!(a.borrow().ticks, 3, "unsaved work ticks at its own rate");
}

#[test]
fn should_only_repaint_for_the_current_page_when_a_hidden_one_changes() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.first.borrow_mut().wants_ticks = true;
    let ticked = world.buffers.tick(Instant::now());
    assert_eq!(world.first.borrow().ticks, 1);
    assert!(!ticked.repaint);
}

/// The quit rules end to end, with real pages, real feedback and an agent
/// session listening on its socket.
#[cfg(unix)]
mod sending {
    use super::*;
    use crate::{
        feedback::Feedback,
        nav::{CloseKind, FeedbackAction},
        page::{Closer, DocPage},
        text::Fonts,
    };
    use limpid_core::{replies::AgentReplies, settings::Settings};
    use std::{
        cell::Cell,
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        sync::{Arc, Mutex},
    };

    const PAGE: &str = "# Plan\n\n## Questions\n\n1. Which store?\n   - SQLite\n   - Postgres\n";

    /// Tick the buffers as the window does while a send runs on its worker,
    /// then reap. Returns whether any buffer went.
    fn reap_after_sends(buffers: &mut Buffers) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while buffers.pages_mut().any(|page| page.wants_ticks()) {
            assert!(
                std::time::Instant::now() < deadline,
                "a send never answered"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
            buffers.tick(std::time::Instant::now());
        }
        buffers.reap()
    }

    struct Flag(Rc<Cell<bool>>);

    impl Closer for Flag {
        fn close(&self, _kind: CloseKind) -> bool {
            self.0.set(true);
            true
        }
        fn closing(&self) -> bool {
            self.0.get()
        }
    }

    /// An agent session: accepts every frame and records its message.
    fn session(socket: &Path) -> Arc<Mutex<Vec<String>>> {
        let listener = UnixListener::bind(socket).unwrap();
        let frames = Arc::new(Mutex::new(Vec::new()));
        let sink = frames.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    break;
                };
                let mut line = String::new();
                let _ = BufReader::new(&stream).read_line(&mut line);
                let frame: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                sink.lock()
                    .unwrap()
                    .push(frame["message"].as_str().unwrap_or("").to_owned());
                let _ = (&stream).write_all(b"{\"ok\":true}\n");
            }
        });
        frames
    }

    struct Agent {
        dir: PathBuf,
        page: PathBuf,
        frames: Arc<Mutex<Vec<String>>>,
        /// The `reply.command` fallback writes here if the socket is not used.
        fallback: PathBuf,
    }

    impl Drop for Agent {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn agent(name: &str, saved_reply: Option<&str>) -> Agent {
        let dir = std::env::temp_dir().join(format!("limpid-buf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let page = dir.join("page.md");
        std::fs::write(&page, PAGE).unwrap();
        let socket = dir.join("agent.sock");
        std::fs::write(
            page.with_extension("meta.json"),
            serde_json::json!({"agent": "claude", "feedback_sock": socket}).to_string(),
        )
        .unwrap();
        if let Some(reply) = saved_reply {
            let mut saved = AgentReplies::default();
            saved.replies.insert("q1".into(), reply.into());
            saved
                .save(&limpid_core::replies::sidecar_path(&page))
                .unwrap();
        }
        let frames = session(&socket);
        let fallback = dir.join("fallback.txt");
        Agent {
            dir,
            page,
            frames,
            fallback,
        }
    }

    impl Agent {
        fn settings(&self) -> Settings {
            Settings::parse(&format!(
                "[reply]\ncommand = \"cat >> '{}'\"\n",
                self.fallback.display()
            ))
            .unwrap()
        }

        /// A page with feedback; `pick` leaves that option of q1 unsaved.
        fn open(&self, pick: Option<u8>) -> Box<dyn Page> {
            let settings = self.settings();
            let page = DocPage::open(
                &self.page,
                &settings,
                Scheme::Dark,
                Rc::new(RefCell::new(Fonts::new())),
            )
            .unwrap();
            let handoff = Handoff {
                path: self.page.clone(),
                theme: Scheme::Dark,
                source: None,
                source_hash: None,
                source_backed: false,
                args: Vec::new(),
                cwd: None,
            };
            let mut feedback = Feedback::new(handoff, page.title(), &settings);
            let doc = page.doc().clone();
            feedback.index_document(&doc.blocks, &doc.source);
            if let Some(option) = pick {
                let src = feedback.field_src("q1").expect("q1 is a question");
                feedback.act(FeedbackAction::PickOption(option), Some(&src));
            }
            let page = page
                .with_feedback(feedback)
                .with_closer(Box::new(Flag(Rc::default())));
            Box::new(page)
        }

        fn frames(&self) -> Vec<String> {
            self.frames.lock().unwrap().clone()
        }
    }

    #[test]
    fn should_send_saved_feedback_once_when_q_closes_with_a_live_session() {
        let agent = agent("live", Some("Postgres"));
        let mut buffers = Buffers::new(agent.open(None));
        buffers.quit(false, false);
        assert!(reap_after_sends(&mut buffers), "the window closes");
        assert!(buffers.is_empty());
        let frames = agent.frames();
        assert_eq!(frames.len(), 1, "sent once: {frames:?}");
        assert!(frames[0].contains("Postgres"), "{}", frames[0]);
        assert!(!agent.fallback.exists(), "the live socket took it");
    }

    #[test]
    fn should_send_nothing_when_q_closes_a_page_without_feedback() {
        let agent = agent("empty", None);
        let mut buffers = Buffers::new(agent.open(None));
        buffers.quit(false, false);
        assert!(buffers.reap());
        assert!(agent.frames().is_empty());
        assert!(!agent.fallback.exists());
    }

    #[test]
    fn should_refuse_q_and_send_nothing_while_changes_are_unsaved() {
        let agent = agent("unsaved", Some("Postgres"));
        let mut buffers = Buffers::new(agent.open(Some(1)));
        assert!(buffers.current().modified());
        buffers.quit(false, false);
        assert!(!buffers.reap(), "the window stays");
        assert_eq!(buffers.len(), 1);
        assert!(agent.frames().is_empty(), "a refused close sends nothing");
        assert!(buffers.current().modified(), "the edit is kept");
    }

    #[test]
    fn should_drop_unsaved_edits_and_still_send_saved_feedback_on_q_bang() {
        let agent = agent("force", Some("Postgres"));
        let mut buffers = Buffers::new(agent.open(Some(1)));
        buffers.quit(true, false);
        assert!(reap_after_sends(&mut buffers), "the window closes");
        let frames = agent.frames();
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert!(frames[0].contains("Postgres"), "saved: {}", frames[0]);
        assert!(!frames[0].contains("SQLite"), "the unsaved pick is gone");
    }

    #[test]
    fn should_save_then_send_on_w_and_q() {
        let agent = agent("write-quit", None);
        let mut buffers = Buffers::new(agent.open(Some(2)));
        buffers.current_mut().write().unwrap();
        assert!(!buffers.current().modified(), ":w clears modified");
        assert!(agent.frames().is_empty(), ":w never sends");
        buffers.quit(false, false);
        assert!(reap_after_sends(&mut buffers));
        let frames = agent.frames();
        assert_eq!(frames.len(), 1);
        assert!(frames[0].contains("Postgres"), "{}", frames[0]);
    }

    #[test]
    fn should_stay_open_then_close_unsent_with_feedback_on_disk_when_the_session_is_gone() {
        let agent = agent("gone", Some("Postgres"));
        // The session went away, and the fallback command fails too.
        std::fs::remove_file(agent.dir.join("agent.sock")).unwrap();
        std::fs::create_dir_all(&agent.fallback).unwrap();
        let mut buffers = Buffers::new(agent.open(None));
        let (other, other_log) = fake("other", "/nowhere/other.md");
        buffers.push(other);
        buffers.delete(None, false).unwrap();
        assert!(
            !reap_after_sends(&mut buffers),
            "the failed send keeps it open"
        );
        assert_eq!(buffers.ids(), vec![1, 2]);
        // Closing again does not try again: the feedback stays on disk.
        buffers.delete(None, false).unwrap();
        assert!(reap_after_sends(&mut buffers));
        assert_eq!(buffers.ids(), vec![2], "the page closed unsent");
        let messages = other_log.borrow().messages.clone();
        assert!(
            messages
                .last()
                .is_some_and(|message| message.starts_with("Not sent, kept on disk")),
            "{messages:?}"
        );
        let saved = limpid_core::replies::saved_replies(
            &limpid_core::replies::FeedbackPage::with_sidecar(agent.page.clone()),
        )
        .unwrap();
        assert!(saved.has_feedback(), "recover and a reopen still find it");
    }
}

// The jumplist across buffers.

fn block(block: usize) -> Position {
    Position {
        block,
        scroll: block as f32 * 20.0,
    }
}

impl World {
    /// The page in buffer `path` jumps from `from` to `to`.
    fn page_jumps(&mut self, path: &str, from: usize, to: usize) {
        let log = self.log(path);
        log.borrow_mut().jumps.push(block(from));
        log.borrow_mut().position = block(to);
        self.buffers.drain_requests(&mut self.factory);
    }

    fn jump(&mut self, steps: i64) {
        self.run(BufferCommand::Jump(steps));
    }

    fn at(&self) -> (BufferId, usize) {
        let id = self.buffers.current_id();
        let path = self.buffers.get(id).unwrap().path.clone().unwrap();
        let log = self.log(&path.to_string_lossy());
        let block = log.borrow().position.block;
        (id, block)
    }
}

#[test]
fn should_walk_back_and_forward_through_jumps_across_buffers() {
    let mut world = World::new();
    world.page_jumps("/nowhere/a.md", 0, 9);
    world.open("/nowhere/b.md");
    world.page_jumps("/nowhere/b.md", 0, 4);
    assert_eq!(world.at(), (2, 4));
    world.jump(-1);
    assert_eq!(world.at(), (2, 0), "back within b");
    world.jump(-1);
    assert_eq!(world.at(), (1, 9), "back to a, where b was opened from");
    world.jump(-1);
    assert_eq!(world.at(), (1, 0));
    world.jump(1);
    world.jump(1);
    world.jump(1);
    assert_eq!(world.at(), (2, 4), "forward returns to where it started");
}

#[test]
fn should_drop_the_entries_ahead_when_a_new_jump_follows_going_back() {
    let mut world = World::new();
    world.page_jumps("/nowhere/a.md", 0, 5);
    world.page_jumps("/nowhere/a.md", 5, 9);
    world.jump(-2);
    assert_eq!(world.at(), (1, 0));
    world.page_jumps("/nowhere/a.md", 0, 7);
    world.jump(1);
    assert_eq!(world.at(), (1, 7), "nothing ahead to go to");
    world.jump(-1);
    assert_eq!(world.at(), (1, 0));
}

#[test]
fn should_skip_a_closed_buffer_when_walking_the_jumplist() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    world.page_jumps("/nowhere/b.md", 0, 3);
    world.open("/nowhere/c.md");
    world.run(BufferCommand::Delete {
        target: Some(BufferTarget::Number(2)),
        force: false,
    });
    world.jump(-1);
    assert_eq!(world.at(), (1, 0), "b's entries are skipped");
}

#[test]
fn should_record_a_buffer_switch_as_a_jump() {
    let mut world = World::new();
    world.first.borrow_mut().position = block(6);
    world.open("/nowhere/b.md");
    world.jump(-1);
    assert_eq!(world.at(), (1, 6));
    assert_eq!(world.first.borrow().restored, vec![block(6)]);
}

#[test]
fn should_not_record_the_alternate_switch_of_a_jump_itself() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    let before = world.buffers.jumps().entries().len();
    world.jump(-1);
    world.jump(1);
    assert_eq!(
        world.buffers.jumps().entries().len(),
        before + 1,
        "only `here`"
    );
}

#[test]
fn should_list_jumps_with_the_cursor_marked_and_go_to_the_chosen_one() {
    let mut world = World::new();
    world.page_jumps("/nowhere/a.md", 0, 5);
    world.open("/nowhere/b.md");
    world.run(BufferCommand::List(ListKind::Jumps));
    let lists = world.log("/nowhere/b.md").borrow().lists.clone();
    let list = lists.last().unwrap();
    let labels: Vec<&str> = list.rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, vec!["   2  a", "   1  a"]);
    assert_eq!(list.rows[1].detail.as_deref(), Some("block 6"));
    world
        .buffers
        .handle(WindowRequest::Chose(ListKind::Jumps, 0), &mut world.factory);
    assert_eq!(world.at(), (1, 0));
}

#[test]
fn should_empty_the_jumplist_on_clearjumps() {
    let mut world = World::new();
    world.page_jumps("/nowhere/a.md", 0, 5);
    world.run(BufferCommand::ClearJumps);
    assert!(world.buffers.jumps().entries().is_empty());
    world.jump(-1);
    assert_eq!(world.at(), (1, 5), "nowhere to go");
}

// The argument list.

/// Opens any path, as `limpid` would for a file it can read.
fn any_handoff(path: &Path, scheme: Scheme) -> Result<Handoff, String> {
    if path.to_string_lossy().contains("unreadable") {
        return Err(format!("{}: permission denied", path.display()));
    }
    Ok(Handoff {
        theme: scheme,
        ..handoff(&path.to_string_lossy())
    })
}

fn with_args(names: &[&str]) -> World {
    let mut world = World::new();
    let buffers = std::mem::replace(&mut world.buffers, Buffers::new(fake("x", "/x").0));
    world.buffers = buffers.with_handoff_for(any_handoff);
    world
        .buffers
        .set_args(names.iter().map(PathBuf::from).collect());
    world
}

fn current_path(world: &World) -> PathBuf {
    let id = world.buffers.current_id();
    world.buffers.get(id).unwrap().path.clone().unwrap()
}

#[test]
fn should_step_through_the_argument_list_and_stop_at_the_ends() {
    let mut world = with_args(&["/nowhere/a.md", "/nowhere/b.md", "/nowhere/c.md"]);
    world.run(BufferCommand::Arg(ArgMove::Previous));
    assert_eq!(
        world.first.borrow().messages,
        vec!["E164: Cannot go before first file".to_owned()]
    );
    world.run(BufferCommand::Arg(ArgMove::Next));
    assert_eq!(current_path(&world), PathBuf::from("/nowhere/b.md"));
    world.run(BufferCommand::Arg(ArgMove::Last));
    assert_eq!(current_path(&world), PathBuf::from("/nowhere/c.md"));
    world.run(BufferCommand::Arg(ArgMove::Next));
    let messages = world.log("/nowhere/c.md").borrow().messages.clone();
    assert_eq!(
        messages,
        vec!["E165: Cannot go beyond last file".to_owned()]
    );
    world.run(BufferCommand::Arg(ArgMove::First));
    assert_eq!(world.buffers.current_id(), 1, "a reuses its buffer");
    assert_eq!(world.buffers.len(), 3);
}

#[test]
fn should_show_the_argument_position_on_every_page() {
    let mut world = with_args(&["/nowhere/a.md", "/nowhere/b.md"]);
    world.run(BufferCommand::Arg(ArgMove::Next));
    assert_eq!(world.buffers.args().position(), Some((2, 2)));
    assert_eq!(
        world.log("/nowhere/b.md").borrow().arg_position,
        Some((2, 2))
    );
    assert_eq!(world.first.borrow().arg_position, Some((2, 2)));
}

#[test]
fn should_keep_a_modified_buffer_hidden_when_moving_on() {
    let mut world = with_args(&["/nowhere/a.md", "/nowhere/b.md"]);
    world.first.borrow_mut().modified = true;
    world.run(BufferCommand::Arg(ArgMove::Next));
    assert_eq!(world.buffers.current_id(), 2);
    assert!(world.first.borrow().modified, "kept, not saved or dropped");
    assert_eq!(world.first.borrow().closes, 0);
}

#[test]
fn should_stay_on_the_entry_when_the_next_file_cannot_open() {
    let mut world = with_args(&["/nowhere/a.md", "/nowhere/unreadable.md"]);
    world.run(BufferCommand::Arg(ArgMove::Next));
    assert_eq!(world.buffers.args().at(), 0);
    assert_eq!(world.buffers.len(), 1);
    assert!(world.first.borrow().messages[0].contains("permission denied"));
}

#[test]
fn should_add_and_delete_argument_entries() {
    let mut world = with_args(&["/nowhere/a.md", "/nowhere/c.md"]);
    world.run(BufferCommand::ArgAdd("/nowhere/b.md".into()));
    let paths = |world: &World| world.buffers.args().paths().to_vec();
    assert_eq!(
        paths(&world),
        ["/nowhere/a.md", "/nowhere/b.md", "/nowhere/c.md"].map(PathBuf::from)
    );
    assert_eq!(world.first.borrow().arg_position, Some((1, 3)));
    world.run(BufferCommand::ArgDelete("/nowhere/c.md".into()));
    assert_eq!(
        paths(&world),
        ["/nowhere/a.md", "/nowhere/b.md"].map(PathBuf::from)
    );
    world.run(BufferCommand::ArgDelete("/nowhere/zzz.md".into()));
    assert_eq!(
        world.first.borrow().messages,
        vec!["E480: No match: /nowhere/zzz.md".to_owned()]
    );
}

#[test]
fn should_start_the_list_with_the_page_shown_when_adding_to_an_empty_one() {
    let mut world = World::new();
    world.run(BufferCommand::ArgAdd("/nowhere/b.md".into()));
    assert_eq!(
        world.buffers.args().paths(),
        ["/nowhere/a.md", "/nowhere/b.md"].map(PathBuf::from)
    );
}

#[test]
fn should_list_the_arguments_with_the_current_one_bracketed() {
    let mut world = with_args(&["/nowhere/a.md", "/nowhere/b.md"]);
    world.run(BufferCommand::List(ListKind::Args));
    let lists = world.first.borrow().lists.clone();
    let labels: Vec<&str> = lists[0].rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, vec!["[/nowhere/a.md]", " /nowhere/b.md "]);
    world
        .buffers
        .handle(WindowRequest::Chose(ListKind::Args, 1), &mut world.factory);
    assert_eq!(current_path(&world), PathBuf::from("/nowhere/b.md"));
    assert_eq!(world.buffers.args().at(), 1);
}

#[test]
fn should_say_so_when_args_is_run_without_a_list() {
    let mut world = World::new();
    world.run(BufferCommand::List(ListKind::Args));
    assert_eq!(
        world.first.borrow().messages,
        vec!["The argument list is empty".to_owned()]
    );
    world.run(BufferCommand::Arg(ArgMove::Next));
    assert_eq!(
        world.first.borrow().messages[1],
        "E163: There is only one file to edit"
    );
}

// A window opened with no document.

struct Placeholder {
    log: Shared,
}

impl Page for Placeholder {
    fn title(&self) -> String {
        "limpid".into()
    }
    fn paint(&mut self, _canvas: &mut Canvas, _scale: f32) {}
    fn key(&mut self, _event: &KeyEvent) -> bool {
        false
    }
    fn close_requested(&mut self) {
        self.log.borrow_mut().closing = true;
    }
    fn closing(&self) -> bool {
        self.log.borrow().closing
    }
    fn show_message(&mut self, message: String) {
        self.log.borrow_mut().messages.push(message);
    }
    fn show_list(&mut self, _kind: ListKind, list: FixedList) {
        self.log.borrow_mut().lists.push(list);
    }
    fn is_placeholder(&self) -> bool {
        true
    }
}

type Logs = Rc<RefCell<Vec<(PathBuf, Shared)>>>;

fn empty_window() -> (Buffers, Shared, PageFactory, Logs) {
    let log = Shared::default();
    let logs = Rc::new(RefCell::new(Vec::new()));
    let buffers = Buffers::new(Box::new(Placeholder { log: log.clone() }));
    (buffers, log, factory(logs.clone()), logs)
}

#[test]
fn should_make_the_chosen_file_buffer_one_of_an_empty_window() {
    let (mut buffers, _, mut factory, _) = empty_window();
    let id = buffers
        .open(&handoff("/nowhere/a.md"), &mut factory)
        .unwrap();
    assert_eq!(id, 1);
    assert_eq!(buffers.ids(), vec![1], "no second buffer, no second window");
    assert_eq!(buffers.alternate_id(), None);
    assert!(!buffers.current().is_placeholder());
    assert_eq!(buffers.current().title(), "a");
    assert!(
        buffers.jumps().entries().is_empty(),
        "the empty page is no jump"
    );
    assert_eq!(
        buffers
            .open(&handoff("/nowhere/b.md"), &mut factory)
            .unwrap(),
        2
    );
}

#[test]
fn should_count_the_empty_page_as_no_buffer() {
    let (mut buffers, log, mut factory, _) = empty_window();
    for target in [BufferTarget::Next, BufferTarget::First, BufferTarget::Last] {
        buffers.handle(
            WindowRequest::Command(BufferCommand::Go(target)),
            &mut factory,
        );
    }
    buffers.handle(
        WindowRequest::Command(BufferCommand::Go(BufferTarget::Number(1))),
        &mut factory,
    );
    buffers.handle(
        WindowRequest::Command(BufferCommand::List(ListKind::Buffers)),
        &mut factory,
    );
    let log = log.borrow();
    assert_eq!(
        log.messages,
        vec![
            "E85: There is no listed buffer".to_owned(),
            "E85: There is no listed buffer".to_owned(),
            "E85: There is no listed buffer".to_owned(),
            "E86: Buffer 1 does not exist".to_owned(),
        ]
    );
    assert!(log.lists[0].rows.is_empty(), ":ls lists nothing");
}

#[test]
fn should_close_an_empty_window_on_q() {
    let (mut buffers, _, mut factory, _) = empty_window();
    buffers.handle(
        WindowRequest::Command(BufferCommand::Quit {
            force: false,
            write: false,
        }),
        &mut factory,
    );
    assert!(buffers.reap());
    assert!(buffers.is_empty());
}

#[test]
fn should_not_let_a_failed_open_replace_the_empty_page() {
    let (mut buffers, log, mut factory, _) = empty_window();
    buffers.handle(
        WindowRequest::Open(handoff("/nowhere/missing.md")),
        &mut factory,
    );
    assert!(buffers.current().is_placeholder());
    assert_eq!(
        log.borrow().messages,
        vec!["Could not open the page: no such file".to_owned()]
    );
}

/// A fresh directory with `subdirs` inside it, canonical.
fn cd_scratch(name: &str, subdirs: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("limpid-cd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for sub in subdirs {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    limpid_platform::files::canonical(&dir).unwrap()
}

#[test]
fn should_resolve_a_relative_cd_from_the_current_directory() {
    let dir = cd_scratch("relative", &["plans/sprint"]);
    assert_eq!(
        cd_target(Some("plans/sprint"), &dir, None, None),
        Ok(dir.join("plans/sprint"))
    );
    assert_eq!(
        cd_target(Some(".."), &dir.join("plans"), None, None),
        Ok(dir.clone()),
        "`..` is resolved, not kept"
    );
    assert_eq!(
        cd_target(Some(dir.to_str().unwrap()), Path::new("/"), None, None),
        Ok(dir.clone()),
        "an absolute path ignores the current directory"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_go_home_when_cd_has_no_argument_or_a_tilde() {
    let dir = cd_scratch("home", &["notes"]);
    assert_eq!(
        cd_target(None, Path::new("/"), None, Some(&dir)),
        Ok(dir.clone())
    );
    assert_eq!(
        cd_target(Some("  "), Path::new("/"), None, Some(&dir)),
        Ok(dir.clone())
    );
    assert_eq!(
        cd_target(Some("~"), Path::new("/"), None, Some(&dir)),
        Ok(dir.clone())
    );
    assert_eq!(
        cd_target(Some("~/notes"), Path::new("/"), None, Some(&dir)),
        Ok(dir.join("notes"))
    );
    assert!(cd_target(None, Path::new("/"), None, None).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_go_back_when_cd_is_given_a_dash() {
    let dir = cd_scratch("dash", &[]);
    assert_eq!(
        cd_target(Some("-"), Path::new("/"), Some(&dir), None),
        Ok(dir.clone())
    );
    assert_eq!(
        cd_target(Some("-"), Path::new("/"), None, None),
        Err("E186: No previous directory".to_owned())
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_refuse_to_cd_into_a_missing_directory_or_a_file() {
    let dir = cd_scratch("refuse", &[]);
    std::fs::write(dir.join("notes.md"), "# x\n").unwrap();
    for typed in ["nowhere", "notes.md"] {
        let error = cd_target(Some(typed), &dir, None, None).unwrap_err();
        assert!(error.starts_with("E344"), "{error}");
        assert!(error.contains(typed), "{error}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_give_every_page_the_path_bar_state_when_the_window_toggles_it() {
    let mut world = World::new();
    world.open("/nowhere/b.md");
    assert_eq!(
        world.first.borrow().path_bar,
        None,
        "settings decide at first"
    );
    world.run(BufferCommand::PathBar(false));
    assert_eq!(world.first.borrow().path_bar, Some(false));
    assert_eq!(world.log("/nowhere/b.md").borrow().path_bar, Some(false));
    world.run(BufferCommand::PathBar(true));
    assert_eq!(
        world.first.borrow().path_bar,
        Some(true),
        "hidden pages too"
    );
    assert_eq!(world.log("/nowhere/b.md").borrow().path_bar, Some(true));
}

#[test]
fn should_start_a_page_opened_later_in_the_state_the_window_is_in() {
    let mut world = World::new();
    world.run(BufferCommand::PathBar(false));
    world.open("/nowhere/c.md");
    assert_eq!(world.log("/nowhere/c.md").borrow().path_bar, Some(false));
    world.run(BufferCommand::PathBar(true));
    world.open("/nowhere/d.md");
    assert_eq!(world.log("/nowhere/d.md").borrow().path_bar, Some(true));
}

#[test]
fn should_keep_the_path_bar_state_across_buffer_switches() {
    let mut world = World::new();
    let second = world.open("/nowhere/b.md");
    world.run(BufferCommand::PathBar(false));
    world.run(BufferCommand::Go(BufferTarget::Alternate));
    world.run(BufferCommand::Go(BufferTarget::Number(second)));
    assert_eq!(world.log("/nowhere/b.md").borrow().path_bar, Some(false));
    assert_eq!(world.first.borrow().path_bar, Some(false));
}

#[test]
fn should_give_every_page_the_working_directory_the_window_starts_in() {
    let dir = cd_scratch("start", &[]);
    let mut world = World::in_dir(&dir);
    assert_eq!(world.first.borrow().working_dir, Some(dir.clone()));
    world.open("/nowhere/b.md");
    assert_eq!(
        world.log("/nowhere/b.md").borrow().working_dir,
        Some(dir.clone()),
        "a page opened later starts where the window is"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_move_every_page_of_the_window_when_cd_succeeds() {
    let dir = cd_scratch("move", &["plans"]);
    let mut world = World::in_dir(&dir);
    world.open("/nowhere/b.md");
    world.run(BufferCommand::Cd(Some("plans".into())));
    let plans = dir.join("plans");
    assert_eq!(world.buffers.working_dir(), plans);
    assert_eq!(
        world.first.borrow().working_dir,
        Some(plans.clone()),
        "hidden pages too"
    );
    assert_eq!(
        world.log("/nowhere/b.md").borrow().working_dir,
        Some(plans.clone())
    );
    assert_eq!(world.messages().last(), Some(&plans.display().to_string()));
    world.run(BufferCommand::Cd(Some("-".into())));
    assert_eq!(world.buffers.working_dir(), dir, "`:cd -` goes back");
    world.run(BufferCommand::Cd(Some("-".into())));
    assert_eq!(world.buffers.working_dir(), plans, "and forth");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_stay_put_and_say_why_when_cd_fails() {
    let dir = cd_scratch("stay", &[]);
    let mut world = World::in_dir(&dir);
    world.run(BufferCommand::Cd(Some("nowhere".into())));
    assert_eq!(world.buffers.working_dir(), dir);
    let messages = world.messages();
    assert!(messages.last().unwrap().starts_with("E344"), "{messages:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_print_the_working_directory_on_pwd() {
    let dir = cd_scratch("pwd", &[]);
    let mut world = World::in_dir(&dir);
    world.run(BufferCommand::Pwd);
    assert_eq!(world.messages(), vec![dir.display().to_string()]);
    std::fs::remove_dir_all(dir).unwrap();
}
