//! The box of candidates above the `:` bar.

use super::{ENTRY_LIMIT, Popup};
use crate::{
    nav::{
        command::{BAR_PAD_X, bar_rect, bar_text_size},
        prompt::extent,
    },
    paint::{Canvas, Rect},
    text::{Fonts, TextBlock, TextStyle},
    theme::{Color, Theme},
};
use std::ops::Range;

/// Most names shown at once.
const ROWS: usize = 10;

/// The names shown: `rows` of `total`, with the selected one among them.
fn window(total: usize, selected: Option<usize>, rows: usize) -> Range<usize> {
    let rows = rows.min(total);
    let start = selected
        .unwrap_or(0)
        .saturating_sub(rows / 2)
        .min(total - rows);
    start..start + rows
}

/// The line under the names: where the selection is when they do not all
/// show, and whether there may be more.
pub(crate) fn footer(
    total: usize,
    selected: Option<usize>,
    shown: usize,
    truncated: bool,
) -> Option<String> {
    if shown >= total && !truncated {
        return None;
    }
    let mut text = match selected {
        Some(at) => format!("{}/{total}", at + 1),
        None => format!("{total}"),
    };
    if truncated {
        text.push_str(&format!(" in the first {ENTRY_LIMIT} entries"));
    }
    Some(text)
}

/// Lays out the text of popup rows.
pub(crate) struct Painter<'a> {
    pub fonts: &'a mut Fonts,
    pub theme: &'a Theme,
    pub size: f32,
}

impl Painter<'_> {
    pub fn shape(&mut self, text: &str, color: Color) -> TextBlock {
        let mut block = TextBlock::new(self.fonts, self.size, self.size * 1.4);
        block.set_text(
            self.fonts,
            text,
            TextStyle::mono(color),
            &self.theme.families,
        );
        block.set_width(self.fonts, None);
        block
    }

    /// `text` in at most `width`, its end cut off with an ellipsis.
    pub fn shape_within(&mut self, text: &str, color: Color, width: f32) -> TextBlock {
        let mut block = self.shape(text, color);
        let mut keep = text.chars().count();
        while extent(&block) > width && keep > 0 {
            let share = (keep as f32 * width / extent(&block)) as usize;
            keep = share.min(keep - 1);
            let head: String = text.chars().take(keep).collect();
            block = self.shape(&format!("{head}…"), color);
        }
        block
    }
}

