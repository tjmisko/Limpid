//! The `ctrl+y` menu, which lists the code, URLs and paths in a block. This
//! module draws the menu and handles its keys. The page opens it and does the
//! yanking.

use super::{
    complete::popup::{Painter, footer},
    keymap::Chord,
    prompt::extent,
};
use crate::{
    paint::{Canvas, Rect},
    text::{Fonts, TextBlock},
    theme::{Color, Theme},
};
use std::ops::Range;

/// The most rows to show at once.
const ROWS: usize = 10;
/// The widest the menu can be, in CSS px.
const MAX_WIDTH: f32 = 560.0;
/// Space to leave around the menu, in CSS px.
const MARGIN: f32 = 6.0;
/// How many characters of a piece to lay out. Longer text never fits in a row.
const SHOWN_CHARS: usize = 300;

/// What a key did to the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuKey {
    Ignored,
    Moved,
    Close,
    /// Yank this text and close the menu.
    Yank(String),
}

/// Where the rows were last drawn, so that we can tell which one the mouse is on.
#[derive(Debug, Clone, PartialEq)]
struct Painted {
    rect: Rect,
    first_row_y: f32,
    row_height: f32,
    rows: Range<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Menu {
    pieces: Vec<String>,
    active: usize,
    /// The first visible row.
    top: usize,
    painted: Option<Painted>,
}

impl Menu {
    /// Create a menu, or return `None` if `pieces` is empty.
    pub fn new(pieces: Vec<String>) -> Option<Menu> {
        (!pieces.is_empty()).then_some(Menu {
            pieces,
            active: 0,
            top: 0,
            painted: None,
        })
    }

    /// Handle a key. `toggle` lists the keys that open the menu, which also close it.
    pub fn handle(&mut self, chord: &Chord, toggle: &[String]) -> MenuKey {
        if toggle.contains(&chord.to_string()) || (chord.ctrl && chord.key == "c") {
            return MenuKey::Close;
        }
        if chord.ctrl || chord.alt || chord.shift {
            return MenuKey::Ignored;
        }
        if let Some(number @ 1..) = chord.digit() {
            return self.yank_row(usize::from(number) - 1);
        }
        let last = self.pieces.len() - 1;
        let active = match chord.key.as_str() {
            "escape" | "q" => return MenuKey::Close,
            "enter" => return self.yank_row(self.active),
            "down" | "j" => (self.active + 1).min(last),
            "up" | "k" => self.active.saturating_sub(1),
            "home" => 0,
            "end" => last,
            _ => return MenuKey::Ignored,
        };
        if active == self.active {
            return MenuKey::Ignored;
        }
        self.active = active;
        MenuKey::Moved
    }

    fn yank_row(&self, row: usize) -> MenuKey {
        self.pieces
            .get(row)
            .map_or(MenuKey::Ignored, |piece| MenuKey::Yank(piece.clone()))
    }

    fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        let painted = self.painted.as_ref()?;
        if x < painted.rect.x || x >= painted.rect.right() || y < painted.first_row_y {
            return None;
        }
        let row = painted.rows.start + ((y - painted.first_row_y) / painted.row_height) as usize;
        painted.rows.contains(&row).then_some(row)
    }

    /// Highlight the row under the pointer. Returns whether the highlight moved.
    pub fn hover(&mut self, x: f32, y: f32) -> bool {
        let Some(row) = self.row_at(x, y).filter(|row| *row != self.active) else {
            return false;
        };
        self.active = row;
        true
    }

    /// Handle a click. Yanks the row under the pointer, or closes the menu if the
    /// click is outside it.
    pub fn click(&self, x: f32, y: f32) -> MenuKey {
        if let Some(row) = self.row_at(x, y) {
            return self.yank_row(row);
        }
        let inside = self.painted.as_ref().is_some_and(|painted| {
            let rect = painted.rect;
            x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom()
        });
        if inside {
            MenuKey::Ignored
        } else {
            MenuKey::Close
        }
    }

