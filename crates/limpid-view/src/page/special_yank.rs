//! Connects the `ctrl+y` menu to the page: finds what to list, places the menu
//! by the focused block, and yanks the choice.

use super::*;
use crate::{
    nav::{
        keymap::Action,
        special_yank::{Menu, MenuKey},
    },
    paint::Rect,
};
use limpid_core::yank_pieces;
use winit::event::MouseButton;

impl DocPage {
    /// Open the menu for the blocks at `stops`.
    pub(super) fn open_special_yank(&mut self, stops: &[Range<usize>]) {
        let pieces = yank_pieces::collect(&self.doc, stops);
        let Some(menu) = Menu::new(pieces) else {
            self.flash("nothing to yank here");
            return;
        };
        self.special_yank = Some(menu);
    }

    /// Return the focused block's rectangle in window coordinates.
    fn focused_rect(&self) -> Rect {
        self.layout
            .as_ref()
            .and_then(|layout| {
                let rect = self.nav.cursor().stop(layout)?.rect;
                let (x, y) = (layout.column_x + rect.x, rect.y - self.scroll);
                Some(Rect::new(x, y, rect.w, rect.h))
            })
            .unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0))
    }

    pub(super) fn special_yank_key(&mut self, input: &KeyInput) -> bool {
        let toggle = self.nav.keymap().bindings_of(Action::SpecialYank);
        let Some(menu) = self.special_yank.as_mut() else {
            return false;
        };
        let key = menu.handle(&input.chord, &toggle);
        self.finish_special_yank(key)
    }

    pub(super) fn special_yank_pointer(&mut self, event: PointerEvent) -> bool {
        let position = self.mouse_position();
        let Some(menu) = self.special_yank.as_mut() else {
            return false;
        };
        let key = match (event, position) {
            (PointerEvent::Moved { x, y }, _) => return menu.hover(x, y),
            (
                PointerEvent::Button {
                    button: MouseButton::Left,
                    state: ElementState::Pressed,
                },
                Some((x, y)),
            ) => menu.click(x, y),
            (
                PointerEvent::Button {
                    state: ElementState::Pressed,
                    ..
                },
                _,
            ) => MenuKey::Close,
            _ => MenuKey::Ignored,
        };
        self.finish_special_yank(key)
    }

    fn finish_special_yank(&mut self, key: MenuKey) -> bool {
        match key {
            MenuKey::Ignored => return false,
            MenuKey::Moved => return true,
            MenuKey::Close => {}
            MenuKey::Yank(text) => {
                let now = self.now_ms();
                self.with_nav(|nav, _, io| nav.yank_piece(&text, now, io));
            }
        }
        self.special_yank = None;
        true
    }

    pub(super) fn paint_special_yank(&mut self, canvas: &mut Canvas, scale: f32) {
        if self.special_yank.is_none() {
            return;
        }
        // Look the block up on every paint, because a resize or reload can move it.
        let block = self.focused_rect();
        let window = (self.viewport_width, self.viewport_height);
        let Some(menu) = self.special_yank.as_mut() else {
            return;
        };
        let mut fonts = self.fonts.borrow_mut();
        menu.paint(canvas, &mut fonts, &self.theme, scale, block, window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        nav::status::StateName,
        snapshot::{Image, render, write_png},
    };

    const EXAMPLE: &str = "- **Unmerged code:** the install came from `feat/live-restyle`, which is still uncommitted. Running `./install.sh` from `main` before it's merged would remove live restyling.\n- Plain words.\n";

    struct Copies(Rc<RefCell<Vec<String>>>);
    impl Clipboard for Copies {
        fn copy(&mut self, text: &str) -> Result<(), String> {
            self.0.borrow_mut().push(text.into());
            Ok(())
        }
    }

    struct Broken;
    impl Clipboard for Broken {
        fn copy(&mut self, _: &str) -> Result<(), String> {
            Err("wl-copy: not found".into())
        }
    }

    struct World {
        page: DocPage,
        copied: Rc<RefCell<Vec<String>>>,
    }

    fn open(source: &str, settings: &Settings) -> World {
        let copied = Rc::new(RefCell::new(Vec::new()));
        let page = DocPage::from_source(
            source,
            "yank".into(),
            settings,
            Scheme::Dark,
            Rc::new(RefCell::new(Fonts::new())),
        )
        .with_chrome(true)
        .with_clipboard(Box::new(Copies(copied.clone())));
        let mut world = World { page, copied };
        world.paint();
        world
    }

    impl World {
        fn new(source: &str) -> World {
            open(source, &Settings::default())
        }

        fn paint(&mut self) -> Image {
            render(&mut self.page, 900, 420, 1.0).unwrap()
        }

        fn press(&mut self, keys: &[&str]) {
            for key in keys {
                self.page.handle_input(&KeyInput::named(key));
                self.paint();
            }
        }

        fn is_open(&self) -> bool {
            self.page.special_yank.is_some()
        }

        fn message(&self) -> String {
            self.page.nav.status_view(self.page.now_ms()).message
        }

        fn copied(&self) -> Vec<String> {
            self.copied.borrow().clone()
        }
    }

    #[test]
    fn should_yank_the_chosen_piece_when_pressing_ctrl_y_and_enter() {
        let mut world = World::new(EXAMPLE);
        world.press(&["ctrl+y"]);
        assert!(world.is_open());
        world.press(&["j", "enter"]);
        assert!(!world.is_open());
        assert_eq!(world.copied(), ["./install.sh"]);
        assert_eq!(world.message(), "Yanked ./install.sh");
        world.press(&["ctrl+y", "3"]);
        assert_eq!(world.copied(), ["./install.sh", "main"]);
    }

    #[test]
    fn should_leave_the_page_alone_when_the_menu_is_closed_without_a_choice() {
        for key in ["escape", "q", "ctrl+y"] {
            let mut world = World::new(EXAMPLE);
            let focus = world.page.nav.cursor().src.clone();
            world.press(&["ctrl+y", "j", key]);
            assert!(!world.is_open(), "{key}");
            assert!(world.copied().is_empty(), "{key}");
            assert!(world.page.outbox.is_empty(), "{key} quits nothing");
            assert_eq!(world.page.nav.cursor().src, focus, "{key}");
        }
    }

    #[test]
    fn should_say_so_and_open_nothing_when_there_is_nothing_to_yank() {
        let mut world = World::new(EXAMPLE);
        world.press(&["j", "ctrl+y"]);
        assert!(!world.is_open());
        assert_eq!(world.message(), "nothing to yank here");
        let mut world = World::new("");
        world.press(&["ctrl+y"]);
        assert!(!world.is_open());
    }

    #[test]
    fn should_still_open_the_menu_when_there_is_one_piece() {
        let mut world = World::new("only `one`\n");
        world.press(&["ctrl+y"]);
        assert!(world.is_open());
        assert!(world.copied().is_empty());
    }

    #[test]
    fn should_list_the_whole_selection_when_in_visual_mode() {
        let mut world = World::new("`a`\n\n`b`\n\n`c`\n");
        world.press(&["v", "j", "ctrl+y", "escape"]);
        assert_eq!(world.page.nav.state(), StateName::Visual, "Esc keeps it");
        world.press(&["ctrl+y", "3"]);
        assert!(world.is_open(), "c is not selected");
        world.press(&["1"]);
        assert_eq!(world.copied(), ["a"]);
        assert_eq!(world.page.nav.state(), StateName::Page);
    }

    #[test]
    fn should_list_paths_and_urls_when_a_fenced_block_is_focused() {
        let mut world = World::new("```sh\ncurl https://a.io/x > ./x.txt\n```\n");
        world.press(&["ctrl+y", "2"]);
        assert_eq!(world.copied(), ["./x.txt"]);
    }

    #[test]
    fn should_open_and_close_with_the_new_key_when_it_is_remapped() {
        let settings = Settings::parse("[view.keys]\nspecial_yank = \"s\"\n").unwrap();
        let mut world = open(EXAMPLE, &settings);
        world.press(&["ctrl+y"]);
        assert!(!world.is_open());
        world.press(&["s"]);
        assert!(world.is_open());
        world.press(&["s"]);
        assert!(!world.is_open());
    }

    #[test]
    fn should_report_the_reason_when_the_clipboard_fails() {
        let mut world = World::new(EXAMPLE);
        world.page.clipboard = Box::new(Broken);
        world.press(&["ctrl+y", "1"]);
        assert_eq!(world.message(), "Yank failed: wl-copy: not found");
    }

    #[test]
    fn should_yank_a_row_when_it_is_clicked_and_close_when_clicking_outside() {
        let left = |state| PointerEvent::Button {
            button: MouseButton::Left,
            state,
        };
        let mut world = World::new(EXAMPLE);
        world.press(&["ctrl+y"]);
        let block = world.page.focused_rect();
        // The first row is just below the block.
        let (x, y) = (block.x + 30.0, block.bottom() + 20.0);
        world.page.pointer_at(PointerEvent::Moved { x, y }, 0);
        world.page.pointer_at(left(ElementState::Pressed), 0);
        world.page.pointer_at(left(ElementState::Released), 10);
        assert_eq!(world.copied(), ["feat/live-restyle"]);
        assert!(!world.is_open());

        world.press(&["ctrl+y"]);
        world.page.pointer_at(PointerEvent::Cancel, 20);
        assert!(world.is_open(), "the pointer leaving does not close it");
        world
            .page
            .pointer_at(PointerEvent::Moved { x: 1.0, y: 1.0 }, 30);
        world.page.pointer_at(left(ElementState::Pressed), 30);
        assert!(!world.is_open());
        assert_eq!(world.copied().len(), 1);
    }

    #[test]
    fn should_stay_beside_the_block_when_the_scale_changes_while_open() {
        let mut world = World::new(EXAMPLE);
        world.press(&["ctrl+y"]);
        render(&mut world.page, 900, 420, 2.0).unwrap();
        let block = world.page.focused_rect();
        let menu = world.page.special_yank.as_mut().unwrap();
        assert!(!menu.hover(block.x + 60.0, block.bottom() - 4.0));
        assert!(menu.hover(block.x + 60.0, block.bottom() + 90.0));
    }

    /// If `LIMPID_MENU_PNG` is set to a path, save the picture there.
    #[test]
    fn should_draw_the_menu_over_the_page_when_it_is_open() {
        let mut world = World::new(EXAMPLE);
        let before = world.paint();
        world.press(&["ctrl+y"]);
        let open = world.paint();
        assert_ne!(before.pixels, open.pixels);
        if let Some(path) = std::env::var_os("LIMPID_MENU_PNG") {
            let picture = render(&mut world.page, 900, 420, 2.0).unwrap();
            write_png(Path::new(&path), &picture).unwrap();
        }
        world.press(&["escape"]);
        assert_eq!(before.pixels, world.paint().pixels);
    }
}