/// Paint `popup` above the bar [`super::super::command::paint_bar`] paints for
/// the same `scale` and `reserved`. Nothing when there is no room.
pub fn paint(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    theme: &Theme,
    scale: f32,
    reserved: f32,
    popup: Popup,
) {
    let Some(bar) = bar_rect(canvas, scale, reserved) else {
        return;
    };
    let size = bar_text_size(scale);
    let (pad_x, pad_y) = (BAR_PAD_X * scale, 5.0 * scale);
    let row_height = size * 1.4 + 4.0 * scale;
    let bottom = bar.y - 6.0 * scale;
    let fitting = ((bottom - 2.0 * pad_y - 8.0 * scale) / row_height).floor();
    if fitting < 1.0 {
        return;
    }
    let fitting = fitting as usize;

    // Each row's text and colour, and the selected row among them.
    let mut rows: Vec<(String, Color)> = Vec::new();
    let mut highlighted = None;
    match popup {
        Popup::Notice(text) => rows.push((text.to_owned(), theme.muted)),
        Popup::Names {
            names,
            selected,
            truncated,
        } => {
            let room = ROWS.min(fitting);
            let has_footer = footer(names.len(), selected, room, truncated).is_some();
            let room = if has_footer && room == fitting && room > 1 {
                room - 1
            } else {
                room
            };
            let shown = window(names.len(), selected, room);
            highlighted = selected.map(|at| at - shown.start);
            for at in shown.clone() {
                let color = if selected == Some(at) {
                    theme.teal
                } else {
                    theme.ink
                };
                rows.push((names[at].clone(), color));
            }
            let footer = footer(names.len(), selected, shown.len(), truncated);
            if let Some(footer) = footer.filter(|_| rows.len() < fitting) {
                rows.push((footer, theme.muted));
            }
        }
    }

    let mut painter = Painter { fonts, theme, size };
    let widest = bar.w - 2.0 * pad_x;
    let blocks: Vec<(TextBlock, Color)> = rows
        .iter()
        .map(|(text, color)| (painter.shape_within(text, *color, widest), *color))
        .collect();
    let text_width = blocks
        .iter()
        .map(|(block, _)| extent(block))
        .fold(0.0, f32::max);
    let height = blocks.len() as f32 * row_height + 2.0 * pad_y;
    let rect = Rect::new(
        bar.x,
        bottom - height,
        (text_width + 2.0 * pad_x).min(bar.w),
        height,
    );
    let radius = 6.0 * scale;
    canvas.fill_rounded_rect(rect, radius, theme.raised);
    canvas.stroke_rounded_rect(rect, radius, scale.round().max(1.0), theme.rule);
    for (at, (block, color)) in blocks.iter().enumerate() {
        let y = rect.y + pad_y + at as f32 * row_height;
        if highlighted == Some(at) {
            let row = Rect::new(
                rect.x + 4.0 * scale,
                y,
                rect.w - 8.0 * scale,
                row_height - scale,
            );
            canvas.fill_rounded_rect(row, 4.0 * scale, theme.selection);
        }
        canvas.draw_text(
            painter.fonts,
            block,
            rect.x + pad_x,
            y + 2.0 * scale,
            *color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(count: usize) -> Vec<String> {
        (0..count).map(|at| format!("file-{at}.md")).collect()
    }

    fn popup_pixels(width: usize, height: usize, scale: f32, popup: Popup) -> Vec<u32> {
        let theme = Theme::dark();
        let mut fonts = Fonts::new();
        let mut pixels = vec![theme.bg.to_pixel(); width * height];
        let mut canvas = Canvas::new(&mut pixels, width as u32, height as u32);
        paint(&mut canvas, &mut fonts, &theme, scale, 0.0, popup);
        pixels
    }

    #[test]
    fn should_keep_the_selected_name_in_the_window() {
        assert_eq!(window(3, None, 10), 0..3);
        assert_eq!(window(100, None, 10), 0..10);
        for at in 0..100 {
            let shown = window(100, Some(at), 10);
            assert!(shown.contains(&at) && shown.len() == 10 && shown.end <= 100);
        }
        assert_eq!(window(0, None, 10), 0..0);
        assert!(window(5, Some(4), 1).contains(&4));
    }

    #[test]
    fn should_count_the_names_only_when_some_are_out_of_view() {
        assert_eq!(footer(3, Some(1), 3, false), None);
        assert_eq!(footer(30, Some(1), 10, false).as_deref(), Some("2/30"));
        assert_eq!(footer(30, None, 10, false).as_deref(), Some("30"));
        assert_eq!(
            footer(3, None, 3, true).as_deref(),
            Some("3 in the first 10000 entries")
        );
    }

    #[test]
    fn should_paint_above_the_bar_and_mark_the_selected_name() {
        let names = names(30);
        let (width, height) = (600, 400);
        for scale in [1.0, 1.5] {
            let pixels = popup_pixels(
                width,
                height,
                scale,
                Popup::Names {
                    names: &names,
                    selected: Some(12),
                    truncated: false,
                },
            );
            let theme = Theme::dark();
            assert!(pixels.contains(&theme.raised.to_pixel()), "{scale}");
            let mut canvas_pixels = vec![0; width * height];
            let canvas = Canvas::new(&mut canvas_pixels, width as u32, height as u32);
            let bar = bar_rect(&canvas, scale, 0.0).unwrap();
            let below = &pixels[bar.y as usize * width..];
            assert!(below.iter().all(|pixel| *pixel == theme.bg.to_pixel()));
        }
    }

    #[test]
    fn should_not_panic_when_there_is_no_room() {
        let names = vec!["x".repeat(255), "日本語".repeat(80), "é".to_owned()];
        for (width, height) in [
            (1, 1),
            (40, 60),
            (90, 75),
            (120, 95),
            (200, 120),
            (600, 400),
        ] {
            for scale in [0.5, 1.0, 3.0] {
                for selected in [None, Some(0), Some(2)] {
                    popup_pixels(
                        width,
                        height,
                        scale,
                        Popup::Names {
                            names: &names,
                            selected,
                            truncated: true,
                        },
                    );
                }
                popup_pixels(width, height, scale, Popup::Notice("no matches"));
            }
        }
    }

    #[test]
    fn should_stay_inside_the_bar_when_a_name_is_long() {
        let names = vec!["w".repeat(255), "b".to_owned()];
        let (width, height) = (400, 300);
        let pixels = popup_pixels(
            width,
            height,
            1.0,
            Popup::Names {
                names: &names,
                selected: None,
                truncated: false,
            },
        );
        for row in pixels.chunks(width) {
            for pixel in &row[width - 21..] {
                assert_eq!(*pixel, Theme::dark().bg.to_pixel());
            }
        }
    }
}