    /// Draw the menu below `block`, or above it if there is no room below. `window`
    /// is the width and height of the window without the status bar.
    pub fn paint(
        &mut self,
        canvas: &mut Canvas,
        fonts: &mut Fonts,
        theme: &Theme,
        scale: f32,
        block: Rect,
        window: (f32, f32),
    ) {
        self.painted = None;
        let size = (theme.font_size * 0.85 * scale).max(11.0 * scale);
        let row_height = size * 1.4 + 6.0 * scale;
        let (pad_x, pad_y, margin) = (12.0 * scale, 5.0 * scale, MARGIN * scale);
        let (width, height) = window;
        let fitting = ((height - 2.0 * (margin + pad_y)) / row_height).floor();
        let widest = (width - 2.0 * margin).min(MAX_WIDTH * scale) - 2.0 * pad_x;
        if fitting < 1.0 || widest < size {
            return;
        }
        let fitting = fitting as usize;
        let mut shown = self.pieces.len().min(ROWS).min(fitting);
        let scrolls = shown < self.pieces.len();
        let has_footer = scrolls && fitting > 1;
        if has_footer {
            shown = shown.min(fitting - 1);
        }
        // Scroll just enough to show the highlighted row.
        self.top = self
            .top
            .clamp((self.active + 1).saturating_sub(shown), self.active)
            .min(self.pieces.len() - shown);
        let rows = self.top..self.top + shown;

        let mut painter = Painter { fonts, theme, size };
        let number_width = extent(&painter.shape(&self.pieces.len().to_string(), theme.muted));
        let text_x = number_width + 12.0 * scale;
        let room = (widest - text_x).max(size);
        let texts: Vec<(TextBlock, TextBlock, Color)> = rows
            .clone()
            .map(|at| {
                let color = if at == self.active {
                    theme.teal
                } else {
                    theme.ink
                };
                let number = painter.shape(&(at + 1).to_string(), theme.muted);
                let text = painter.shape_within(&shown_text(&self.pieces[at]), color, room);
                (number, text, color)
            })
            .collect();
        let note = footer(self.pieces.len(), Some(self.active), shown, false)
            .filter(|_| has_footer)
            .map(|note| painter.shape(&note, theme.muted));
        let content = texts
            .iter()
            .map(|(_, text, _)| text_x + extent(text))
            .chain(note.as_ref().map(extent))
            .fold(0.0, f32::max);
        let lines = shown + usize::from(note.is_some());
        let rect = place(
            block,
            content.min(widest) + 2.0 * pad_x,
            lines as f32 * row_height + 2.0 * pad_y,
            window,
            margin,
        );

        let radius = 6.0 * scale;
        canvas.fill_rounded_rect(rect, radius, theme.raised);
        canvas.stroke_rounded_rect(rect, radius, scale.round().max(1.0), theme.rule);
        let first_row_y = rect.y + pad_y;
        let x = rect.x + pad_x;
        for (line, (number, text, color)) in texts.iter().enumerate() {
            let y = first_row_y + line as f32 * row_height;
            if rows.start + line == self.active {
                let row = Rect::new(
                    rect.x + 4.0 * scale,
                    y,
                    rect.w - 8.0 * scale,
                    row_height - scale,
                );
                canvas.fill_rounded_rect(row, 4.0 * scale, theme.selection);
            }
            let y = y + 3.0 * scale;
            let number_x = x + number_width - extent(number);
            canvas.draw_text(painter.fonts, number, number_x, y, theme.muted);
            canvas.draw_text(painter.fonts, text, x + text_x, y, *color);
        }
        if let Some(note) = note {
            let y = first_row_y + shown as f32 * row_height + 3.0 * scale;
            canvas.draw_text(painter.fonts, &note, x, y, theme.muted);
        }
        self.painted = Some(Painted {
            rect,
            first_row_y,
            row_height,
            rows,
        });
    }
}

