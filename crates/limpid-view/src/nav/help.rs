//! The list of keys that `:help` opens. It reads the current keymap, so it shows
//! any keys the user has changed. Its size follows the page's text, so it zooms
//! with the page.

use super::{
    ZoomStep,
    keymap::{Action, Chord, Keymap, Resolved},
    prompt::extent,
};
use crate::{
    paint::{Canvas, Rect},
    text::{Fonts, Span, TextBlock, TextStyle},
    theme::{Color, Theme},
};
use std::ops::Range;

/// What to show in the key list. `scroll` is the row at the top of the first
/// column, and `hint` is the footer text.
pub struct View<'a> {
    pub rows: &'a [Row],
    pub scroll: usize,
    pub hint: &'a str,
}

/// One row of the list: the keys and what they do. Rows in the same group must
/// be next to each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub group: &'static str,
    pub keys: String,
    pub what: &'static str,
}

/// How many lines `Ctrl-d` and `Ctrl-u` scroll.
const PAGE_LINES: usize = 8;

/// Goes between the keys in a row that lists several actions.
const SEPARATOR: &str = " / ";

/// Text size, as a fraction of the page's text size.
const TEXT_SHARE: f32 = 0.75;
/// The smallest text size we draw, in device px.
const SMALLEST_TEXT: f32 = 5.0;

