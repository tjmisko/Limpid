//! The page of a window opened with no document (`limpid` alone): the picker
//! drawn over an empty background. Choosing a file makes it the window's
//! first buffer; dismissing the picker closes the window. It counts as no
//! buffer in `:ls` and the buffer commands.

use super::overlay::{Overlay, OverlayDone};
use crate::{
    nav::{
        command::{BufferCommand, ListKind},
        complete::PathBase,
    },
    paint::Canvas,
    picker::{self, FixedList, PickerScope},
    text::Fonts,
    theme::Theme,
    window::{Page, PointerEvent, WindowRequest},
};
use limpid_core::transport::Scheme;
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};
use winit::{event::KeyEvent, keyboard::ModifiersState, window::CursorIcon};

pub struct EmptyPage {
    overlay: Overlay,
    scope: PickerScope,
    root: PathBuf,
    theme: Theme,
    fonts: Rc<RefCell<Fonts>>,
    modifiers: ModifiersState,
    outbox: Vec<WindowRequest>,
    /// A message waiting for the picker, shown in its status slot.
    notice: Option<String>,
    closing: bool,
}

impl EmptyPage {
    /// The picker lists `scope`, searching files under `root`.
    pub fn new(scope: PickerScope, root: PathBuf, theme: Theme, fonts: Rc<RefCell<Fonts>>) -> Self {
        let mut page = Self {
            overlay: Overlay::default(),
            scope,
            root,
            theme,
            fonts,
            modifiers: ModifiersState::empty(),
            outbox: Vec::new(),
            notice: None,
            closing: false,
        };
        page.ensure_overlay();
        page
    }

    pub fn scheme(&self) -> Scheme {
        self.theme.scheme
    }

    pub fn overlay_open(&self) -> bool {
        self.overlay.is_open()
    }

    /// The picker comes back whenever nothing else is drawn, carrying any
    /// message the window sent meanwhile.
    fn ensure_overlay(&mut self) {
        if self.closing {
            return;
        }
        if !self.overlay.is_open() {
            self.overlay.start_scope(
                self.scope,
                self.root.clone(),
                self.path_base(),
                self.theme.clone(),
                self.fonts.clone(),
                self.modifiers,
            );
        }
        if let Some(notice) = self.notice.take() {
            self.overlay.set_notice(notice);
        }
    }

    /// Where a path typed here starts.
    fn path_base(&self) -> PathBase {
        PathBase::new(&self.root, None)
    }

    /// Take what the overlay chose, if it has finished.
    fn poll_overlay(&mut self) -> bool {
        let Some(done) = self.overlay.poll() else {
            return false;
        };
        match done {
            // Nothing is behind the picker: dismissing it closes the window.
            OverlayDone::Dismissed => self.closing = true,
            OverlayDone::Open(path) => self.open(&path),
            OverlayDone::Page(handoff) => self.outbox.push(WindowRequest::Open(handoff)),
            OverlayDone::Row(kind, row) => self.outbox.push(WindowRequest::Chose(kind, row)),
            OverlayDone::Command(BufferCommand::Edit(path)) => {
                let path = super::expand_path(&path, &self.root, None);
                // `:e DIR`: the picker over that directory instead.
                if path.is_dir() {
                    let root = limpid_platform::files::canonical(&path).unwrap_or(path);
                    self.overlay.start_scope(
                        PickerScope::All,
                        root,
                        self.path_base(),
                        self.theme.clone(),
                        self.fonts.clone(),
                        self.modifiers,
                    );
                } else {
                    self.open(&path);
                }
            }
            OverlayDone::Command(command) => {
                let command = self.expand_arguments(command);
                self.outbox.push(WindowRequest::Command(command));
            }
        }
        self.ensure_overlay();
        true
    }

    /// The window keeps an argument's path as given, so it is resolved here.
    fn expand_arguments(&self, command: BufferCommand) -> BufferCommand {
        let expand = |typed: &str| {
            super::expand_path(typed, &self.root, None)
                .to_string_lossy()
                .into_owned()
        };
        match command {
            BufferCommand::ArgAdd(path) => BufferCommand::ArgAdd(expand(&path)),
            BufferCommand::ArgDelete(path) => BufferCommand::ArgDelete(expand(&path)),
            other => other,
        }
    }

