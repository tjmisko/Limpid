//! Handles `?` on an agent response. A worker thread finds the other responses in
//! the session, then the page shows them in the same picker as `/read ?`.

use super::*;
use crate::picker::turns::{TurnPickerPage, TurnPickerSetup, unix_now};
use limpid_core::{
    paths::Paths,
    session_turns::{self, NoTurns, SessionTurns},
};
use std::{
    sync::mpsc::{Receiver, TryRecvError, channel},
    thread,
};

/// How long to search before telling the user that we are still looking.
const SLOW_SEARCH: Duration = Duration::from_millis(250);

type Found = Result<SessionTurns, NoTurns>;

struct Running {
    receiver: Receiver<Found>,
    since: Instant,
    announced: bool,
}

/// The search for the session's responses. Only one runs at a time.
pub(super) struct ResponseSearch {
    running: Option<Running>,
    /// Where to look for sessions and pages. Tests use their own directories.
    pub(super) paths: Paths,
}

impl Default for ResponseSearch {
    fn default() -> Self {
        Self {
            running: None,
            paths: crate::paths::paths(),
        }
    }
}

impl ResponseSearch {
    pub(super) fn busy(&self) -> bool {
        self.running.is_some()
    }

    fn start(&mut self, page: PathBuf, waker: Option<Waker>) {
        let (sender, receiver) = channel();
        let paths = self.paths.clone();
        thread::spawn(move || {
            // If the page has closed, nobody needs the result.
            let _ = sender.send(session_turns::for_page(&page, &paths));
            if let Some(waker) = waker {
                waker();
            }
        });
        self.running = Some(Running {
            receiver,
            since: Instant::now(),
            announced: false,
        });
    }

    /// Stop waiting for the search and ignore its result.
    pub(super) fn cancel(&mut self) {
        self.running = None;
    }

    fn poll(&mut self) -> Option<Found> {
        let found = match self.running.as_ref()?.receiver.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(NoTurns::NoSession),
        };
        self.running = None;
        Some(found)
    }

    /// Whether the search just passed [`SLOW_SEARCH`]. Only true once per search.
    fn became_slow(&mut self) -> bool {
        let Some(running) = self.running.as_mut() else {
            return false;
        };
        if running.announced || running.since.elapsed() < SLOW_SEARCH {
            return false;
        }
        running.announced = true;
        true
    }
}

impl DocPage {
    /// Start looking for the responses in this page's session.
    pub(super) fn find_responses(&mut self) {
        if self.overlay.is_open() || self.responses.busy() {
            return;
        }
        let Some(path) = self.path.clone() else {
            self.refuse_responses(NoTurns::NotAResponse);
            return;
        };
        self.responses.start(path, self.loader.waker());
    }

    /// Show the picker when the search is done. Returns whether the page changed.
    pub(super) fn poll_responses(&mut self) -> bool {
        let Some(found) = self.responses.poll() else {
            let slow = self.responses.became_slow();
            if slow {
                self.flash("Finding this session's responses…");
            }
            return slow;
        };
        // The user opened something else with the mouse while we searched.
        if self.overlay.is_open() || self.box_open() {
            return false;
        }
        match found {
            Ok(found) => self.show_responses(found),
            Err(reason) => self.refuse_responses(reason),
        }
        true
    }

    /// Many people press `?` for help, so the message mentions `:help`.
    fn refuse_responses(&mut self, reason: NoTurns) {
        self.flash(format!("{reason} (:help lists the keys)"));
    }