enum Keys {
    /// The first key of each of these actions.
    Bound(&'static [Action]),
    /// The yank key, followed by each of these.
    Yank(&'static [&'static str]),
    /// Keys and commands that cannot be remapped.
    Fixed(&'static str),
}

type Group = (&'static str, &'static [(Keys, &'static str)]);

const GROUPS: &[Group] = &[
    (
        "Move",
        &[
            (
                Keys::Bound(&[Action::NextBlock, Action::PrevBlock]),
                "Next / previous block",
            ),
            (
                Keys::Bound(&[Action::SectionNext, Action::SectionPrev]),
                "Next / previous section",
            ),
            (
                Keys::Bound(&[Action::HalfPageDown, Action::HalfPageUp]),
                "Half page down / up",
            ),
            (
                Keys::Bound(&[Action::Top, Action::Bottom]),
                "First / last block",
            ),
            (
                Keys::Bound(&[Action::AlignTop, Action::AlignCenter, Action::AlignBottom]),
                "Block to top / center / bottom",
            ),
            (
                Keys::Bound(&[Action::ScrollLeft, Action::ScrollRight]),
                "Scroll sideways",
            ),
            (
                Keys::Bound(&[Action::JumpBack, Action::JumpForward]),
                "Jump back / forward",
            ),
        ],
    ),
    (
        "Find",
        &[
            (Keys::Bound(&[Action::SearchOpen]), "Search"),
            (
                Keys::Bound(&[Action::SearchNext, Action::SearchPrev]),
                "Next / previous match",
            ),
            (Keys::Bound(&[Action::GotoFile]), "Open named file"),
            (Keys::Bound(&[Action::AlternateBuffer]), "Previous page"),
        ],
    ),
    (
        "Reply",
        &[
            (Keys::Fixed("1-9"), "Pick option"),
            (Keys::Bound(&[Action::FirstUnanswered]), "First unanswered"),
            (Keys::Bound(&[Action::OpenReply]), "Edit reply"),
            (
                Keys::Bound(&[Action::Insert, Action::InsertStart, Action::InsertEnd]),
                "Edit at cursor / start / end",
            ),
            (
                Keys::Bound(&[Action::OpenComment, Action::OpenCommentAbove]),
                "Comment on / above block",
            ),
            (Keys::Bound(&[Action::EditBlock]), "Edit block"),
            (Keys::Bound(&[Action::DeleteComment]), "Delete comment"),
            (Keys::Bound(&[Action::DeleteLine]), "Cut reply"),
            (
                Keys::Bound(&[Action::PasteBelow, Action::PasteAbove]),
                "Paste below / above",
            ),
            (Keys::Bound(&[Action::Undo, Action::Redo]), "Undo / redo"),
            (Keys::Bound(&[Action::Review]), "Review reply"),
        ],
    ),
    (
        "Copy",
        &[
            (Keys::Yank(&["y", "is"]), "Block / section"),
            (Keys::Bound(&[Action::Visual]), "Select blocks"),
            (Keys::Bound(&[Action::SpecialYank]), "Code, URL or path"),
            (Keys::Bound(&[Action::YankPage]), "Page"),
            (Keys::Bound(&[Action::CopyFeedback]), "Feedback"),
        ],
    ),
    (
        "View",
        &[
            (
                Keys::Bound(&[Action::ZoomIn, Action::ZoomOut, Action::ZoomReset]),
                "Zoom in / out / reset",
            ),
            (Keys::Bound(&[Action::Responses]), "Other responses"),
            (Keys::Bound(&[Action::ToggleRail]), "Contents"),
            (Keys::Bound(&[Action::TogglePathBar]), "Path bar"),
            (Keys::Fixed("F11"), "Fullscreen"),
            (Keys::Bound(&[Action::Reload]), "Reload"),
            (Keys::Bound(&[Action::Clear]), "Clear selection"),
            (Keys::Bound(&[Action::Help]), "This list"),
            (Keys::Bound(&[Action::Quit]), "Quit"),
        ],
    ),
    (
        "Commands",
        &[
            (Keys::Bound(&[Action::CommandOpen]), "Command line"),
            (Keys::Bound(&[Action::ShellOpen]), "Shell command"),
            (Keys::Fixed(":w / :wq"), "Save / save and send"),
            (Keys::Fixed(":q!"), "Discard and quit"),
            (Keys::Fixed(":export"), "Export feedback"),
            (Keys::Fixed(":e PATH"), "Open page"),
            (
                Keys::Fixed(":ls / :b N / :bd"),
                "List / switch / close pages",
            ),
            (Keys::Fixed(":n / :N"), "Next / previous file"),
            (Keys::Fixed(":help"), "This list"),
        ],
    ),
];

/// The footer line, naming whatever keys currently toggle the reference.
pub fn hint(close: &[String]) -> String {
    if close.is_empty() {
        return "Esc to close".to_owned();
    }
    let keys: Vec<String> = close
        .iter()
        .map(|binding| pretty_binding(binding))
        .collect();
    format!("{} or Esc to close", keys.join(" or "))
}

/// A key as a person would say it: `Ctrl-d`, `G`, `PageDown`.
fn pretty_chord(chord: &Chord) -> String {
    let mut text = String::new();
    if chord.ctrl {
        text.push_str("Ctrl-");
    }
    if chord.alt {
        text.push_str("Alt-");
    }
    let mut chars = chord.key.chars();
    let single = match (chars.next(), chars.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    };
    match single {
        Some(only) if chord.shift && only.is_alphabetic() => text.extend(only.to_uppercase()),
        Some(only) => {
            if chord.shift {
                text.push_str("Shift-");
            }
            text.push(only);
        }
        None => {
            if chord.shift {
                text.push_str("Shift-");
            }
            text.push_str(&named(&chord.key));
        }
    }
    text
}

fn named(key: &str) -> String {
    match key {
        "pagedown" => "PageDown".into(),
        "pageup" => "PageUp".into(),
        "escape" => "Esc".into(),
        other => {
            let mut chars = other.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
    }
}

/// A binding as `bindings_of` prints it (`"g g"`, `"ctrl+d"`) in prose.
fn pretty_binding(binding: &str) -> String {
    let parts: Vec<String> = binding
        .split_whitespace()
        .map(|part| match Chord::parse(part) {
            Ok(chord) => pretty_chord(&chord),
            Err(_) => part.to_owned(),
        })
        .collect();
    // `g g` reads as `gg`; longer names keep their space.
    if parts.iter().all(|part| part.chars().count() == 1) {
        parts.concat()
    } else {
        parts.join(" ")
    }
}

/// Build the rows for `keymap`. Actions without a key are left out.
pub fn rows(keymap: &Keymap) -> Vec<Row> {
    let first_key = |action: &Action| {
        let bindings = keymap.bindings_of(*action);
        bindings.first().map(|binding| pretty_binding(binding))
    };
    let mut rows = Vec::new();
    for (group, items) in GROUPS {
        for (keys, what) in *items {
            let keys: Vec<String> = match keys {
                Keys::Bound(actions) => actions.iter().filter_map(first_key).collect(),
                Keys::Yank(targets) => first_key(&Action::Yank)
                    .map(|yank| targets.iter().map(|then| after(&yank, then)).collect())
                    .unwrap_or_default(),
                Keys::Fixed(keys) => vec![(*keys).to_owned()],
            };
            if !keys.is_empty() {
                rows.push(Row {
                    group,
                    keys: keys.join(SEPARATOR),
                    what,
                });
            }
        }
    }
    rows
}

/// Join the yank key and the key after it, as in `yy` or `Ctrl-k y`.
fn after(yank: &str, then: &str) -> String {
    if yank.chars().count() == 1 {
        return format!("{yank}{then}");
    }
    format!("{yank} {then}")
}

/// What a key did to the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpKey {
    Ignored,
    Moved,
    Zoom(ZoomStep),
    Close,
}

/// Handle a key while the list is open. Scrolling, zoom and close keys work as
/// they do on the page, and all other keys do nothing. `scroll` can go past the
/// end, and [`paint`] returns the corrected value.
pub fn handle(chord: &Chord, scroll: &mut usize, keymap: &mut Keymap, now_ms: u64) -> HelpKey {
    if chord.key == "escape" || (chord.key == "c" && chord.ctrl) {
        return HelpKey::Close;
    }
    let (down, up) = match keymap.feed(chord, now_ms, false) {
        Resolved::Action { action, .. } => match action {
            Action::Help => return HelpKey::Close,
            Action::ZoomIn => return HelpKey::Zoom(ZoomStep::In),
            Action::ZoomOut => return HelpKey::Zoom(ZoomStep::Out),
            Action::ZoomReset => return HelpKey::Zoom(ZoomStep::Reset),
            Action::NextBlock => (1, 0),
            Action::PrevBlock => (0, 1),
            Action::HalfPageDown => (PAGE_LINES, 0),
            Action::HalfPageUp => (0, PAGE_LINES),
            Action::Top => (0, usize::MAX),
            Action::Bottom => (usize::MAX, 0),
            _ => fixed_motion(chord),
        },
        Resolved::Pending => (0, 0),
        Resolved::Unbound => fixed_motion(chord),
    };
    let before = *scroll;
    *scroll = scroll.saturating_add(down).saturating_sub(up);
    if *scroll == before {
        HelpKey::Ignored
    } else {
        HelpKey::Moved
    }
}

/// Return how many lines down and how many lines up to scroll. These keys work
/// here whatever the keymap says.
fn fixed_motion(chord: &Chord) -> (usize, usize) {
    match (chord.key.as_str(), chord.ctrl) {
        ("j" | "down", false) => (1, 0),
        ("k" | "up", false) => (0, 1),
        ("d", true) => (PAGE_LINES, 0),
        ("u", true) => (0, PAGE_LINES),
        _ => (0, 0),
    }
}

fn shape(fonts: &mut Fonts, theme: &Theme, size: f32, text: &str, style: TextStyle) -> TextBlock {
    let mut block = TextBlock::new(fonts, size, size * 1.4);
    block.set_text(fonts, text, style, &theme.families);
    block.set_width(fonts, None);
    block
}

/// Lay out the keys of a row, with the separators in a quieter colour.
fn shape_keys(fonts: &mut Fonts, theme: &Theme, size: f32, keys: &str) -> TextBlock {
    let mut spans = Vec::new();
    for (at, key) in keys.split(SEPARATOR).enumerate() {
        if at > 0 {
            spans.push(Span {
                text: SEPARATOR,
                style: TextStyle::mono(theme.muted),
            });
        }
        spans.push(Span {
            text: key,
            style: TextStyle::mono(theme.teal),
        });
    }
    let mut block = TextBlock::new(fonts, size, size * 1.4);
    block.set_spans(fonts, &spans, TextStyle::mono(theme.teal), &theme.families);
    block.set_width(fonts, None);
    block
}

/// Return the width of the widest word in `text`. `block` holds the same text
/// without wrapping.
fn widest_word(block: &TextBlock, text: &str) -> f32 {
    let (mut widest, mut word) = (0.0f32, 0.0);
    for glyph in block.glyphs() {
        let space = text[glyph.start..glyph.end].trim().is_empty();
        word = if space { 0.0 } else { word + glyph.width };
        widest = widest.max(word);
    }
    widest
}

/// One line in the list, either a group name or a row. Its position ignores
/// scrolling.
struct Line {
    column: usize,
    y: f32,
    height: f32,
    /// The area that must be visible before we draw this line. For a group name,
    /// this includes the group's first row.
    needs: f32,
    /// Each piece of text, and its offset from the top left of the line.
    texts: Vec<(TextBlock, f32, f32)>,
}

/// The position of everything in the list, in device pixels.
struct Plan {
    size: f32,
    panel: Rect,
    /// The part of the panel that scrolls.
    area: Rect,
    column_width: f32,
    column_gap: f32,
    lines: Vec<Line>,
    /// The height of the tallest column.
    height: f32,
    /// The line at the top of the first column, and the furthest we can scroll.
    top: usize,
    last_top: usize,
    /// The footer, if there is room for it.
    hint: Option<TextBlock>,
}

impl Plan {
    /// How far the columns are scrolled. Lines in the first column come first in
    /// `lines`, so the same line stays at the top when the column count changes.
    fn offset(&self) -> f32 {
        self.lines[self.top].y
    }

    /// Return the visible lines and where to draw each one.
    fn shown(&self) -> impl Iterator<Item = (&Line, Rect)> {
        let offset = self.offset();
        self.lines
            .iter()
            .filter(move |line| in_view(line, offset, self.area.h))
            .map(move |line| {
                let x = self.area.x + line.column as f32 * (self.column_width + self.column_gap);
                let y = self.area.y + line.y - offset;
                (line, Rect::new(x, y, self.column_width, line.height))
            })
    }
}

fn in_view(line: &Line, offset: f32, room: f32) -> bool {
    line.y >= offset - 0.5 && line.y + line.needs <= offset + room + 0.5
}

/// Lay out the list for a window of this size. If a word or line does not fit,
/// try smaller text. Returns `None` if nothing fits.
fn plan(
    fonts: &mut Fonts,
    theme: &Theme,
    scale: f32,
    window: (f32, f32),
    view: &View,
) -> Option<Plan> {
    let mut size = theme.font_size * TEXT_SHARE * scale;
    while size >= SMALLEST_TEXT && !view.rows.is_empty() {
        let plan = plan_at(fonts, theme, scale, size, window, view);
        if plan.is_some() {
            return plan;
        }
        size *= 0.9;
    }
    None
}

fn plan_at(
    fonts: &mut Fonts,
    theme: &Theme,
    scale: f32,
    size: f32,
    window: (f32, f32),
    view: &View,
) -> Option<Plan> {
    let margin = (16.0 * scale).min(window.0.min(window.1) * 0.03);
    let pad = (size * 1.6).min(window.0.min(window.1) * 0.06);
    let (gap, column_gap) = (size * 1.2, size * 3.0);
    let widest = window.0 - 2.0 * (margin + pad);
    let inside = window.1 - 2.0 * (margin + pad);
    // Drop the footer if it would leave room for only a few lines.
    let footer = size * 2.2;
    let footer = if inside - footer < size * 8.0 {
        0.0
    } else {
        footer
    };
    let room = inside - footer;
    if widest <= 0.0 || room <= 0.0 {
        return None;
    }
    let hint = shape(
        fonts,
        theme,
        size * 0.9,
        view.hint,
        TextStyle::sans(theme.muted),
    );
    let hint = (footer > 0.0).then_some(hint);
    if hint.as_ref().is_some_and(|hint| extent(hint) > widest) {
        return None;
    }

    let mut texts: Vec<(TextBlock, TextBlock)> = view
        .rows
        .iter()
        .map(|row| {
            let keys = shape_keys(fonts, theme, size, &row.keys);
            let what = shape(fonts, theme, size, row.what, TextStyle::sans(theme.ink));
            (keys, what)
        })
        .collect();
    let most = |widths: &mut dyn Iterator<Item = f32>| widths.fold(0.0, f32::max).ceil();
    let keys_width = most(&mut texts.iter().map(|(keys, _)| extent(keys)));
    let what_width = most(&mut texts.iter().map(|(_, what)| extent(what)));
    let key_word = most(
        &mut texts
            .iter()
            .zip(view.rows)
            .map(|((keys, _), row)| widest_word(keys, &row.keys)),
    );
    let what_word = most(
        &mut texts
            .iter()
            .zip(view.rows)
            .map(|((_, what), row)| widest_word(what, row.what)),
    );

    // Put labels beside the keys, and wrap them if needed. If that does not fit,
    // put them under the keys.
    let what_x = keys_width + gap;
    let natural = what_x + what_width;
    let stacked = natural > widest && widest - what_x < what_word.max(size * 7.0);
    if stacked && key_word.max(what_word) > widest {
        return None;
    }
    let column_width = natural.min(widest);
    if natural > widest {
        let (keys_room, what_room) = if stacked {
            (widest, widest)
        } else {
            (keys_width, widest - what_x)
        };
        for (keys, what) in &mut texts {
            keys.set_width(fonts, Some(keys_room + 1.0));
            what.set_width(fonts, Some(what_room + 1.0));
        }
    }

    // Build the lines of each group, starting with its name. Each group starts at
    // y = 0.
    let spacing = size * 0.25;
    let mut groups: Vec<(f32, Vec<Line>)> = Vec::new();
    let mut before = None;
    for (row, (keys, what)) in view.rows.iter().zip(texts) {
        if before != Some(row.group) {
            before = Some(row.group);
            let style = TextStyle::sans(theme.muted).bold();
            let name = shape(fonts, theme, size, row.group, style);
            let height = name.height() + spacing;
            let line = Line {
                column: 0,
                y: 0.0,
                height,
                needs: height,
                texts: vec![(name, 0.0, 0.0)],
            };
            groups.push((height, vec![line]));
        }
        let (keys_height, what_height) = (keys.height(), what.height());
        let (x, y, height) = if stacked {
            (0.0, keys_height, keys_height + what_height + spacing)
        } else {
            (what_x, 0.0, keys_height.max(what_height) + spacing)
        };
        if let Some((total, lines)) = groups.last_mut() {
            if let [name] = lines.as_mut_slice() {
                name.needs += height;
            }
            lines.push(Line {
                column: 0,
                y: *total,
                height,
                needs: height,
                texts: vec![(keys, 0.0, 0.0), (what, x, y)],
            });
            *total += height;
        }
    }

    // Use the fewest columns that show everything. If nothing does, use as many
    // columns as fit.
    let heights: Vec<f32> = groups.iter().map(|(height, _)| *height).collect();
    let most_columns = ((widest + column_gap) / (column_width + column_gap)) as usize;
    let most_columns = most_columns.clamp(1, heights.len());
    let group_gap = size * 0.9;
    let fitting = (1..=most_columns)
        .map(|count| split(&heights, group_gap, count))
        .find(|(_, height)| *height <= room);
    let choices: Vec<(Vec<Range<usize>>, f32)> = match fitting {
        Some(columns) => vec![columns],
        None => (1..=most_columns)
            .rev()
            .map(|count| split(&heights, group_gap, count))
            .collect(),
    };
    let mut lines: Vec<Line> = Vec::new();
    let mut starts = Vec::new();
    for (_, group) in groups {
        starts.push(lines.len()..lines.len() + group.len());
        lines.extend(group);
    }
    let in_group: Vec<f32> = lines.iter().map(|line| line.y).collect();
    for (columns, height) in choices {
        for (column, members) in columns.iter().enumerate() {
            let mut y = 0.0;
            for group in members.clone() {
                for at in starts[group].clone() {
                    lines[at].column = column;
                    lines[at].y = y + in_group[at];
                }
                y += heights[group] + group_gap;
            }
        }
        let Some(last_top) = last_top(&lines, height, room) else {
            continue;
        };
        let count = columns.len() as f32;
        let content = count * column_width + (count - 1.0) * column_gap;
        let panel_width = content + 2.0 * pad;
        let panel_height = height.min(room) + footer + 2.0 * pad;
        let panel = Rect::new(
            (window.0 - panel_width) / 2.0,
            (window.1 - panel_height) / 2.0,
            panel_width,
            panel_height,
        );
        return Some(Plan {
            size,
            panel,
            area: Rect::new(panel.x + pad, panel.y + pad, content, height.min(room)),
            column_width,
            column_gap,
            lines,
            height,
            top: view.scroll.min(last_top),
            last_top,
            hint,
        });
    }
    None
}

/// Split groups with these heights into at most `count` columns, in order, and
/// keep the tallest column as short as possible. Returns the groups in each
/// column and the height of the tallest.
fn split(heights: &[f32], gap: f32, count: usize) -> (Vec<Range<usize>>, f32) {
    let tall = |groups: Range<usize>| {
        let gaps = groups.len().saturating_sub(1) as f32 * gap;
        heights[groups].iter().sum::<f32>() + gaps
    };
    let groups = heights.len();
    let mut limits: Vec<f32> = (0..groups)
        .flat_map(|from| (from + 1..=groups).map(move |to| from..to))
        .map(tall)
        .collect();
    limits.sort_by(f32::total_cmp);
    for limit in limits {
        let mut columns: Vec<Range<usize>> = Vec::new();
        for at in 0..groups {
            match columns.last_mut() {
                Some(column) if tall(column.start..at + 1) <= limit => column.end = at + 1,
                _ => columns.push(at..at + 1),
            }
        }
        let height = columns.iter().cloned().map(tall).fold(0.0, f32::max);
        if columns.len() <= count && height <= limit {
            return (columns, height);
        }
    }
    (std::iter::once(0..groups).collect(), tall(0..groups))
}

/// Find the first line that, when scrolled to the top, makes the end of every
/// column visible. Returns `None` if there is no such line, or if some line would
/// never be fully visible while scrolling there.
fn last_top(lines: &[Line], height: f32, room: f32) -> Option<usize> {
    let tops = || lines.iter().take_while(|line| line.column == 0);
    let last = tops().position(|line| line.y + room >= height - 0.5)?;
    lines
        .iter()
        .all(|line| tops().take(last + 1).any(|top| in_view(line, top.y, room)))
        .then_some(last)
}

/// Draw the list in the middle of `canvas` and dim the page behind it. The
/// bottom `reserved` pixels belong to the status bar. Returns the scroll
/// position it used, which is never past the end.
pub fn paint(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    theme: &Theme,
    scale: f32,
    reserved: f32,
    view: &View,
) -> usize {
    let window = (canvas.width() as f32, canvas.height() as f32 - reserved);
    let Some(plan) = plan(fonts, theme, scale, window, view) else {
        return view.scroll;
    };
    canvas.fill_rect(
        Rect::new(0.0, 0.0, window.0, window.1),
        Color::rgba(0, 0, 0, 0x99),
    );
    let Plan { panel, area, .. } = plan;
    let radius = 8.0 * scale;
    let hairline = scale.round().max(1.0);
    canvas.fill_rounded_rect(panel, radius, theme.raised);
    canvas.stroke_rounded_rect(panel, radius, hairline, theme.rule);

    for (line, rect) in plan.shown() {
        for (text, x, y) in &line.texts {
            canvas.draw_text(fonts, text, rect.x + x, rect.y + y, theme.ink);
        }
    }

    if plan.last_top > 0 {
        let width = (3.0 * scale).max(2.0);
        let x = (area.right() + panel.right() - width) / 2.0;
        let share = plan.top as f32 / plan.last_top as f32;
        let thumb = (area.h * area.h / plan.height).max(plan.size).min(area.h);
        let y = area.y + share * (area.h - thumb);
        let track = Rect::new(x, area.y, width, area.h);
        canvas.fill_rounded_rect(track, width / 2.0, theme.rule);
        let thumb = Rect::new(x, y, width, thumb);
        canvas.fill_rounded_rect(thumb, width / 2.0, theme.muted);
    }

    if let Some(hint) = &plan.hint {
        let y = area.bottom() + plan.size * 0.9;
        canvas.draw_text(fonts, hint, area.x, y, theme.muted);
    }
    plan.top
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        nav::{keymap::KeyInput, status::StateName},
        page::DocPage,
        snapshot::{render, write_png},
    };
    use limpid_core::{settings::Settings, transport::Scheme};
    use std::{cell::RefCell, collections::BTreeMap, path::Path, rc::Rc};

    /// Actions that the list leaves out on purpose. If you add one here, document
    /// its key in the README.
    const LEFT_OUT: &[Action] = &[];

    const HINT: &str = "Esc to close";

    fn keys_of(rows: &[Row], what: &str) -> String {
        rows.iter()
            .find(|row| row.what == what)
            .map(|row| row.keys.clone())
            .unwrap_or_default()
    }

    fn remapped(keys: &[(&str, &str)]) -> Keymap {
        let keys: BTreeMap<String, String> = keys
            .iter()
            .map(|(action, key)| ((*action).to_owned(), (*key).to_owned()))
            .collect();
        Keymap::new(&keys).unwrap()
    }

    fn press(keymap: &mut Keymap, scroll: &mut usize, key: &str) -> HelpKey {
        handle(&Chord::parse(key).unwrap(), scroll, keymap, 0)
    }

    fn zoomed(zoom: f32) -> Theme {
        let mut theme = Theme::from_settings(&Settings::default(), Scheme::Dark);
        theme.font_size *= zoom;
        theme
    }

    fn lay_out(
        fonts: &mut Fonts,
        rows: &[Row],
        window: (f32, f32),
        zoom: f32,
        scroll: usize,
    ) -> Plan {
        let view = View {
            rows,
            scroll,
            hint: HINT,
        };
        plan(fonts, &zoomed(zoom), 1.0, window, &view).unwrap()
    }

    /// Return where each visible piece of text was drawn.
    fn text_rects(plan: &Plan) -> Vec<Rect> {
        plan.shown()
            .flat_map(|(line, rect)| {
                line.texts.iter().map(move |(text, x, y)| {
                    Rect::new(rect.x + x, rect.y + y, extent(text), text.height())
                })
            })
            .collect()
    }

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x + 0.5 < b.right()
            && b.x + 0.5 < a.right()
            && a.y + 0.5 < b.bottom()
            && b.y + 0.5 < a.bottom()
    }

    #[test]
    fn should_name_the_remapped_key_when_building_the_hint() {
        assert_eq!(hint(&["?".to_owned()]), "? or Esc to close");
        assert_eq!(hint(&["F2".to_owned()]), "F2 or Esc to close");
        assert_eq!(hint(&[]), "Esc to close");
    }

    #[test]
    fn should_show_or_leave_out_on_purpose_every_action_when_listing_groups() {
        let mut listed: Vec<Action> = LEFT_OUT.to_vec();
        for (keys, _) in GROUPS.iter().flat_map(|(_, items)| *items) {
            match keys {
                Keys::Bound(actions) => listed.extend(*actions),
                Keys::Yank(_) => listed.push(Action::Yank),
                Keys::Fixed(_) => {}
            }
        }
        for (action, name, _) in Action::all() {
            let times = listed.iter().filter(|other| **other == action).count();
            assert_eq!(times, 1, "{name} must be in GROUPS or in LEFT_OUT, once");
        }
    }

    #[test]
    fn should_keep_labels_short_when_listing_groups() {
        for row in rows(&Keymap::defaults()) {
            let words = row.what.split_whitespace().filter(|word| *word != "/");
            assert!(words.count() <= 5, "{}", row.what);
        }
    }

    #[test]
    fn should_merge_related_keys_on_one_row_when_building_rows() {
        let rows = rows(&Keymap::defaults());
        assert_eq!(keys_of(&rows, "Next / previous block"), "j / k");
        assert_eq!(keys_of(&rows, "First / last block"), "gg / G");
        assert_eq!(keys_of(&rows, "Half page down / up"), "Ctrl-d / Ctrl-u");
        assert_eq!(keys_of(&rows, "Zoom in / out / reset"), "+ / - / 0");
        assert_eq!(keys_of(&rows, "Block / section"), "yy / yis");
        assert_eq!(keys_of(&rows, "Quit"), "q");
        assert_eq!(keys_of(&rows, "Other responses"), "?");
        assert_eq!(keys_of(&rows, "This list"), ":help");
    }

    #[test]
    fn should_show_the_remapped_keys_when_the_keymap_has_overrides() {
        let rows = rows(&remapped(&[
            ("next_block", "ctrl+n"),
            ("top", "home"),
            ("zoom_in", "f7, +"),
            ("yank", "ctrl+x"),
        ]));
        assert_eq!(keys_of(&rows, "Next / previous block"), "Ctrl-n / k");
        assert_eq!(keys_of(&rows, "First / last block"), "Home / G");
        assert_eq!(keys_of(&rows, "Zoom in / out / reset"), "F7 / - / 0");
        assert_eq!(keys_of(&rows, "Block / section"), "Ctrl-x y / Ctrl-x is");
    }

    #[test]
    fn should_close_on_escape_and_the_remapped_help_key_when_open() {
        let mut keymap = remapped(&[("help", "f3")]);
        for key in ["escape", "ctrl+c", "f3"] {
            assert_eq!(press(&mut keymap, &mut 0, key), HelpKey::Close, "{key}");
        }
        let mut keymap = remapped(&[("help", "g h")]);
        assert_eq!(press(&mut keymap, &mut 0, "g"), HelpKey::Ignored);
        assert_eq!(press(&mut keymap, &mut 0, "h"), HelpKey::Close);
    }

    #[test]
    fn should_ask_for_a_zoom_when_pressing_the_zoom_keys() {
        let mut keymap = Keymap::defaults();
        for (key, step) in [
            ("+", ZoomStep::In),
            ("=", ZoomStep::In),
            ("-", ZoomStep::Out),
            ("0", ZoomStep::Reset),
        ] {
            assert_eq!(
                press(&mut keymap, &mut 0, key),
                HelpKey::Zoom(step),
                "{key}"
            );
        }
        let mut keymap = remapped(&[("zoom_in", "f7")]);
        let zoom_in = HelpKey::Zoom(ZoomStep::In);
        assert_eq!(press(&mut keymap, &mut 0, "f7"), zoom_in);
        assert_eq!(press(&mut keymap, &mut 0, "+"), HelpKey::Ignored);
    }

    #[test]
    fn should_scroll_with_the_motion_keys_and_swallow_others_when_open() {
        let mut keymap = remapped(&[("next_block", "n"), ("search_next", "f9")]);
        let mut scroll = 0;
        for key in ["x", "q", "k", "3", "enter", ":"] {
            let pressed = press(&mut keymap, &mut scroll, key);
            assert_eq!(pressed, HelpKey::Ignored, "{key}");
        }
        for key in ["n", "j", "down"] {
            let pressed = press(&mut keymap, &mut scroll, key);
            assert_eq!(pressed, HelpKey::Moved, "{key}");
        }
        assert_eq!(scroll, 3);
        press(&mut keymap, &mut scroll, "ctrl+d");
        assert_eq!(scroll, 3 + PAGE_LINES);
        press(&mut keymap, &mut scroll, "shift+g");
        assert_eq!(press(&mut keymap, &mut scroll, "j"), HelpKey::Ignored);
        press(&mut keymap, &mut scroll, "g");
        press(&mut keymap, &mut scroll, "g");
        assert_eq!(scroll, 0);
    }

    #[test]
    fn should_neither_clip_nor_overlap_and_reach_every_row_when_sized_and_zoomed() {
        let mut fonts = Fonts::new();
        let long = remapped(&[
            ("next_block", "ctrl+alt+shift+pagedown"),
            ("prev_block", "ctrl+alt+shift+pageup"),
        ]);
        for keymap in [Keymap::defaults(), long] {
            let rows = rows(&keymap);
            for window in [
                (500.0, 370.0),
                (320.0, 240.0),
                (700.0, 560.0),
                (1000.0, 770.0),
                (1900.0, 300.0),
                (1900.0, 970.0),
            ] {
                for zoom in [0.5, 1.0, 1.5, 3.0] {
                    let case = format!("{window:?} at {zoom}");
                    let mut plan = lay_out(&mut fonts, &rows, window, zoom, usize::MAX);
                    let last = plan.top;
                    assert_eq!(last, plan.last_top, "{case}");
                    let mut seen = vec![false; rows.len() + GROUPS.len()];
                    for scroll in 0..=last {
                        plan.top = scroll;
                        let panel = plan.panel;
                        assert!(panel.x >= 0.0 && panel.right() <= window.0, "{case}");
                        assert!(panel.y >= 0.0 && panel.bottom() <= window.1, "{case}");
                        for (at, line) in plan.lines.iter().enumerate() {
                            seen[at] |= in_view(line, plan.offset(), plan.area.h);
                        }
                        let texts = text_rects(&plan);
                        for (at, text) in texts.iter().enumerate() {
                            assert!(text.x >= panel.x && text.right() <= panel.right(), "{case}");
                            assert!(
                                text.y >= panel.y && text.bottom() <= panel.bottom(),
                                "{case}"
                            );
                            for other in &texts[at + 1..] {
                                assert!(!overlap(text, other), "{case}: {text:?} {other:?}");
                            }
                        }
                    }
                    assert!(seen.iter().all(|seen| *seen), "{case}: a row never shows");
                }
            }
        }
    }

    #[test]
    fn should_use_more_columns_when_the_window_is_wide_enough_to_skip_scrolling() {
        let mut fonts = Fonts::new();
        let rows = rows(&Keymap::defaults());
        let columns = |plan: &Plan| plan.lines.last().unwrap().column + 1;
        let wide = lay_out(&mut fonts, &rows, (1900.0, 970.0), 1.0, 0);
        assert!(columns(&wide) >= 2);
        assert_eq!(wide.last_top, 0, "all of it shows at once");
        let usual = lay_out(&mut fonts, &rows, (1000.0, 766.0), 1.0, 0);
        assert!(columns(&usual) >= 2);
        assert_eq!(usual.last_top, 0, "all of it shows at once");
        let narrow = lay_out(&mut fonts, &rows, (500.0, 370.0), 1.0, 0);
        assert_eq!(columns(&narrow), 1);
        assert!(narrow.last_top > 0);
    }

    #[test]
    fn should_keep_the_same_row_on_top_when_zooming_while_scrolled() {
        let mut fonts = Fonts::new();
        let rows = rows(&Keymap::defaults());
        let window = (1000.0, 400.0);
        let before = lay_out(&mut fonts, &rows, window, 1.0, 4);
        let after = lay_out(&mut fonts, &rows, window, 2.0, before.top);
        assert_eq!((before.top, after.top), (4, 4));
        assert!(after.size > before.size * 1.9);
        let last = lay_out(&mut fonts, &rows, window, 2.0, usize::MAX);
        let back = lay_out(&mut fonts, &rows, window, 1.0, last.top);
        assert!(back.top <= back.last_top, "never past the end");
    }

    #[test]
    fn should_not_panic_when_the_window_has_no_room() {
        let theme = zoomed(3.0);
        let mut fonts = Fonts::new();
        let rows = rows(&Keymap::defaults());
        for (width, height) in [(1u32, 1u32), (50, 50), (300, 60), (60, 300)] {
            let mut pixels = vec![0u32; (width * height) as usize];
            let mut canvas = Canvas::new(&mut pixels, width, height);
            let view = View {
                rows: &rows,
                scroll: 2,
                hint: HINT,
            };
            paint(&mut canvas, &mut fonts, &theme, 1.0, 20.0, &view);
        }
    }

    #[test]
    fn should_repaint_larger_at_once_when_pressing_plus_while_open() {
        let mut page = help_page(Scheme::Dark, 1.0);
        let picture = |page: &mut DocPage| render(page, 1000, 800, 1.0).unwrap().pixels;
        let text_size = page.font_size();
        let before = picture(&mut page);
        assert!(page.handle_input(&KeyInput::named("+")), "asks to repaint");
        assert!(page.font_size() > text_size);
        assert_eq!(page.nav().state(), StateName::Help);
        // The middle of the window is on the list, not the page.
        let middle = 1000 * 300..1000 * 400;
        let after = picture(&mut page);
        assert_ne!(before[middle.clone()], after[middle.clone()]);
        page.handle_input(&KeyInput::named("0"));
        assert_eq!(before[middle.clone()], picture(&mut page)[middle]);
    }

    #[test]
    fn should_move_back_at_once_when_scrolled_far_past_the_end() {
        let mut page = help_page(Scheme::Dark, 1.0);
        for _ in 0..200 {
            page.handle_input(&KeyInput::named("j"));
        }
        let end = render(&mut page, 500, 400, 1.0).unwrap().pixels;
        page.handle_input(&KeyInput::named("k"));
        assert_ne!(end, render(&mut page, 500, 400, 1.0).unwrap().pixels);
    }

    /// Open the list with its key, or with `:help` if it has no key.
    fn open_help(page: &mut DocPage) {
        let bound = page.nav().keymap().bindings_of(Action::Help);
        let keys = match bound.first() {
            Some(keys) => keys.clone(),
            None => ": h e l p enter".to_owned(),
        };
        for key in keys.split_whitespace() {
            page.handle_input(&KeyInput::named(key));
        }
        assert_eq!(page.nav().state(), StateName::Help);
    }

    fn help_page(scheme: Scheme, zoom: f32) -> DocPage {
        let source = "# Title\n\nSome words on the page.\n\n".repeat(20);
        let fonts = Rc::new(RefCell::new(Fonts::new()));
        let mut page =
            DocPage::from_source(&source, "help".into(), &Settings::default(), scheme, fonts)
                .with_chrome(true)
                .with_zoom(zoom);
        render(&mut page, 800, 600, 1.0).unwrap();
        open_help(&mut page);
        page
    }

    /// If `LIMPID_HELP_PNG_DIR` is set, save pictures of the list there.
    #[test]
    fn should_render_at_every_size_when_asked_for_pictures() {
        let Some(dir) = std::env::var_os("LIMPID_HELP_PNG_DIR") else {
            return;
        };
        std::fs::create_dir_all(&dir).unwrap();
        for (width, height, zoom, scheme) in [
            (1000, 800, 1.0, Scheme::Dark),
            (1000, 800, 1.0, Scheme::Light),
            (1900, 1000, 1.0, Scheme::Dark),
            (700, 600, 1.5, Scheme::Dark),
            (500, 400, 1.0, Scheme::Dark),
            (500, 400, 3.0, Scheme::Dark),
            (1900, 1000, 3.0, Scheme::Dark),
            (1000, 800, 0.5, Scheme::Dark),
        ] {
            let mut page = help_page(scheme, zoom);
            let picture = render(&mut page, width, height, 1.0).unwrap();
            let name = format!("{width}x{height}-{zoom}-{scheme:?}.png").to_lowercase();
            write_png(&Path::new(&dir).join(name), &picture).unwrap();
        }
    }
}