    fn open(&mut self, path: &std::path::Path) {
        match picker::handoff_for(path, self.theme.scheme) {
            Ok(handoff) => self.outbox.push(WindowRequest::Open(handoff)),
            Err(error) => self.notice = Some(error),
        }
    }
}

impl Page for EmptyPage {
    fn title(&self) -> String {
        "Limpid".into()
    }

    fn paint(&mut self, canvas: &mut Canvas, scale: f32) {
        canvas.clear(self.theme.bg);
        self.ensure_overlay();
        self.overlay.paint(canvas, scale);
    }

    fn key(&mut self, event: &KeyEvent) -> bool {
        self.overlay.key(event);
        self.poll_overlay();
        true
    }

    fn modifiers_changed(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
        self.overlay.modifiers_changed(modifiers);
    }

    fn pointer(&mut self, event: PointerEvent) -> bool {
        let changed = self.overlay.pointer(event);
        self.poll_overlay() || changed
    }

    fn cursor_icon(&self) -> CursorIcon {
        self.overlay.cursor_icon().unwrap_or_default()
    }

    fn close_requested(&mut self) {
        self.closing = true;
    }

    fn closing(&self) -> bool {
        self.closing
    }

    fn wants_ticks(&self) -> bool {
        self.overlay.wants_ticks()
    }

    fn tick_period(&self) -> Duration {
        self.overlay
            .tick_period()
            .unwrap_or(crate::window::TICK_INTERVAL)
    }

    fn tick(&mut self) -> bool {
        let changed = self.overlay.tick();
        self.poll_overlay() || changed
    }

    fn take_requests(&mut self) -> Vec<WindowRequest> {
        std::mem::take(&mut self.outbox)
    }