/// Return `piece` as one line of text, cut to a length that is enough for a row.
fn shown_text(piece: &str) -> String {
    piece
        .chars()
        .take(SHOWN_CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Choose where to put a menu of width `w` and height `h`. Try below `block`,
/// then above it, then as low in the window as it fits.
fn place(block: Rect, w: f32, h: f32, window: (f32, f32), margin: f32) -> Rect {
    let lowest = window.1 - margin - h;
    let below = block.bottom() + margin;
    let above = block.y - margin - h;
    let y = if below >= margin && below <= lowest {
        below
    } else if above >= margin && above <= lowest {
        above
    } else {
        lowest
    };
    let x = block.x.min(window.0 - margin - w).max(margin);
    Rect::new(x, y.max(0.0), w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOGGLE: &str = "ctrl+y";

    fn menu(count: usize) -> Menu {
        let pieces = (0..count).map(|at| format!("piece-{at}")).collect();
        Menu::new(pieces).unwrap()
    }

    fn press(menu: &mut Menu, key: &str) -> MenuKey {
        menu.handle(&Chord::parse(key).unwrap(), &[TOGGLE.to_owned()])
    }

    fn paint(menu: &mut Menu, width: u32, height: u32, scale: f32) {
        let mut pixels = vec![0; (width * height) as usize];
        let mut canvas = Canvas::new(&mut pixels, width, height);
        let theme = Theme::dark();
        menu.paint(
            &mut canvas,
            &mut Fonts::new(),
            &theme,
            scale,
            Rect::new(20.0, 20.0, 300.0, 30.0),
            (width as f32, height as f32),
        );
    }

    #[test]
    fn should_not_open_when_there_is_nothing_to_list() {
        assert_eq!(Menu::new(Vec::new()), None);
    }

    #[test]
    fn should_move_within_the_rows_when_pressing_j_k_and_arrows() {
        let mut menu = menu(3);
        assert_eq!(press(&mut menu, "k"), MenuKey::Ignored);
        assert_eq!(press(&mut menu, "j"), MenuKey::Moved);
        assert_eq!(press(&mut menu, "down"), MenuKey::Moved);
        assert_eq!(press(&mut menu, "j"), MenuKey::Ignored);
        assert_eq!(press(&mut menu, "up"), MenuKey::Moved);
        assert_eq!(
            press(&mut menu, "enter"),
            MenuKey::Yank("piece-1".to_owned())
        );
    }

    #[test]
    fn should_yank_by_number_when_the_row_exists() {
        let mut menu = menu(3);
        assert_eq!(press(&mut menu, "3"), MenuKey::Yank("piece-2".to_owned()));
        for key in ["4", "9", "0"] {
            assert_eq!(press(&mut menu, key), MenuKey::Ignored, "{key}");
        }
    }

    #[test]
    fn should_close_when_pressing_escape_q_or_the_key_that_opened_it() {
        for key in ["escape", "q", TOGGLE, "ctrl+c"] {
            assert_eq!(press(&mut menu(2), key), MenuKey::Close, "{key}");
        }
        for key in ["x", "ctrl+j", "shift+q", "y"] {
            assert_eq!(press(&mut menu(2), key), MenuKey::Ignored, "{key}");
        }
    }

    #[test]
    fn should_keep_the_highlighted_row_in_view_when_there_are_many() {
        let mut menu = menu(40);
        for _ in 0..39 {
            press(&mut menu, "j");
            paint(&mut menu, 600, 500, 1.0);
            let painted = menu.painted.as_ref().unwrap();
            assert!(painted.rows.contains(&menu.active));
            assert_eq!(painted.rows.len(), ROWS);
        }
        assert_eq!(menu.top, 30);
        press(&mut menu, "k");
        paint(&mut menu, 600, 500, 1.0);
        assert_eq!(menu.top, 30, "scrolls only when it must");
        press(&mut menu, "home");
        paint(&mut menu, 600, 500, 1.0);
        assert_eq!(menu.top, 0);
    }

    #[test]
    fn should_stay_in_the_window_when_the_block_is_near_or_past_an_edge() {
        let window = (600.0, 400.0);
        for block in [
            Rect::new(20.0, 20.0, 300.0, 30.0),
            Rect::new(560.0, 370.0, 300.0, 30.0),
            Rect::new(20.0, -500.0, 300.0, 2000.0),
            Rect::new(-50.0, -90.0, 300.0, 40.0),
            Rect::new(0.0, 900.0, 300.0, 40.0),
        ] {
            let rect = place(block, 200.0, 120.0, window, 6.0);
            assert!(rect.x >= 0.0 && rect.right() <= window.0, "{block:?}");
            assert!(rect.y >= 0.0 && rect.bottom() <= window.1, "{block:?}");
        }
        let block = Rect::new(20.0, 20.0, 300.0, 30.0);
        assert_eq!(place(block, 200.0, 120.0, window, 6.0).y, 56.0);
        let block = Rect::new(20.0, 350.0, 300.0, 30.0);
        assert_eq!(place(block, 200.0, 120.0, window, 6.0).y, 224.0);
    }

    #[test]
    fn should_not_panic_and_should_stay_inside_when_painting_odd_pieces_small() {
        let pieces = vec![
            "x".repeat(100_000),
            "日本語".repeat(500),
            "a\nb\tc".to_owned(),
            "é".to_owned(),
        ];
        for (width, height) in [(1, 1), (40, 60), (120, 95), (300, 30), (600, 400)] {
            for scale in [0.5, 1.0, 3.0] {
                let mut menu = Menu::new(pieces.clone()).unwrap();
                paint(&mut menu, width, height, scale);
                let Some(painted) = &menu.painted else {
                    continue;
                };
                let rect = painted.rect;
                assert!(rect.x >= 0.0 && rect.right() <= width as f32 + 0.5);
                assert!(rect.y >= 0.0 && rect.bottom() <= height as f32 + 0.5);
                assert_eq!(press(&mut menu, "1"), MenuKey::Yank("x".repeat(100_000)));
            }
        }
    }

    #[test]
    fn should_follow_the_pointer_when_it_moves_or_clicks() {
        let mut menu = menu(3);
        assert_eq!(menu.click(0.0, 0.0), MenuKey::Close, "not painted yet");
        paint(&mut menu, 600, 400, 1.0);
        let painted = menu.painted.clone().unwrap();
        let x = painted.rect.x + 5.0;
        let y = painted.first_row_y + 1.5 * painted.row_height;
        assert!(menu.hover(x, y));
        assert!(!menu.hover(x, y));
        assert_eq!(menu.active, 1);
        assert_eq!(menu.click(x, y), MenuKey::Yank("piece-1".to_owned()));
        assert_eq!(menu.click(x, painted.rect.y + 1.0), MenuKey::Ignored);
        assert_eq!(menu.click(599.0, 399.0), MenuKey::Close);
    }
}
