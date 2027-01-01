//! The path bar's place in the page: how many rows it takes, and where the
//! pointer is measured from below it.

use super::*;

impl DocPage {
    /// Show or hide the path bar. The next paint keeps the text where it is.
    pub(super) fn show_path_bar(&mut self, shown: bool) {
        if self.path_bar != shown {
            self.path_bar = shown;
            self.path_bar_shifting = true;
        }
    }

    /// Rows the path bar takes in a canvas `total` rows tall, none when it is
    /// off, the page is not a file, or the bars would leave too little of
    /// the document. The top bar is the one given up first.
    pub(super) fn path_bar_rows(&self, total: u32, scale: f32) -> u32 {
        let Some(_) = self
            .path_label
            .as_ref()
            .filter(|_| self.chrome && self.path_bar)
        else {
            return 0;
        };
        let rows = status::rows(&self.theme, scale);
        let bottom = status::height(&self.theme, scale);
        let bottom = if bottom < total as f32 { bottom } else { 0.0 };
        let left = total as f32 - bottom - rows as f32;
        if left >= 2.0 * rows as f32 { rows } else { 0 }
    }

    /// `event` with a pointer position measured from the top of the document
    /// rather than the window, so that it is negative over the path bar.
    pub(super) fn below_path_bar(&self, event: PointerEvent) -> PointerEvent {
        match event {
            PointerEvent::Moved { x, y } => PointerEvent::Moved {
                x,
                y: y - self.top_rows as f32,
            },
            other => other,
        }
    }