    fn show_responses(&mut self, found: SessionTurns) {
        // Clear the "Finding" message, or it would show again after Esc.
        let now = self.now_ms();
        self.nav.flash("", now);
        let setup = TurnPickerSetup {
            theme: self.theme.clone(),
            fonts: self.fonts.clone(),
            paths: self.responses.paths.clone(),
            now: unix_now(),
        };
        let closer = self.closer.clone();
        let open_aside = Box::new(move |handoff: Handoff| {
            let opened = closer.as_ref().is_some_and(|closer| closer.open(&handoff));
            opened
                .then_some(())
                .ok_or_else(|| "this page cannot open a window".to_owned())
        });
        let mut picker = TurnPickerPage::new(found.index, &self.working_dir, setup, open_aside);
        if let Some(row) = found.shown {
            picker = picker.at(row, found.single);
        }
        self.overlay.show_turns(picker, self.modifiers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{buffers::Buffers, window::PageFactory};
    use limpid_core::{
        agent_page::{PageSession, write_page},
        codex::Turn,
        replies::{AgentReplies, sidecar_path},
    };
    use serde_json::json;

    const SESSION: &str = "bbbb-2222";

    struct World {
        dir: PathBuf,
        paths: Paths,
    }

    impl World {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("limpid-responses-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let dir = limpid_platform::files::canonical(&dir).unwrap();
            let paths = Paths {
                home: Some(dir.join("home")),
                config: Some(dir.join("config")),
                cache: Some(dir.join("cache")),
                data: Some(dir.join("data")),
            };
            Self { dir, paths }
        }

        /// Write a transcript that holds `responses`.
        fn session(&self, responses: &[&str]) {
            let directory = self.dir.join("home/.claude/projects/-work");
            std::fs::create_dir_all(&directory).unwrap();
            let lines: Vec<String> = responses
                .iter()
                .flat_map(|response| [("user", "ask"), ("assistant", *response)])
                .map(|(role, text)| json!({"type": role, "message": {"content": text}}).to_string())
                .collect();
            std::fs::write(directory.join(format!("{SESSION}.jsonl")), lines.join("\n")).unwrap();
        }

        /// Write the page that `/read SPEC` would, for a session with `responses`.
        fn read(&self, responses: &[&str], spec: &str) -> PathBuf {
            let turns: Vec<Turn> = responses
                .iter()
                .map(|response| Turn {
                    prompt: "ask".into(),
                    response: (*response).into(),
                    at: None,
                })
                .collect();
            let session = PageSession {
                agent: "claude",
                session_id: Some(SESSION.into()),
                ..PageSession::default()
            };
            write_page(&turns, spec, session, &self.paths).unwrap()
        }

        fn open(&self, path: &Path, settings: &Settings) -> DocPage {
            open_page(path, settings, &self.paths)
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn open_page(path: &Path, settings: &Settings, paths: &Paths) -> DocPage {
        let fonts = Rc::new(RefCell::new(Fonts::new()));
        let mut page = DocPage::open(path, settings, Scheme::Dark, fonts).unwrap();
        page.responses.paths = paths.clone();
        paint(&mut page);
        page
    }

    fn paint(page: &mut DocPage) {
        let mut pixels = vec![0u32; 700 * 400];
        page.paint(&mut Canvas::new(&mut pixels, 700, 400), 1.0);
    }

    fn press(page: &mut DocPage, key: &str) {
        page.handle_input(&KeyInput::named(key));
    }

    fn finish_search(page: &mut DocPage) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while page.responses.busy() {
            assert!(Instant::now() < deadline, "the search never finished");
            page.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn ask(page: &mut DocPage) {
        press(page, "?");
        finish_search(page);
    }

    /// Send one key to the picker.
    fn pick(page: &mut DocPage, key: &str) {
        let picker = page.overlay.turns_mut().expect("the response picker");
        picker.key_input(&KeyInput::named(key));
        page.poll_overlay();
    }

    fn message(page: &DocPage) -> String {
        page.nav.status_view(page.now_ms()).message
    }

    fn opened(page: &mut DocPage) -> Option<Handoff> {
        page.take_requests()
            .into_iter()
            .find_map(|request| match request {
                WindowRequest::Open(handoff) => Some(handoff),
                _ => None,
            })
    }

    fn text_of(handoff: &Handoff) -> String {
        std::fs::read_to_string(&handoff.path).unwrap()
    }

    #[test]
    fn should_highlight_the_shown_response_among_later_ones_when_question_mark_is_pressed() {
        let world = World::new("highlight");
        let path = world.read(&["one", "two"], "1");
        world.session(&["one", "two", "three"]);
        let mut page = world.open(&path, &Settings::default());
        ask(&mut page);
        let picker = page.overlay.turns_mut().unwrap();
        assert_eq!(picker.row_count(), 3);
        assert_eq!(picker.selected(), Some(2));
        paint(&mut page);
    }

    #[test]
    fn should_ask_the_window_for_the_response_when_one_is_picked() {
        let world = World::new("pick");
        let path = world.read(&["one", "two"], "1");
        world.session(&["one", "two", "three"]);
        let mut page = world.open(&path, &Settings::default());
        ask(&mut page);
        pick(&mut page, "k");
        pick(&mut page, "enter");
        assert!(!page.overlay.is_open());
        assert_eq!(text_of(&opened(&mut page).unwrap()), "two");
        assert!(!page.closing());
    }

    #[test]
    fn should_return_to_the_page_as_it_was_when_the_picker_is_dismissed() {
        let world = World::new("dismiss");
        let long: String = (0..60).map(|n| format!("Paragraph {n}.\n\n")).collect();
        let path = world.read(&[&long], "0");
        world.session(&[&long, "two"]);
        let mut page = world.open(&path, &Settings::default());
        press(&mut page, "G");
        paint(&mut page);
        let before = (page.scroll(), page.position());
        assert!(before.0 > 0.0);
        for key in ["escape", "q"] {
            ask(&mut page);
            paint(&mut page);
            pick(&mut page, "k");
            pick(&mut page, key);
            assert!(!page.overlay.is_open(), "{key}");
            paint(&mut page);
            assert_eq!((page.scroll(), page.position()), before, "{key}");
            assert!(page.take_requests().is_empty(), "{key}");
            assert!(!page.closing(), "{key}");
        }
    }

    #[test]
    fn should_stay_on_the_page_when_the_shown_response_is_picked() {
        let world = World::new("same");
        let path = world.read(&["one"], "0");
        world.session(&["one", "two"]);
        let mut page = world.open(&path, &Settings::default());
        ask(&mut page);
        pick(&mut page, "enter");
        assert!(!page.overlay.is_open());
        assert_eq!(
            opened(&mut page),
            None,
            "no second page that lacks this one's comments"
        );
    }

    #[test]
    fn should_open_the_one_response_when_the_page_shows_several() {
        let world = World::new("several");
        let path = world.read(&["one", "two"], "0..2");
        world.session(&["one", "two"]);
        let mut page = world.open(&path, &Settings::default());
        ask(&mut page);
        assert_eq!(page.overlay.turns_mut().unwrap().selected(), Some(0));
        pick(&mut page, "enter");
        assert_eq!(text_of(&opened(&mut page).unwrap()), "two");
    }

    #[test]
    fn should_select_the_newest_when_the_page_is_not_in_the_session() {
        let world = World::new("absent");
        let path = world.read(&["compacted away"], "0");
        world.session(&["one", "two"]);
        let mut page = world.open(&path, &Settings::default());
        ask(&mut page);
        assert_eq!(page.overlay.turns_mut().unwrap().selected(), Some(0));
        pick(&mut page, "enter");
        assert_eq!(text_of(&opened(&mut page).unwrap()), "two");
    }

    #[test]
    fn should_point_to_help_when_there_is_no_list_to_show() {
        let world = World::new("refuse");
        let file = world.dir.join("notes.md");
        std::fs::write(&file, "# Notes\n").unwrap();
        let lost = world.read(&["one"], "0");
        for (path, reason) in [
            (file, "Not an agent response"),
            (lost, "session was not found"),
        ] {
            let mut page = world.open(&path, &Settings::default());
            ask(&mut page);
            assert!(!page.overlay.is_open());
            let message = message(&page);
            assert!(message.contains(reason), "{message}");
            assert!(message.contains(":help"), "{message}");
        }
    }

    #[test]
    fn should_call_the_search_off_when_another_key_is_pressed_first() {
        let world = World::new("cancel");
        let path = world.read(&["one"], "0");
        world.session(&["one", "two"]);
        let mut page = world.open(&path, &Settings::default());
        press(&mut page, "?");
        press(&mut page, "?");
        assert!(page.responses.busy(), "a repeat does not stop it");
        press(&mut page, "j");
        assert!(!page.responses.busy());
        page.tick();
        assert!(!page.overlay.is_open());
    }

    #[test]
    fn should_use_the_remapped_key_when_the_settings_name_one() {
        let world = World::new("remap");
        let path = world.read(&["one"], "0");
        world.session(&["one"]);
        let keys = "[view.keys]\nresponses = \"f4\"\nhelp = \"?\"\n";
        let mut page = world.open(&path, &Settings::parse(keys).unwrap());
        ask(&mut page);
        assert!(!page.overlay.is_open());
        assert!(page.nav.help_view().is_some());
        press(&mut page, "escape");
        press(&mut page, "f4");
        finish_search(&mut page);
        assert!(page.overlay.is_open());
    }

    struct RecordingCloser(Rc<RefCell<Vec<Handoff>>>);

    impl Closer for RecordingCloser {
        fn close(&self, _: CloseKind) -> bool {
            true
        }

        fn open(&self, handoff: &Handoff) -> bool {
            self.0.borrow_mut().push(handoff.clone());
            true
        }
    }

    #[test]
    fn should_open_a_window_and_keep_the_picker_when_ctrl_enter_is_pressed() {
        let world = World::new("aside");
        let path = world.read(&["one"], "0");
        world.session(&["one", "two"]);
        let windows = Rc::new(RefCell::new(Vec::new()));
        let mut page = world
            .open(&path, &Settings::default())
            .with_closer(Box::new(RecordingCloser(windows.clone())));
        ask(&mut page);
        pick(&mut page, "ctrl+enter");
        assert!(windows.borrow().is_empty(), "the page is open here already");
        pick(&mut page, "k");
        pick(&mut page, "ctrl+enter");
        assert!(page.overlay.is_open());
        assert_eq!(windows.borrow().len(), 1);
        assert_eq!(text_of(&windows.borrow()[0]), "two");
        assert!(page.take_requests().is_empty());
    }

    #[test]
    fn should_keep_unsaved_feedback_and_the_place_when_switching_and_going_back() {
        let world = World::new("switch");
        let question = "## Questions\n\n1. Which one?\n   - Postgres\n   - SQLite\n";
        let path = world.read(&[question, "two"], "1");
        world.session(&[question, "two"]);
        let paths = world.paths.clone();
        let build = move |handoff: &Handoff| {
            let settings = Settings::default();
            let page = open_page(&handoff.path, &settings, &paths).with_mode(Mode::Agent);
            let feedback = Feedback::new(handoff.clone(), page.title(), &settings);
            let mut page = page.with_feedback(feedback);
            paint(&mut page);
            page
        };
        let handoff = picker::handoff_for(&path, Scheme::Dark).unwrap();
        let mut page = build(&handoff);
        press(&mut page, "Q");
        press(&mut page, "2");
        assert!(page.modified(), "an answer that is not saved");
        paint(&mut page);
        ask(&mut page);
        pick(&mut page, "k");
        pick(&mut page, "enter");
        assert!(page.modified());
        let place = page.position();
        let next = opened(&mut page).unwrap();

        let mut factory: PageFactory = Box::new(move |handoff| Ok(Box::new(build(handoff))));
        let mut buffers = Buffers::new(Box::new(page));
        buffers.handle(WindowRequest::Open(next.clone()), &mut factory);
        assert_eq!(buffers.len(), 2);
        assert_eq!(buffers.current().buffer_path(), Some(next.path));
        buffers.jump(-1);
        assert_eq!(buffers.current().buffer_path(), Some(path.clone()));
        assert!(buffers.current().modified());
        assert_eq!(buffers.current().position(), place);
        let saved = AgentReplies::load(&sidecar_path(&path)).unwrap_or_default();
        assert!(saved.replies.is_empty(), "switching does not save or send");
    }
}