    fn show_message(&mut self, message: String) {
        self.notice = Some(message);
        self.ensure_overlay();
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

    fn is_placeholder(&self) -> bool {
        true
    }

    /// `:cd` from the picker: search the new directory. A list showing
    /// (`:ls`) stays; the picker that comes back after it searches there.
    fn set_working_dir(&mut self, dir: &std::path::Path) {
        if self.root == dir {
            return;
        }
        self.root = dir.to_path_buf();
        self.overlay.set_path_base(self.path_base());
        if self.overlay.is_open() && self.overlay.list_kind().is_none() {
            self.overlay = Overlay::default();
        }
        self.ensure_overlay();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picker::Picked;

    fn empty() -> EmptyPage {
        EmptyPage::new(
            PickerScope::RecentOnly,
            std::env::temp_dir(),
            Theme::dark(),
            Rc::new(RefCell::new(Fonts::new())),
        )
    }

    #[test]
    fn should_open_with_the_picker_showing() {
        let page = empty();
        assert!(page.overlay_open());
        assert!(page.is_placeholder());
        assert!(!page.closing());
    }

    #[test]
    fn should_close_the_window_when_the_picker_is_dismissed() {
        let mut page = empty();
        page.overlay.finish_with(Picked::Dismissed);
        page.poll_overlay();
        assert!(page.closing());
        assert!(!page.overlay_open(), "the picker does not come back");
    }

    #[test]
    fn should_ask_the_window_for_the_chosen_file() {
        let dir = std::env::temp_dir().join(format!("limpid-empty-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("chosen.md");
        std::fs::write(&file, "# Chosen\n").unwrap();
        let mut page = empty();
        page.overlay.finish_with(Picked::Path(file.clone()));
        page.poll_overlay();
        let requests = page.take_requests();
        assert!(
            matches!(&requests[..], [WindowRequest::Open(handoff)] if handoff.path == limpid_platform::files::canonical(&file).unwrap()),
            "{requests:?}"
        );
        assert!(!page.closing());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_pass_buffer_commands_up_and_bring_the_picker_back_with_the_answer() {
        let mut page = empty();
        page.overlay
            .finish_with(Picked::Command(BufferCommand::List(ListKind::Buffers)));
        page.poll_overlay();
        assert_eq!(
            page.take_requests(),
            vec![WindowRequest::Command(BufferCommand::List(
                ListKind::Buffers
            ))]
        );
        assert!(page.overlay_open(), "the picker is back");
        page.show_message("E23: No alternate buffer".into());
        assert!(page.overlay_open());
    }

    #[test]
    fn should_search_the_new_directory_when_the_window_changes_directory() {
        let mut page = empty();
        let dir = std::env::temp_dir().join(format!("limpid-empty-cd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        page.set_working_dir(&dir);
        assert_eq!(page.overlay.picker_root(), Some(dir.as_path()));
        assert!(page.overlay_open());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_a_list_showing_when_the_window_changes_directory() {
        let mut page = empty();
        page.show_list(
            ListKind::Buffers,
            FixedList {
                heading: "Buffers".into(),
                rows: Vec::new(),
                selected: 0,
                noun: "buffers".into(),
            },
        );
        page.set_working_dir(std::path::Path::new("/"));
        assert_eq!(page.overlay.list_kind(), Some(ListKind::Buffers));
    }

    #[test]
    fn should_open_an_edit_path_relative_to_its_directory() {
        let dir = std::env::temp_dir().join(format!("limpid-empty-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plan.md"), "# Plan\n").unwrap();
        let mut page = empty();
        page.set_working_dir(&dir);
        page.overlay
            .finish_with(Picked::Command(BufferCommand::Edit("plan.md".into())));
        page.poll_overlay();
        let requests = page.take_requests();
        assert!(
            matches!(&requests[..], [WindowRequest::Open(handoff)] if handoff.path == limpid_platform::files::canonical(dir.join("plan.md")).unwrap()),
            "{requests:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_resolve_argument_paths_from_its_directory() {
        let dir = std::env::temp_dir().join(format!("limpid-empty-args-{}", std::process::id()));
        let mut page = empty();
        page.set_working_dir(&dir);
        let expanded = dir.join("plan.md").to_string_lossy().into_owned();
        for (typed, wanted) in [
            (
                BufferCommand::ArgAdd("plan.md".into()),
                BufferCommand::ArgAdd(expanded.clone()),
            ),
            (
                BufferCommand::ArgDelete("plan.md".into()),
                BufferCommand::ArgDelete(expanded.clone()),
            ),
        ] {
            page.overlay.finish_with(Picked::Command(typed));
            page.poll_overlay();
            assert_eq!(page.take_requests(), vec![WindowRequest::Command(wanted)]);
        }
    }

    #[test]
    fn should_complete_from_the_window_directory_when_the_picker_searches_another() {
        let dir = std::env::temp_dir().join(format!("limpid-empty-base-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("plans")).unwrap();
        let base = |page: &EmptyPage| page.overlay.picker().unwrap().path_base().clone();
        let mut page = empty();
        assert_eq!(base(&page).cwd, std::env::temp_dir());
        page.set_working_dir(&dir);
        assert_eq!(base(&page).cwd, dir);
        page.overlay
            .finish_with(Picked::Command(BufferCommand::Edit("plans".into())));
        page.poll_overlay();
        assert_eq!(base(&page).cwd, dir, "`:e DIR` does not change directory");
        page.show_list(
            ListKind::Buffers,
            FixedList {
                heading: "Buffers".into(),
                rows: Vec::new(),
                selected: 0,
                noun: "buffers".into(),
            },
        );
        page.set_working_dir(&dir.join("plans"));
        assert_eq!(
            base(&page).cwd,
            dir.join("plans"),
            "the list that stays too"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_pick_under_a_directory_when_edit_names_one() {
        let dir =
            std::env::temp_dir().join(format!("limpid-empty-edit-dir-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("plans")).unwrap();
        let mut page = empty();
        page.set_working_dir(&dir);
        page.overlay
            .finish_with(Picked::Command(BufferCommand::Edit("plans".into())));
        page.poll_overlay();
        assert!(page.take_requests().is_empty(), "a directory is not a page");
        assert_eq!(
            page.overlay.picker_root(),
            Some(
                limpid_platform::files::canonical(dir.join("plans"))
                    .unwrap()
                    .as_path()
            )
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_close_on_a_window_close_request() {
        let mut page = empty();
        page.close_requested();
        assert!(page.closing());
    }
}