    /// A press while the pointer is over the path bar, which belongs to no
    /// block, rail entry or menu item.
    pub(super) fn pressed_on_path_bar(&self, event: &PointerEvent) -> bool {
        let over_bar = self.mouse_over_path_bar();
        let pressed = matches!(
            event,
            PointerEvent::Button {
                state: ElementState::Pressed,
                ..
            }
        );
        let scrolled = matches!(
            event,
            PointerEvent::Wheel { .. }
                | PointerEvent::Scroll { .. }
                | PointerEvent::HWheel { .. }
                | PointerEvent::HScroll { .. }
        );
        let menu_open = self.menu.is_some() || self.special_yank.is_some();
        over_bar && !menu_open && (pressed || scrolled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nav::{keymap::KeyInput, progress, status::Place};
    use winit::event::MouseButton;

    const PATH: &str = "/srv/notes/plan.md";

    fn page_with(source: &str, settings: &Settings) -> DocPage {
        let mut page = DocPage::from_source(
            source,
            "t".into(),
            settings,
            Scheme::Dark,
            Rc::new(RefCell::new(crate::text::Fonts::new())),
        )
        .with_chrome(true);
        page.path_label = Some(PathLabel::of_file(Path::new(PATH), None));
        page
    }

    fn bar_page(source: &str) -> DocPage {
        let mut settings = Settings::default();
        settings.view.path_bar = true;
        page_with(source, &settings)
    }

    fn shot(page: &mut DocPage, width: u32, height: u32, scale: f32) -> Vec<u32> {
        let mut pixels = vec![0; (width * height) as usize];
        page.paint(&mut Canvas::new(&mut pixels, width, height), scale);
        pixels
    }

    fn at(pixels: &[u32], width: u32, x: u32, y: u32) -> u32 {
        pixels[(y * width + x) as usize]
    }

    /// The theme a page made from the default settings paints with.
    fn theme() -> Theme {
        bar_page("").theme.clone()
    }

    fn rows(scale: f32) -> u32 {
        status::rows(&theme(), scale)
    }

    fn numbered(count: usize) -> String {
        (0..count).map(|n| format!("line {n}\n\n")).collect()
    }

    fn moved(page: &mut DocPage, x: f32, y: f32) -> bool {
        page.pointer(PointerEvent::Moved { x, y })
    }

    fn button(page: &mut DocPage, state: ElementState) -> bool {
        page.pointer(PointerEvent::Button {
            button: MouseButton::Left,
            state,
        })
    }

    /// Click at `(x, y)` of the window.
    fn click(page: &mut DocPage, x: f32, y: f32) {
        moved(page, x, y);
        button(page, ElementState::Pressed);
        button(page, ElementState::Released);
    }

    fn focused(page: &DocPage) -> String {
        let src = page.nav.cursor().src.clone().unwrap();
        page.doc.source[src].trim().to_owned()
    }

    /// Where block `index` is in the window, from its top, now.
    fn block_top(page: &DocPage, index: usize) -> f32 {
        let rect = page.layout.as_ref().unwrap().blocks[index].rect;
        page.top_rows as f32 + rect.y - page.scroll
    }

    #[test]
    fn should_paint_the_surface_and_a_rule_on_the_lower_edge_when_the_page_is_a_file() {
        for scale in [1.0, 2.0] {
            let theme = theme();
            let mut page = bar_page("one\n\ntwo\n");
            let pixels = shot(&mut page, 800, 600, scale);
            let bar = rows(scale);
            let rule = scale as u32;
            assert_eq!(at(&pixels, 800, 790, 0), theme.surface.to_pixel(), "top");
            assert_eq!(
                at(&pixels, 800, 790, bar - rule - 1),
                theme.surface.to_pixel()
            );
            assert_eq!(
                at(&pixels, 800, 790, bar - 1),
                theme.rule.to_pixel(),
                "rule"
            );
            assert_eq!(at(&pixels, 800, 790, bar), theme.bg.to_pixel(), "below");
        }
    }

    #[test]
    fn should_paint_the_directory_muted_and_the_name_strong_when_the_bar_fits_the_path() {
        let theme = theme();
        let mut page = bar_page("one\n\ntwo\n");
        let pixels = shot(&mut page, 800, 600, 1.0);
        let bar = rows(1.0) as usize;
        let row = &pixels[..bar * 800];
        // Every pixel in the bar: surface, rule, or a blend towards a text colour.
        let strong = theme.ink.to_pixel();
        let muted = theme.muted.to_pixel();
        let first_strong = row.iter().position(|&pixel| pixel == strong).unwrap() % 800;
        let first_muted = row.iter().position(|&pixel| pixel == muted).unwrap() % 800;
        let last_muted = row.iter().rposition(|&pixel| pixel == muted).unwrap() % 800;
        assert!(first_muted < first_strong, "directory first");
        assert!(
            last_muted < first_strong + 40,
            "the name after the directory"
        );
    }

    #[test]
    fn should_show_no_bar_when_the_page_has_no_file() {
        let mut page = bar_page("one\n\ntwo\n");
        page.path_label = None;
        let pixels = shot(&mut page, 800, 600, 1.0);
        assert_eq!(at(&pixels, 800, 790, 0), theme().bg.to_pixel());
        assert_eq!(page.top_rows, 0);
    }

    #[test]
    fn should_show_no_bar_when_the_setting_is_off() {
        let mut settings = Settings::default();
        settings.view.path_bar = false;
        let mut page = page_with("one\n\ntwo\n", &settings);
        let pixels = shot(&mut page, 800, 600, 1.0);
        assert_eq!(at(&pixels, 800, 790, 0), theme().bg.to_pixel());
        page.set_path_bar(true);
        let pixels = shot(&mut page, 800, 600, 1.0);
        assert_eq!(at(&pixels, 800, 790, 0), theme().surface.to_pixel());
    }

    #[test]
    fn should_paint_the_same_pixels_as_before_when_chrome_is_off() {
        let mut bare = bar_page("one\n\ntwo\n").with_chrome(false);
        let mut without = bar_page("one\n\ntwo\n").with_chrome(false);
        without.path_label = None;
        assert_eq!(
            shot(&mut bare, 600, 400, 2.0),
            shot(&mut without, 600, 400, 2.0)
        );
        assert_eq!(bare.top_rows, 0);
    }

    #[test]
    fn should_start_the_document_below_the_bar_when_the_bar_shows() {
        let mut with = bar_page(&numbered(40));
        let mut without = bar_page(&numbered(40));
        without.path_bar = false;
        shot(&mut with, 800, 600, 1.0);
        shot(&mut without, 800, 600, 1.0);
        assert_eq!(
            with.viewport_height + rows(1.0) as f32,
            without.viewport_height
        );
        // The same rows of the document, shifted down by the bar.
        let (a, b) = (
            shot(&mut with, 800, 600, 1.0),
            shot(&mut without, 800, 600, 1.0),
        );
        let bar = rows(1.0) as usize;
        let status = status::height(&theme(), 1.0) as usize;
        let shown = 600 - bar - status;
        assert_eq!(
            a[bar * 800..(bar + shown - 1) * 800],
            b[..(shown - 1) * 800]
        );
    }

    #[test]
    fn should_toggle_and_ask_the_window_to_carry_it_when_f2_is_pressed() {
        let mut page = bar_page("one\n\ntwo\n");
        shot(&mut page, 800, 600, 1.0);
        assert!(page.handle_input(&KeyInput::named("f8")));
        assert_eq!(
            page.take_requests(),
            vec![WindowRequest::Command(BufferCommand::PathBar(false))]
        );
        let pixels = shot(&mut page, 800, 600, 1.0);
        assert_eq!(at(&pixels, 800, 790, 0), theme().bg.to_pixel());
        page.handle_input(&KeyInput::named("f8"));
        assert_eq!(
            page.take_requests(),
            vec![WindowRequest::Command(BufferCommand::PathBar(true))]
        );
        let pixels = shot(&mut page, 800, 600, 1.0);
        assert_eq!(at(&pixels, 800, 790, 0), theme().surface.to_pixel());
    }

    #[test]
    fn should_keep_the_same_text_where_it_is_when_the_bar_is_toggled() {
        for scale in [1.0, 2.0] {
            let mut page = bar_page(&numbered(60));
            shot(&mut page, 800, 600, scale);
            page.scroll = 900.0;
            shot(&mut page, 800, 600, scale);
            let probe = page
                .layout
                .as_ref()
                .unwrap()
                .blocks
                .iter()
                .position(|block| block.rect.y > page.scroll + 100.0)
                .unwrap();
            let before = block_top(&page, probe);
            page.set_path_bar(false);
            shot(&mut page, 800, 600, scale);
            assert_eq!(block_top(&page, probe), before, "hiding, scale {scale}");
            page.set_path_bar(true);
            shot(&mut page, 800, 600, scale);
            assert_eq!(block_top(&page, probe), before, "showing, scale {scale}");
        }
    }

    #[test]
    fn should_not_scroll_above_the_top_when_the_bar_is_shown_at_the_top() {
        let mut settings = Settings::default();
        settings.view.path_bar = false;
        let mut page = page_with(&numbered(10), &settings);
        shot(&mut page, 800, 600, 1.0);
        page.set_path_bar(true);
        shot(&mut page, 800, 600, 1.0);
        assert_eq!(page.scroll, 0.0);
        page.set_path_bar(false);
        shot(&mut page, 800, 600, 1.0);
        assert_eq!(page.scroll, 0.0);
    }

    #[test]
    fn should_reach_the_end_and_say_bottom_when_the_bar_takes_rows() {
        let mut page = bar_page(&numbered(60));
        shot(&mut page, 800, 400, 1.0);
        page.handle_input(&KeyInput::named("G"));
        shot(&mut page, 800, 400, 1.0);
        let layout = page.layout.as_ref().unwrap();
        let last = layout.blocks.last().unwrap().rect;
        assert!(last.bottom() <= page.scroll + page.viewport_height + 0.5);
        assert_eq!(
            progress::place(layout, &page.doc, page.scroll, page.viewport_height),
            Some(Place::Bottom)
        );
        page.handle_input(&KeyInput::named("g"));
        page.handle_input(&KeyInput::named("g"));
        shot(&mut page, 800, 400, 1.0);
        let layout = page.layout.as_ref().unwrap();
        assert_eq!(
            progress::place(layout, &page.doc, page.scroll, page.viewport_height),
            Some(Place::Top)
        );
    }

    #[test]
    fn should_align_the_focused_block_inside_the_document_when_the_bar_shows() {
        for key in ["z t", "z z", "z b"] {
            let mut page = bar_page(&numbered(60));
            shot(&mut page, 800, 600, 1.0);
            for _ in 0..30 {
                page.handle_input(&KeyInput::named("j"));
            }
            for chord in key.split(' ') {
                page.handle_input(&KeyInput::named(chord));
            }
            shot(&mut page, 800, 600, 1.0);
            let focus = page.nav.cursor().src.clone().unwrap();
            let layout = page.layout.as_ref().unwrap();
            let block = layout.block_for_src(focus.start).unwrap();
            let top = block_top(&page, block);
            let bottom = top + layout.blocks[block].rect.h;
            assert!(
                top >= rows(1.0) as f32 - 0.5 && bottom <= 600.0,
                "{key}: block spans {top}..{bottom}"
            );
        }
    }

    #[test]
    fn should_hit_the_same_block_with_the_bar_on_and_off_when_clicking() {
        for scale in [1.0, 2.0] {
            for index in [0, 2, 4] {
                let mut hits = Vec::new();
                for bar in [true, false] {
                    let mut page = bar_page(&numbered(30));
                    page.path_bar = bar;
                    shot(&mut page, 800, 1200, scale);
                    let rect = page.layout.as_ref().unwrap().blocks[index].rect;
                    let x = page.layout.as_ref().unwrap().column_x + 10.0;
                    let y = block_top(&page, index) + rect.h / 2.0;
                    click(&mut page, x, y);
                    hits.push(focused(&page));
                }
                assert_eq!(hits[0], hits[1], "block {index} at scale {scale}");
                assert_eq!(hits[0], format!("line {index}"));
            }
        }
    }

    #[test]
    fn should_jump_to_the_same_section_with_the_bar_on_and_off_when_clicking_the_rail() {
        let sections: String = (0..10)
            .map(|n| format!("## Section {n}\n\n{}", "body\n\n".repeat(30)))
            .collect();
        let mut jumped = Vec::new();
        for bar in [true, false] {
            let mut page = bar_page(&sections);
            page.path_bar = bar;
            shot(&mut page, 1400, 600, 1.0);
            let rail = page.layout.as_ref().unwrap().rail.as_ref().unwrap();
            let entry = &rail.entries[5];
            let y = entry.top + entry.height / 2.0 + page.top_rows as f32;
            click(&mut page, 20.0, y);
            jumped.push(focused(&page));
        }
        assert_eq!(jumped, ["## Section 5", "## Section 5"]);
    }

    #[test]
    fn should_do_nothing_to_the_document_when_the_bar_is_clicked() {
        let mut page = bar_page(&numbered(30));
        shot(&mut page, 800, 600, 1.0);
        let x = page.layout.as_ref().unwrap().column_x + 10.0;
        let second = block_top(&page, 1) + 2.0;
        click(&mut page, x, second);
        assert_eq!(focused(&page), "line 1");
        for y in [0.0, 5.0, rows(1.0) as f32 - 1.0] {
            moved(&mut page, x, y);
            assert!(!button(&mut page, ElementState::Pressed), "press at {y}");
            button(&mut page, ElementState::Released);
            assert_eq!(focused(&page), "line 1");
        }
    }

    #[test]
    fn should_ignore_the_wheel_when_the_pointer_is_over_the_bar() {
        let mut page = bar_page(&numbered(60));
        shot(&mut page, 800, 600, 1.0);
        moved(&mut page, 400.0, 3.0);
        assert!(!page.pointer(PointerEvent::Wheel { lines: 3.0 }));
        assert!(!page.pointer(PointerEvent::Scroll { dy: 50.0 }));
        assert_eq!(page.scroll, 0.0);
        moved(&mut page, 400.0, 300.0);
        assert!(page.pointer(PointerEvent::Wheel { lines: 3.0 }));
        assert!(page.scroll > 0.0);
    }

    #[test]
    fn should_scroll_up_when_a_drag_from_the_document_passes_over_the_bar() {
        let mut page = bar_page(&numbered(80));
        shot(&mut page, 800, 600, 1.0);
        page.scroll = 600.0;
        shot(&mut page, 800, 600, 1.0);
        let x = page.layout.as_ref().unwrap().column_x + 10.0;
        moved(&mut page, x, 300.0);
        button(&mut page, ElementState::Pressed);
        moved(&mut page, x, 200.0);
        assert!(page.drag_scroll_delta() == 0.0);
        moved(&mut page, x, 4.0);
        assert!(page.drag_scroll_delta() < 0.0, "over the bar");
        assert!(page.wants_ticks());
        page.tick();
        assert!(page.scroll < 600.0);
        button(&mut page, ElementState::Released);
        assert_eq!(page.drag_scroll_delta(), 0.0);
    }

    #[test]
    fn should_select_from_the_start_when_a_drag_ends_over_the_bar() {
        let mut page = bar_page(&numbered(30));
        shot(&mut page, 800, 600, 1.0);
        let x = page.layout.as_ref().unwrap().column_x + 10.0;
        let third = block_top(&page, 2) + 2.0;
        moved(&mut page, x, third);
        button(&mut page, ElementState::Pressed);
        moved(&mut page, x, 2.0);
        button(&mut page, ElementState::Released);
        let band = page.nav.bands(page.layout.as_ref().unwrap()).selection;
        assert!(band.is_some(), "the drag selected");
    }

    #[test]
    fn should_never_panic_or_take_too_much_when_the_window_is_tiny() {
        for scale in [1.0, 2.0, 3.0] {
            for zoom in [0.5, 1.0, 3.0] {
                for height in [0, 1, 20, 40, 60, 90, 130, 200, 400] {
                    for width in [1, 40, 300] {
                        let mut page = bar_page("# Title\n\ntext\n\n- a\n- b\n").with_zoom(zoom);
                        shot(&mut page, width, height, scale);
                        page.set_path_bar(false);
                        shot(&mut page, width, height, scale);
                        page.set_path_bar(true);
                        shot(&mut page, width, height, scale);
                        if page.top_rows > 0 {
                            assert!(
                                page.viewport_height >= 2.0 * page.top_rows as f32,
                                "{width}x{height} scale {scale} zoom {zoom}"
                            );
                        }
                        moved(&mut page, 0.0, 0.0);
                        page.pointer(PointerEvent::Wheel { lines: 1.0 });
                    }
                }
            }
        }
    }

    #[test]
    fn should_drop_the_top_bar_before_the_status_bar_when_the_window_is_short() {
        let mut page = bar_page("text\n");
        let scale = 1.0;
        let bar = rows(scale);
        let status = status::height(&theme(), scale) as u32;
        shot(&mut page, 600, status + 3 * bar - 1, scale);
        assert_eq!(page.top_rows, 0, "too short for both");
        assert!(page.viewport_height > 0.0, "the status bar stays");
        shot(&mut page, 600, status + 3 * bar, scale);
        assert_eq!(page.top_rows, bar);
    }

    #[test]
    fn should_name_the_file_by_its_absolute_path_when_the_page_is_opened_from_it() {
        let dir = std::env::temp_dir().join(format!("limpid-top-bar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.md");
        std::fs::write(&file, "text\n").unwrap();
        let page = DocPage::open(
            &file,
            &Settings::default(),
            Scheme::Dark,
            Rc::new(RefCell::new(crate::text::Fonts::new())),
        )
        .unwrap();
        let label = page.path_label.clone().unwrap();
        assert_eq!(label.name, "note.md");
        assert!(label.dir.starts_with('~') || std::path::Path::new(&label.dir).is_absolute());
        assert!(label.dir.ends_with(std::path::MAIN_SEPARATOR));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_not_show_the_local_copy_when_the_page_was_imported_from_a_remote() {
        let dir =
            std::env::temp_dir().join(format!("limpid-top-bar-remote-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("p.md");
        std::fs::write(&file, "text\n").unwrap();
        std::fs::write(
            dir.join("p.meta.json"),
            r#"{"remote":{"instance":"laptop","page_id":"abc123"}}"#,
        )
        .unwrap();
        let label = path_label_of(&file);
        assert_eq!(label.dir, "remote laptop \u{b7} ");
        assert_eq!(label.name, "abc123");
        std::fs::write(dir.join("p.meta.json"), r#"{"remote":{}}"#).unwrap();
        assert_eq!(path_label_of(&file).name, "remote page");
        std::fs::write(
            dir.join("p.meta.json"),
            r#"{"agent":"claude","remote":null}"#,
        )
        .unwrap();
        assert_eq!(
            path_label_of(&file).name,
            "p.md",
            "an agent page is its file"
        );
        assert_eq!(path_label_of(&file).about, None, "a page with no title");
        std::fs::write(
            dir.join("p.meta.json"),
            r#"{"agent":"claude","title":"Max zoom","cwd":"/work/limpid"}"#,
        )
        .unwrap();
        let label = path_label_of(&file);
        assert_eq!(label.about.unwrap().title, "Max zoom");
        assert_eq!(label.name, "p.md");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_paint_over_the_bar_like_the_status_bar_when_a_picker_is_open() {
        let mut page = bar_page("one\n\ntwo\n");
        shot(&mut page, 800, 600, 1.0);
        page.start_picker_in(PickScope::All, std::env::temp_dir());
        let pixels = shot(&mut page, 800, 600, 1.0);
        let theme = theme();
        let status = status::height(&theme, 1.0) as u32;
        // A scrim over the whole window changes the bar's rows and the
        // status bar's alike.
        assert_ne!(at(&pixels, 800, 790, 2), theme.surface.to_pixel());
        assert_ne!(
            at(&pixels, 800, 790, 600 - status + 2),
            theme.surface.to_pixel()
        );
    }
}
