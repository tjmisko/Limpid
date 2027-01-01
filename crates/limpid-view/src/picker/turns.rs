//! The turn picker `/read ?` opens (`limpid --turns INDEX`): every response of
//! a session, newest first, with a plain-text preview of the selected one.
//! `enter` writes the chosen turn's page from the index snapshot and opens it
//! in this window; `ctrl+enter` opens it in a window of its own and keeps the
//! picker.

use super::{FixedList, ListPreview, ListRow, Picked, PickerPage, fuzzy_score, runs, whole_match};
use crate::{
    nav::keymap::KeyInput,
    paint::{Canvas, Rect},
    text::{Fonts, Span, TextBlock, TextStyle},
    theme::{Color, Theme},
    window::{Page, PointerEvent, WindowRequest},
};
use limpid_core::{
    agent_page, page_meta,
    paths::Paths,
    recent,
    transport::Handoff,
    turn_index::{IndexedTurn, TurnIndex},
};
use std::{
    cell::RefCell,
    collections::{BTreeSet, VecDeque},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use winit::{
    event::{ElementState, KeyEvent},
    keyboard::ModifiersState,
};

/// How many laid-out previews are kept.
const PREVIEW_CACHE: usize = 8;
/// How many lines of the prompt the preview shows.
const PROMPT_LINES: usize = 3;

/// Opens a written page in a window of its own (`ctrl+enter`).
pub type OpenAside = Box<dyn FnMut(Handoff) -> Result<(), String>>;

/// What the turn picker needs besides the index.
pub struct TurnPickerSetup {
    pub theme: Theme,
    pub fonts: Rc<RefCell<Fonts>>,
    pub paths: Paths,
    /// Unix seconds that relative times count back from.
    pub now: i64,
}

/// Unix seconds now.
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

pub struct TurnPickerPage {
    picker: PickerPage,
    outcome: Rc<RefCell<Option<Picked>>>,
    index: Rc<TurnIndex>,
    paths: Paths,
    theme: Theme,
    title: String,
    /// The working directory the opened pages carry.
    dir: PathBuf,
    open_aside: OpenAside,
    /// The row of the response already open under the picker. `None` if the page
    /// shows anything else as well.
    open_row: Option<usize>,
    outbox: Vec<WindowRequest>,
    closing: bool,
}

impl TurnPickerPage {
    pub fn new(
        index: TurnIndex,
        dir: &Path,
        setup: TurnPickerSetup,
        open_aside: OpenAside,
    ) -> Self {
        let index = Rc::new(index);
        let rows = index
            .turns
            .iter()
            .map(|turn| ListRow {
                label: turn.title.clone(),
                detail: Some(first_prompt_line(&turn.prompt)),
            })
            .collect();
        let list = FixedList {
            heading: "Responses".into(),
            rows,
            selected: 0,
            noun: if index.turns.len() == 1 {
                "response".into()
            } else {
                "responses".into()
            },
        };
        let outcome = Rc::new(RefCell::new(None));
        let sink = outcome.clone();
        let preview = TurnPreview::new(
            index.clone(),
            setup.theme.clone(),
            setup.fonts.clone(),
            setup.now,
        );
        let picker = PickerPage::list(
            list,
            dir.to_path_buf(),
            setup.theme.clone(),
            setup.fonts,
            Box::new(move |picked| *sink.borrow_mut() = Some(picked)),
        )
        .with_preview(Box::new(preview));
        let place = index
            .cwd
            .as_deref()
            .map(Path::new)
            .unwrap_or(dir)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string());
        let dir = index
            .cwd
            .as_deref()
            .map_or_else(|| dir.to_path_buf(), PathBuf::from);
        Self {
            picker,
            outcome,
            index,
            paths: setup.paths,
            theme: setup.theme,
            title: format!("Responses — {place}"),
            dir,
            open_aside,
            open_row: None,
            outbox: Vec::new(),
            closing: false,
        }
    }

    /// Start with `row` selected. Set `open` if the page under the picker shows only
    /// that response. Picking it then just closes the picker, because opening it
    /// again could create a second page without the user's comments.
    pub fn at(mut self, row: usize, open: bool) -> Self {
        self.picker.jump_to(row);
        self.open_row = open.then_some(row);
        self
    }

    #[cfg(test)]
    pub fn selected(&self) -> Option<usize> {
        self.picker.entries.get(self.picker.selected)?.row
    }

    #[cfg(test)]
    pub fn row_count(&self) -> usize {
        self.index.turns.len()
    }

    /// A key press, already read from winit.
    pub fn key_input(&mut self, input: &KeyInput) -> bool {
        let changed = self.picker.key_input(input);
        self.settle() || changed
    }

    /// Carry out what the picker chose: write the page and open it here or
    /// aside, or close.
    fn settle(&mut self) -> bool {
        let mut changed = false;
        if let Some(row) = self.picker.take_aside() {
            changed = true;
            let opened = if self.open_row == Some(row) {
                Err("This response is already open here".to_owned())
            } else {
                self.write_page(row)
                    .and_then(|handoff| (self.open_aside)(handoff))
            };
            if let Err(error) = opened {
                self.picker.set_notice(error);
            }
        }
        let Some(picked) = self.outcome.borrow_mut().take() else {
            return changed;
        };
        match picked {
            Picked::Dismissed => self.closing = true,
            Picked::Row(row) if self.open_row == Some(row) => self.closing = true,
            Picked::Row(row) => {
                match self.write_page(row) {
                    Ok(handoff) => self.outbox.push(WindowRequest::Open(handoff)),
                    Err(error) => self.picker.set_notice(error),
                }
                // The page replaces the picker; if it cannot open, the window
                // says so here and the picker carries on.
                self.picker.resume();
            }
            Picked::Command(_) | Picked::Path(_) => {
                self.picker
                    .set_notice("Not available in the response picker");
                self.picker.resume();
            }
        }
        true
    }

    /// Write the page of the turn at `rel` from the index snapshot, record it
    /// in recents, and say how to open it.
    fn write_page(&self, rel: usize) -> Result<Handoff, String> {
        let page = self
            .index
            .write_turn_page(rel, &self.paths)
            .map_err(|error| format!("Could not write the page: {error}"))?;
        if let Some(cache) = self.paths.cache_dir()
            && let Err(error) = agent_page::prune_pages(&cache, &page)
        {
            eprintln!("limpid-view: could not prune agent pages: {error}");
        }
        if let Err(error) = recent::record(&self.paths, &page) {
            eprintln!("limpid-view: could not record recent file: {error}");
        }
        match super::handoff_for(&page, self.theme.scheme) {
            Ok(handoff) => Ok(Handoff {
                cwd: Some(self.dir.clone()),
                ..handoff
            }),
            Err(error) => Err(format!("Could not open the page: {error}")),
        }
    }
}

impl Page for TurnPickerPage {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn paint(&mut self, canvas: &mut Canvas, scale: f32) {
        canvas.clear(self.theme.bg);
        self.picker.paint(canvas, scale);
    }

    fn key(&mut self, event: &KeyEvent) -> bool {
        if event.state != ElementState::Pressed {
            return false;
        }
        let changed = self.picker.key(event);
        self.settle() || changed
    }

    fn modifiers_changed(&mut self, modifiers: ModifiersState) {
        self.picker.modifiers_changed(modifiers);
    }

    fn pointer(&mut self, event: PointerEvent) -> bool {
        let changed = self.picker.pointer(event);
        self.settle() || changed
    }

    fn wants_ticks(&self) -> bool {
        self.picker.wants_ticks()
    }

    fn tick(&mut self) -> bool {
        self.picker.tick()
    }

    fn tick_period(&self) -> Duration {
        self.picker.tick_period()
    }

    fn close_requested(&mut self) {
        self.closing = true;
    }

    fn closing(&self) -> bool {
        self.closing
    }

    fn take_requests(&mut self) -> Vec<WindowRequest> {
        std::mem::take(&mut self.outbox)
    }

    fn show_message(&mut self, message: String) {
        self.picker.set_notice(message);
    }

    /// Like the empty page, the picker counts as no buffer and gives way to
    /// the page chosen with `enter`.
    fn is_placeholder(&self) -> bool {
        true
    }
}

/// The first non-empty line of a prompt, trimmed.
fn first_prompt_line(prompt: &str) -> String {
    prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// What a row shows beside its title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowDetail {
    /// `4m ago`, `yesterday`; `None` for a turn without a time.
    pub time: Option<String>,
    pub prompt: String,
    /// `840`, `4.2k`.
    pub length: String,
}

pub fn row_detail(turn: &IndexedTurn, now: i64) -> RowDetail {
    RowDetail {
        time: turn
            .at
            .as_deref()
            .and_then(parse_rfc3339)
            .map(|at| relative_time(at, now)),
        prompt: first_prompt_line(&turn.prompt),
        length: short_length(turn.chars),
    }
}

/// A character count as `840`, `4.2k` or `120k`.
pub fn short_length(chars: usize) -> String {
    if chars < 1000 {
        return chars.to_string();
    }
    if chars < 100_000 {
        return format!("{:.1}k", chars as f64 / 1000.0);
    }
    format!("{}k", chars / 1000)
}

/// How long before `now` the time `at` was (both Unix seconds): `just now`,
/// `4m ago`, `3h ago`, `yesterday`, else the date (`Nov 26`, or
/// `2025-11-26` in another year). A time in the future is `just now`.
pub fn relative_time(at: i64, now: i64) -> String {
    let elapsed = now - at;
    if elapsed < 60 {
        return "just now".into();
    }
    if elapsed < 3600 {
        return format!("{}m ago", elapsed / 60);
    }
    if elapsed < 86_400 {
        return format!("{}h ago", elapsed / 3600);
    }
    if elapsed < 2 * 86_400 {
        return "yesterday".into();
    }
    let (year, month, day) = civil_from_days(at.div_euclid(86_400));
    let (this_year, _, _) = civil_from_days(now.div_euclid(86_400));
    if year == this_year {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        return format!("{} {day}", MONTHS[(month - 1) as usize]);
    }
    format!("{year:04}-{month:02}-{day:02}")
}

/// An RFC 3339 time (`2026-11-28T21:04:11.123Z`, `…+01:00`) as Unix seconds.
pub fn parse_rfc3339(text: &str) -> Option<i64> {
    let text = text.trim();
    let number = |range: Range<usize>| -> Option<i64> {
        let digits = text.get(range)?;
        if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()
    };
    let bytes = text.as_bytes();
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        rest = &fraction[digits..];
    }
    let offset = match rest {
        "Z" | "z" | "" => 0,
        _ => {
            let sign = match rest.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let zone = &rest[1..];
            if zone.len() != 5 || zone.as_bytes()[2] != b':' {
                return None;
            }
            let hours: i64 = zone[..2].parse().ok()?;
            let minutes: i64 = zone[3..].parse().ok()?;
            sign * (hours * 3600 + minutes * 60)
        }
    };
    let days = days_from_civil(year, month as u32, day as u32);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The inverse of [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// The byte ranges of `text` where `query` appears, ignoring case.
pub fn find_matches(text: &str, query: &str) -> Vec<Range<usize>> {
    let wanted: Vec<char> = query.chars().map(super::fold).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text
        .char_indices()
        .map(|(at, character)| (at, super::fold(character)))
        .collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at + wanted.len() <= chars.len() {
        let hit = chars[at..at + wanted.len()]
            .iter()
            .zip(&wanted)
            .all(|((_, have), want)| have == want);
        if !hit {
            at += 1;
            continue;
        }
        let start = chars[at].0;
        let end = chars
            .get(at + wanted.len())
            .map_or(text.len(), |(next, _)| *next);
        found.push(start..end);
        at += wanted.len();
    }
    found
}

/// How a preview line is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Prompt,
    Rule,
    Heading,
    Text,
    Code,
    Blank,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewLine {
    pub kind: LineKind,
    pub text: String,
}

impl PreviewLine {
    fn new(kind: LineKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
        }
    }
}

/// A turn as plain text in reading order: up to three lines of the prompt, a
/// rule, then the response. Headings lose their `#`s, fenced code keeps its
/// lines, list items keep their markers, and the lines of a paragraph join.
pub fn preview_lines(turn: &IndexedTurn) -> Vec<PreviewLine> {
    let mut lines = Vec::new();
    let prompt: Vec<&str> = turn
        .prompt
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    for (at, line) in prompt.iter().take(PROMPT_LINES).enumerate() {
        let more = at + 1 == PROMPT_LINES && prompt.len() > PROMPT_LINES;
        let text = if more {
            format!("{line} …")
        } else {
            (*line).to_owned()
        };
        lines.push(PreviewLine::new(LineKind::Prompt, text));
    }
    lines.push(PreviewLine::new(LineKind::Rule, ""));
    let mut fence: Option<String> = None;
    let mut paragraph: Option<String> = None;
    let flush = |paragraph: &mut Option<String>, lines: &mut Vec<PreviewLine>| {
        if let Some(text) = paragraph.take() {
            lines.push(PreviewLine::new(LineKind::Text, text));
        }
    };
    for raw in turn.response.lines() {
        let trimmed = raw.trim_start();
        if let Some(marker) = &fence {
            if trimmed.starts_with(marker.as_str()) {
                fence = None;
                continue;
            }
            lines.push(PreviewLine::new(LineKind::Code, raw));
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            flush(&mut paragraph, &mut lines);
            fence = Some(trimmed[..3].to_owned());
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut paragraph, &mut lines);
            if lines
                .last()
                .is_some_and(|line| line.kind != LineKind::Blank)
            {
                lines.push(PreviewLine::new(LineKind::Blank, ""));
            }
            continue;
        }
        let hashes = trimmed.bytes().take_while(|byte| *byte == b'#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            flush(&mut paragraph, &mut lines);
            lines.push(PreviewLine::new(
                LineKind::Heading,
                trimmed[hashes..].trim(),
            ));
            continue;
        }
        if is_list_item(trimmed) {
            flush(&mut paragraph, &mut lines);
            paragraph = Some(raw.trim_end().to_owned());
            continue;
        }
        match paragraph.as_mut() {
            Some(text) => {
                text.push(' ');
                text.push_str(trimmed.trim_end());
            }
            None => paragraph = Some(raw.trim_end().to_owned()),
        }
    }
    flush(&mut paragraph, &mut lines);
    while lines
        .last()
        .is_some_and(|line| line.kind == LineKind::Blank)
    {
        lines.pop();
    }
    lines
}

fn is_list_item(line: &str) -> bool {
    if ["- ", "* ", "+ "]
        .iter()
        .any(|marker| line.starts_with(marker))
    {
        return true;
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && (line[digits..].starts_with(". ") || line[digits..].starts_with(") "))
}

/// One preview line after layout, in content pixels.
struct LaidLine {
    kind: LineKind,
    block: Option<TextBlock>,
    /// How far right of the content edge the text starts.
    indent: f32,
    y: f32,
    height: f32,
    /// Query matches, in block pixels.
    highlights: Vec<Rect>,
}

struct LaidPreview {
    lines: Vec<LaidLine>,
    height: f32,
    /// Where the first match in the response is, in content pixels.
    first_match: Option<f32>,
}

struct CachedPreview {
    row: usize,
    width: u32,
    query: String,
    laid: LaidPreview,
}

/// The preview of the selected turn, laid out once per row, width and query
/// and kept for the last [`PREVIEW_CACHE`] of them.
pub struct TurnPreview {
    index: Rc<TurnIndex>,
    theme: Theme,
    fonts: Rc<RefCell<Fonts>>,
    now: i64,
    row: Option<usize>,
    query: String,
    /// Content pixels scrolled past.
    scroll: f32,
    /// Scroll to the first match on the next paint.
    seek_match: bool,
    /// The height of the last viewport painted, for `ctrl+d`.
    viewport: f32,
    /// The tallest the content may scroll, from the last paint.
    max_scroll: f32,
    cache: VecDeque<CachedPreview>,
}

impl TurnPreview {
    pub fn new(index: Rc<TurnIndex>, theme: Theme, fonts: Rc<RefCell<Fonts>>, now: i64) -> Self {
        Self {
            index,
            theme,
            fonts,
            now,
            row: None,
            query: String::new(),
            scroll: 0.0,
            seek_match: false,
            viewport: 400.0,
            max_scroll: f32::INFINITY,
            cache: VecDeque::new(),
        }
    }

    /// The layout of the selected row at `width`, from the cache or made now.
    fn laid(&mut self, row: usize, width: f32, scale: f32) -> Option<&LaidPreview> {
        let key_width = width.round().max(1.0) as u32;
        let found = self.cache.iter().position(|cached| {
            cached.row == row && cached.width == key_width && cached.query == self.query
        });
        let cached = match found {
            Some(at) => self.cache.remove(at)?,
            None => {
                let turn = self.index.turns.get(row)?;
                let laid = self.lay_out(turn, width, scale);
                CachedPreview {
                    row,
                    width: key_width,
                    query: self.query.clone(),
                    laid,
                }
            }
        };
        self.cache.push_front(cached);
        self.cache.truncate(PREVIEW_CACHE);
        self.cache.front().map(|cached| &cached.laid)
    }

    fn lay_out(&self, turn: &IndexedTurn, width: f32, scale: f32) -> LaidPreview {
        let mut fonts = self.fonts.borrow_mut();
        let theme = &self.theme;
        let base = theme.font_size * 0.95 * scale;
        let mut y = 0.0;
        let mut lines = Vec::new();
        let mut first_match = None;
        let mut previous = None;
        for line in preview_lines(turn) {
            let (size, style) = match line.kind {
                LineKind::Prompt => (base * 0.92, TextStyle::sans(theme.muted)),
                LineKind::Heading => (base * 1.08, TextStyle::sans(theme.strong).bold()),
                LineKind::Code => (base * 0.88, TextStyle::mono(theme.ink)),
                _ => (base, TextStyle::sans(theme.ink)),
            };
            let line_height = size * 1.45;
            match line.kind {
                LineKind::Blank => {
                    y += base * 0.6;
                    previous = Some(line.kind);
                    continue;
                }
                LineKind::Rule => {
                    y += base * 0.5;
                    lines.push(LaidLine {
                        kind: LineKind::Rule,
                        block: None,
                        indent: 0.0,
                        y,
                        height: 1.0,
                        highlights: Vec::new(),
                    });
                    y += base * 0.9;
                    previous = Some(line.kind);
                    continue;
                }
                LineKind::Heading if previous.is_some_and(|kind| kind != LineKind::Rule) => {
                    y += base * 0.4;
                }
                LineKind::Code if previous != Some(LineKind::Code) => y += base * 0.3,
                _ => {}
            }
            if previous == Some(LineKind::Code) && line.kind != LineKind::Code {
                y += base * 0.3;
            }
            let text = if line.text.is_empty() {
                " "
            } else {
                &line.text
            };
            let mut block = TextBlock::new(&mut fonts, size, line_height);
            block.set_text(&mut fonts, text, style, &theme.families);
            let indent = if line.kind == LineKind::Code {
                10.0 * scale
            } else {
                0.0
            };
            block.set_width(&mut fonts, Some((width - 2.0 * indent).max(20.0)));
            let height = block.height().max(line_height);
            let matches = if line.kind == LineKind::Prompt {
                Vec::new()
            } else {
                find_matches(text, &self.query)
            };
            let mut highlights = Vec::new();
            for range in &matches {
                for glyph in block.glyphs() {
                    if glyph.start >= range.end || glyph.end <= range.start {
                        continue;
                    }
                    let top = glyph.baseline - size * 1.05;
                    highlights.push(Rect::new(glyph.x + indent, top, glyph.width, size * 1.35));
                    if first_match.is_none() {
                        first_match = Some(y + top);
                    }
                }
            }
            lines.push(LaidLine {
                kind: line.kind,
                block: Some(block),
                indent,
                y,
                height,
                highlights,
            });
            y += height;
            previous = Some(line.kind);
        }
        LaidPreview {
            lines,
            height: y,
            first_match,
        }
    }

    /// How many previews are cached.
    #[cfg(test)]
    fn cached(&self) -> usize {
        self.cache.len()
    }
}

impl ListPreview for TurnPreview {
    /// The whole title ranks first, then the query in the title, in the prompt
    /// and in the response body, and last its letters scattered through the
    /// title. Prompt and body hits keep the list's order.
    fn score(&self, row: usize, query: &str) -> Option<(i64, Vec<usize>)> {
        let turn = self.index.turns.get(row)?;
        if let Some((score, positions)) = whole_match(query, &turn.title, 0) {
            let whole_title = positions.len() == turn.title.chars().count();
            let tier = if whole_title { 3_000_000 } else { 2_000_000 };
            return Some((tier + score, positions));
        }
        let order = row as i64;
        if !find_matches(&turn.prompt, query).is_empty() {
            return Some((1_000_000 - order, Vec::new()));
        }
        if !find_matches(&turn.response, query).is_empty() {
            return Some((-order, Vec::new()));
        }
        let (score, positions) = fuzzy_score(query, &turn.title)?;
        Some((score - 1_000_000, positions))
    }

    fn select(&mut self, row: Option<usize>, query: &str) {
        if self.row == row && self.query == query {
            return;
        }
        self.row = row;
        self.query = query.to_owned();
        self.scroll = 0.0;
        self.max_scroll = f32::INFINITY;
        self.seek_match = !query.is_empty();
    }

    fn showing(&self) -> Option<usize> {
        self.row
    }

    fn scroll(&mut self, half_pages: i32) -> bool {
        if self.row.is_none() {
            return false;
        }
        let next = (self.scroll + half_pages as f32 * self.viewport / 2.0)
            .clamp(0.0, self.max_scroll.max(0.0));
        if next == self.scroll {
            return false;
        }
        self.scroll = next;
        true
    }

    fn set_font_size(&mut self, font_size: f32) {
        if self.theme.font_size == font_size {
            return;
        }
        self.theme.font_size = font_size;
        // Cached layouts are for the old size.
        self.cache.clear();
    }

    fn paint(&mut self, canvas: &mut Canvas, rect: Rect, scale: f32) {
        let (width, height) = (rect.w.floor() as u32, rect.h.floor() as u32);
        if width < 4 || height < 4 {
            return;
        }
        let pad = 16.0 * scale;
        let content_width = (rect.w - 2.0 * pad).max(20.0);
        let viewport = (rect.h - 2.0 * pad).max(1.0);
        self.viewport = viewport;
        let background = self.theme.raised;
        let mut pixels = vec![background.to_pixel(); width as usize * height as usize];
        let mut offscreen = Canvas::new(&mut pixels, width, height);
        if let Some(row) = self.row {
            let seek = std::mem::take(&mut self.seek_match);
            let (theme, fonts) = (self.theme.clone(), self.fonts.clone());
            let mut scroll = self.scroll;
            let mut max_scroll = 0.0;
            if let Some(laid) = self.laid(row, content_width, scale) {
                max_scroll = (laid.height - viewport).max(0.0);
                if seek && let Some(at) = laid.first_match {
                    scroll = at - viewport / 3.0;
                }
                scroll = scroll.clamp(0.0, max_scroll);
                paint_laid(
                    &mut offscreen,
                    &theme,
                    &fonts,
                    laid,
                    pad,
                    scroll,
                    content_width,
                    viewport,
                );
            }
            self.scroll = scroll;
            self.max_scroll = max_scroll;
        }
        let mut data = Vec::with_capacity(pixels.len() * 4);
        for pixel in pixels {
            data.extend_from_slice(&[(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8, 255]);
        }
        let Some(size) = tiny_skia::IntSize::from_wh(width, height) else {
            return;
        };
        let Some(pixmap) = tiny_skia::Pixmap::from_vec(data, size) else {
            return;
        };
        canvas.draw_pixmap(&pixmap, rect.x, rect.y);
        canvas.stroke_rect(
            Rect::new(rect.x.round(), rect.y.round(), width as f32, height as f32),
            1.0 * scale,
            self.theme.rule,
        );
    }

    fn paint_row(
        &self,
        canvas: &mut Canvas,
        rect: Rect,
        row: usize,
        positions: &[usize],
        selected: bool,
        scale: f32,
    ) {
        let Some(turn) = self.index.turns.get(row) else {
            return;
        };
        let theme = &self.theme;
        let mut fonts = self.fonts.borrow_mut();
        let size = (theme.font_size * 0.92 * scale).max(11.0 * scale);
        let small = size * 0.82;
        let line = size * 1.35;
        let pad = 12.0 * scale;
        let (base, accent) = if selected {
            (theme.strong, theme.teal)
        } else {
            (theme.ink, theme.amber)
        };
        let top = rect.y + (rect.h - line - small * 1.35) / 2.0;
        let available = (rect.w - 2.0 * pad).max(0.0);

        let ordinal = format!("#{}  ", turn.ordinal);
        let max_chars = ((available / (size * 0.55)) as usize)
            .saturating_sub(ordinal.chars().count())
            .max(4);
        let title = page_meta::shorten(&turn.title, max_chars);
        let marked: BTreeSet<usize> = positions.iter().copied().collect();
        let mut pieces: Vec<(String, TextStyle)> = vec![(ordinal, TextStyle::sans(theme.muted))];
        pieces.extend(
            runs(&title, &marked).into_iter().map(|(text, matched)| {
                (text, TextStyle::sans(if matched { accent } else { base }))
            }),
        );
        draw_spans(
            canvas,
            &mut fonts,
            theme,
            &pieces,
            size,
            line,
            rect.x + pad,
            top,
            base,
        );

        let detail = row_detail(turn, self.now);
        let length = sans_block(&mut fonts, theme, small, &detail.length, theme.muted);
        let length_width = super::extent(&length);
        canvas.draw_text(
            &mut fonts,
            &length,
            rect.right() - pad - length_width,
            top + line,
            theme.muted,
        );
        let mut pieces = Vec::new();
        if let Some(time) = &detail.time {
            pieces.push((format!("{time}  ·  "), TextStyle::sans(base)));
        }
        let used = pieces.first().map_or(0, |(text, _)| text.chars().count());
        let room = (available - length_width - 12.0 * scale).max(0.0);
        let max_chars = ((room / (small * 0.55)) as usize)
            .saturating_sub(used)
            .max(4);
        pieces.push((
            page_meta::shorten(&detail.prompt, max_chars),
            TextStyle::sans(theme.muted),
        ));
        draw_spans(
            canvas,
            &mut fonts,
            theme,
            &pieces,
            small,
            small * 1.35,
            rect.x + pad,
            top + line,
            base,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_laid(
    canvas: &mut Canvas,
    theme: &Theme,
    fonts: &Rc<RefCell<Fonts>>,
    laid: &LaidPreview,
    pad: f32,
    scroll: f32,
    width: f32,
    viewport: f32,
) {
    let mut fonts = fonts.borrow_mut();
    let highlight = Color {
        a: 110,
        ..theme.amber
    };
    for line in &laid.lines {
        if line.y + line.height < scroll || line.y > scroll + viewport + pad {
            continue;
        }
        let y = pad + line.y - scroll;
        match line.kind {
            LineKind::Rule => canvas.hline(pad, y, width, theme.rule),
            LineKind::Code => {
                canvas.fill_rect(Rect::new(pad, y, width, line.height), theme.code_bg)
            }
            _ => {}
        }
        let Some(block) = &line.block else {
            continue;
        };
        for rect in &line.highlights {
            canvas.fill_rect(
                Rect::new(pad + rect.x, y + rect.y, rect.w, rect.h),
                highlight,
            );
        }
        canvas.draw_text(&mut fonts, block, pad + line.indent, y, theme.ink);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_spans(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    theme: &Theme,
    pieces: &[(String, TextStyle)],
    size: f32,
    line: f32,
    x: f32,
    y: f32,
    base: Color,
) {
    let spans: Vec<Span> = pieces
        .iter()
        .map(|(text, style)| Span {
            text,
            style: *style,
        })
        .collect();
    let mut block = TextBlock::new(fonts, size, line);
    block.set_spans(fonts, &spans, TextStyle::sans(base), &theme.families);
    block.set_width(fonts, None);
    canvas.draw_text(fonts, &block, x, y, base);
}

/// `text` in sans on one line.
fn sans_block(fonts: &mut Fonts, theme: &Theme, size: f32, text: &str, color: Color) -> TextBlock {
    let mut block = TextBlock::new(fonts, size, size * 1.35);
    block.set_text(fonts, text, TextStyle::sans(color), &theme.families);
    block.set_width(fonts, None);
    block
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{buffers::Buffers, window::PageFactory};
    use limpid_core::{codex::Turn, turn_index::index_turns};

    const NOW: i64 = 1_795_000_000;

    fn turn(prompt: &str, response: &str, at: Option<&str>) -> Turn {
        Turn {
            prompt: prompt.into(),
            response: response.into(),
            at: at.map(str::to_owned),
        }
    }

    /// Turns oldest first, as a session has them.
    fn index_of(turns: &[Turn]) -> TurnIndex {
        TurnIndex {
            agent: "claude".into(),
            session_id: Some("sess-wu8".into()),
            model: Some("opus".into()),
            feedback_sock: Some("/nonexistent/claude-sess-wu8.sock".into()),
            cwd: Some("/work/limpid".into()),
            source: None,
            created_at: "2026-11-28T21:04:11Z".into(),
            turns: index_turns(turns),
        }
    }

    fn sample() -> TurnIndex {
        index_of(&[
            turn(
                "write the notes",
                "# Release notes\n\nThe first draft.",
                None,
            ),
            turn(
                "how do I set it up?",
                "# Setup\n\nRun the release script.",
                None,
            ),
            turn("and the tests", "# Tests\n\nAll green.", None),
        ])
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("limpid-turns-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn scratch_paths(dir: &Path) -> Paths {
        Paths {
            home: Some(dir.join("home")),
            config: Some(dir.join("config")),
            cache: Some(dir.join("cache")),
            data: Some(dir.join("data")),
        }
    }

    type Opened = Rc<RefCell<Vec<Handoff>>>;

    fn picker_page(index: TurnIndex, paths: Paths) -> (TurnPickerPage, Opened) {
        let opened: Opened = Rc::new(RefCell::new(Vec::new()));
        let sink = opened.clone();
        let setup = TurnPickerSetup {
            theme: Theme::dark(),
            fonts: Rc::new(RefCell::new(Fonts::new())),
            paths,
            now: NOW,
        };
        let page = TurnPickerPage::new(
            index,
            Path::new("/work/limpid"),
            setup,
            Box::new(move |handoff| {
                sink.borrow_mut().push(handoff);
                Ok(())
            }),
        );
        (page, opened)
    }

    fn key(name: &str) -> KeyInput {
        KeyInput::named(name)
    }

    fn type_query(page: &mut TurnPickerPage, query: &str) {
        page.key_input(&key("/"));
        for character in query.chars() {
            page.key_input(&key(&character.to_string()));
        }
    }

    fn shown_rows(page: &TurnPickerPage) -> Vec<usize> {
        page.picker
            .entries
            .iter()
            .filter_map(|entry| entry.row)
            .collect()
    }

    fn paint(page: &mut TurnPickerPage, width: u32, height: u32) {
        let mut pixels = vec![0u32; width as usize * height as usize];
        let mut canvas = Canvas::new(&mut pixels, width, height);
        page.paint(&mut canvas, 1.0);
    }

    #[test]
    fn should_match_a_query_in_the_response_body_and_rank_it_below_a_title_match() {
        let (mut page, _) = picker_page(sample(), Paths::default());
        // Newest first: Tests (0), Setup (1), Release notes (2).
        assert_eq!(shown_rows(&page), vec![0, 1, 2]);
        type_query(&mut page, "release");
        assert_eq!(
            shown_rows(&page),
            vec![2, 1],
            "the title hit comes first, then the body hit; Tests does not match"
        );
        assert_eq!(page.picker.entries[0].positions.len(), "release".len());
        assert!(page.picker.entries[1].positions.is_empty());
    }

    #[test]
    fn should_rank_a_prompt_match_between_title_and_body_matches() {
        let index = index_of(&[
            turn("p", "# Deploy\n\nnothing", None),
            turn("p", "# Other\n\nwe deploy on fridays", None),
            turn("please deploy it", "# Third\n\nok", None),
        ]);
        let (mut page, _) = picker_page(index, Paths::default());
        type_query(&mut page, "deploy");
        assert_eq!(shown_rows(&page), vec![2, 0, 1]);
    }

    #[test]
    fn should_rank_the_whole_title_first_and_scattered_letters_last() {
        let index = index_of(&[
            turn("p", "# Plan\n\nnothing", None),
            turn("p", "# The plan for zoom\n\nnothing", None),
            turn("p", "# Other\n\nwe plan ahead", None),
            turn("p", "# Pickle and nap\n\nnothing", None),
        ]);
        let (mut page, _) = picker_page(index, Paths::default());
        type_query(&mut page, "plan");
        assert_eq!(shown_rows(&page), vec![3, 2, 1, 0]);
    }

    #[test]
    fn should_lay_the_preview_out_again_larger_when_the_font_size_grows() {
        let mut preview = TurnPreview::new(
            Rc::new(sample()),
            Theme::dark(),
            Rc::new(RefCell::new(Fonts::new())),
            NOW,
        );
        preview.select(Some(0), "");
        let before = preview.laid(0, 400.0, 1.0).unwrap().height;
        preview.set_font_size(Theme::dark().font_size * 2.0);
        assert_eq!(preview.cached(), 0);
        let after = preview.laid(0, 400.0, 1.0).unwrap().height;
        assert!(after > before * 1.5, "{before} -> {after}");
    }

    #[test]
    fn should_redraw_rows_and_preview_when_the_response_picker_zooms() {
        let (mut page, _) = picker_page(sample(), Paths::default());
        let draw = |page: &mut TurnPickerPage| {
            let mut pixels = vec![0u32; 1600 * 800];
            page.paint(&mut Canvas::new(&mut pixels, 1600, 800), 1.0);
            // The pane's own pixels: the picker's chrome zooms regardless.
            let pane: Vec<u32> = (260..700)
                .flat_map(|y| pixels[y * 1600 + 700..y * 1600 + 1500].to_vec())
                .collect();
            let background = Theme::dark().raised.to_pixel();
            pane.iter().filter(|&&p| p != background).count()
        };
        let before = draw(&mut page);
        for _ in 0..10 {
            page.key_input(&key("+"));
        }
        let after = draw(&mut page);
        assert!(after > before, "{before} -> {after}");
    }

    #[test]
    fn should_ask_for_ticks_while_the_command_line_completes() {
        let (mut page, _) = picker_page(sample(), Paths::default());
        for name in [":", "c", "d", "space", "tab"] {
            page.key_input(&key(name));
        }
        assert!(page.wants_ticks());
        page.key_input(&key("escape"));
        assert!(!page.wants_ticks());
    }

    #[test]
    fn should_update_the_preview_when_the_selection_moves() {
        let (mut page, _) = picker_page(sample(), Paths::default());
        let showing = |page: &TurnPickerPage| page.picker.preview.as_ref().unwrap().showing();
        assert_eq!(showing(&page), Some(0));
        page.key_input(&key("j"));
        assert_eq!(showing(&page), Some(1));
        page.key_input(&key("down"));
        assert_eq!(showing(&page), Some(2));
        page.key_input(&key("k"));
        assert_eq!(showing(&page), Some(1));
        type_query(&mut page, "zzzz");
        assert_eq!(showing(&page), None, "nothing matches, nothing to show");
        paint(&mut page, 1200, 800);
    }

    #[test]
    fn should_lay_out_the_selected_turn_when_the_preview_paints() {
        let index = Rc::new(sample());
        let mut preview = TurnPreview::new(
            index,
            Theme::dark(),
            Rc::new(RefCell::new(Fonts::new())),
            NOW,
        );
        let mut pixels = vec![0u32; 600 * 400];
        let mut canvas = Canvas::new(&mut pixels, 600, 400);
        preview.select(Some(1), "");
        preview.paint(&mut canvas, Rect::new(0.0, 0.0, 600.0, 400.0), 1.0);
        let front = preview.cache.front().unwrap();
        assert_eq!(front.row, 1);
        let kinds: Vec<LineKind> = front.laid.lines.iter().map(|line| line.kind).collect();
        assert_eq!(
            kinds,
            vec![
                LineKind::Prompt,
                LineKind::Rule,
                LineKind::Heading,
                LineKind::Text
            ]
        );
    }

    fn long_turn() -> TurnIndex {
        let filler: String = (0..120)
            .map(|line| format!("Filler paragraph {line}.\n\n"))
            .collect();
        index_of(&[turn(
            "find it",
            &format!("# Long\n\n{filler}The needle is here.\n\nMore after."),
            None,
        )])
    }

    #[test]
    fn should_scroll_the_preview_to_the_first_body_match_of_the_query() {
        let mut preview = TurnPreview::new(
            Rc::new(long_turn()),
            Theme::dark(),
            Rc::new(RefCell::new(Fonts::new())),
            NOW,
        );
        let mut pixels = vec![0u32; 600 * 400];
        let mut canvas = Canvas::new(&mut pixels, 600, 400);
        let rect = Rect::new(0.0, 0.0, 600.0, 400.0);
        preview.select(Some(0), "");
        preview.paint(&mut canvas, rect, 1.0);
        assert_eq!(preview.scroll, 0.0, "no query, no scroll");
        preview.select(Some(0), "NEEDLE");
        preview.paint(&mut canvas, rect, 1.0);
        let first = preview.cache.front().unwrap().laid.first_match.unwrap();
        assert!(preview.scroll > 0.0, "scrolled to the match");
        assert!(
            first >= preview.scroll && first < preview.scroll + preview.viewport,
            "the match at {first} is in view from {} over {}",
            preview.scroll,
            preview.viewport
        );
        let highlighted: usize = preview
            .cache
            .front()
            .unwrap()
            .laid
            .lines
            .iter()
            .map(|line| line.highlights.len())
            .sum();
        assert_eq!(highlighted, "needle".len(), "one box per matched glyph");
    }

    #[test]
    fn should_scroll_the_preview_by_half_a_viewport_with_ctrl_d_and_ctrl_u() {
        let (mut page, _) = picker_page(long_turn(), Paths::default());
        paint(&mut page, 1200, 800);
        assert!(page.key_input(&key("ctrl+d")));
        paint(&mut page, 1200, 800);
        assert!(page.key_input(&key("ctrl+u")));
        assert!(!page.key_input(&key("ctrl+u")), "already at the top");
    }

    #[test]
    fn should_cache_at_most_8_previews() {
        let turns: Vec<Turn> = (0..12)
            .map(|at| turn("p", &format!("# Response {at}\n\nbody"), None))
            .collect();
        let mut preview = TurnPreview::new(
            Rc::new(index_of(&turns)),
            Theme::dark(),
            Rc::new(RefCell::new(Fonts::new())),
            NOW,
        );
        let mut pixels = vec![0u32; 300 * 200];
        let mut canvas = Canvas::new(&mut pixels, 300, 200);
        for row in 0..12 {
            preview.select(Some(row), "");
            preview.paint(&mut canvas, Rect::new(0.0, 0.0, 300.0, 200.0), 1.0);
        }
        assert_eq!(preview.cached(), PREVIEW_CACHE);
        let rows: Vec<usize> = preview.cache.iter().map(|cached| cached.row).collect();
        assert_eq!(rows, vec![11, 10, 9, 8, 7, 6, 5, 4], "the newest are kept");
        preview.select(Some(6), "");
        preview.paint(&mut canvas, Rect::new(0.0, 0.0, 300.0, 200.0), 1.0);
        assert_eq!(preview.cached(), PREVIEW_CACHE, "a hit adds nothing");
        assert_eq!(preview.cache.front().unwrap().row, 6);
    }

    struct OpenedPage(PathBuf);

    impl Page for OpenedPage {
        fn title(&self) -> String {
            "opened".into()
        }
        fn paint(&mut self, _canvas: &mut Canvas, _scale: f32) {}
        fn key(&mut self, _event: &KeyEvent) -> bool {
            false
        }
        fn buffer_path(&self) -> Option<PathBuf> {
            Some(self.0.clone())
        }
    }

    #[test]
    fn should_replace_the_picker_with_the_page_when_enter_is_pressed() {
        let dir = scratch("enter");
        let paths = scratch_paths(&dir);
        let (mut page, opened) = picker_page(sample(), paths.clone());
        page.key_input(&key("j"));
        page.key_input(&key("enter"));
        assert!(opened.borrow().is_empty(), "nothing opens aside");
        let mut buffers = Buffers::new(Box::new(page));
        let mut factory: PageFactory = Box::new(|handoff: &Handoff| {
            Ok(Box::new(OpenedPage(handoff.path.clone())) as Box<dyn Page>)
        });
        assert!(buffers.drain_requests(&mut factory));
        assert!(
            !buffers.current().is_placeholder(),
            "the page took its place"
        );
        assert_eq!(buffers.ids().len(), 1, "one buffer, not two");
        let shown = buffers.current().buffer_path().unwrap();
        assert_eq!(shown.extension().unwrap(), "md");
        let markdown = std::fs::read_to_string(&shown).unwrap();
        assert!(markdown.contains("Setup"), "the selected turn: {markdown}");
        let meta = std::fs::read_to_string(shown.with_extension("meta.json")).unwrap();
        assert!(meta.contains("claude-sess-wu8.sock"), "{meta}");
        let recents = recent::load(&paths);
        assert_eq!(recents.len(), 1, "{recents:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_the_picker_open_when_ctrl_enter_opens_a_response_in_a_new_window() {
        let dir = scratch("aside");
        let (mut page, opened) = picker_page(sample(), scratch_paths(&dir));
        page.key_input(&key("ctrl+enter"));
        page.key_input(&key("j"));
        page.key_input(&key("ctrl+enter"));
        let opened = opened.borrow();
        assert_eq!(opened.len(), 2);
        assert_ne!(opened[0].path, opened[1].path, "two different turns");
        assert_eq!(opened[0].cwd.as_deref(), Some(Path::new("/work/limpid")));
        assert!(
            page.take_requests().is_empty(),
            "nothing replaces the picker"
        );
        assert!(!page.closing());
        assert!(page.is_placeholder());
        assert!(!page.picker.finished, "the picker still takes keys");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_show_the_write_error_in_the_status_slot_when_the_page_cannot_be_written() {
        let dir = scratch("unwritable");
        // The cache directory is a file, so the page cannot be written.
        std::fs::write(dir.join("cache"), "not a directory").unwrap();
        let (mut page, opened) = picker_page(sample(), scratch_paths(&dir));
        page.key_input(&key("enter"));
        assert!(page.take_requests().is_empty());
        assert!(!page.closing());
        let status = page.picker.status_text();
        assert!(status.starts_with("Could not write the page"), "{status}");
        page.key_input(&key("ctrl+enter"));
        assert!(opened.borrow().is_empty());
        assert!(
            page.picker
                .status_text()
                .starts_with("Could not write the page")
        );
        page.key_input(&key("j"));
        assert_eq!(
            page.picker.status_text(),
            "3 responses",
            "the next key clears it"
        );
        page.key_input(&key("enter"));
        assert!(
            page.picker
                .status_text()
                .starts_with("Could not write the page"),
            "the picker still answers after a failure"
        );
        paint(&mut page, 1200, 800);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_show_the_open_error_in_the_status_slot_when_the_window_cannot_open_the_page() {
        let (mut page, _) = picker_page(sample(), Paths::default());
        page.show_message("Could not open the page: boom".into());
        assert_eq!(page.picker.status_text(), "Could not open the page: boom");
    }

    #[test]
    fn should_close_when_escape_or_q_is_pressed() {
        let (mut page, _) = picker_page(sample(), Paths::default());
        page.key_input(&key("escape"));
        assert!(page.closing());
        let (mut page, _) = picker_page(sample(), Paths::default());
        page.key_input(&key("q"));
        assert!(page.closing());
    }

    #[test]
    fn should_leave_the_search_for_normal_mode_when_escape_is_pressed_while_searching() {
        let (mut page, _) = picker_page(sample(), Paths::default());
        type_query(&mut page, "set");
        page.key_input(&key("escape"));
        assert!(!page.closing());
        page.key_input(&key("escape"));
        assert!(page.closing());
    }

    #[test]
    fn should_name_the_window_after_the_project_when_titled() {
        let (page, _) = picker_page(sample(), Paths::default());
        assert_eq!(page.title(), "Responses — limpid");
    }

    #[test]
    fn should_show_relative_times_and_omit_them_for_turns_without_one() {
        let index = index_of(&[
            turn("old\nsecond line", "# A", Some("2026-11-20T10:00:00Z")),
            turn("", "# B", None),
            turn("recent", "# C", Some("2026-11-28T09:56:00.123Z")),
        ]);
        let now = parse_rfc3339("2026-11-28T10:00:00Z").unwrap();
        let details: Vec<RowDetail> = index
            .turns
            .iter()
            .map(|turn| row_detail(turn, now))
            .collect();
        assert_eq!(details[0].time.as_deref(), Some("4m ago"));
        assert_eq!(details[0].prompt, "recent");
        assert_eq!(details[1].time, None, "no time, no label");
        assert_eq!(details[1].prompt, "");
        assert_eq!(details[2].time.as_deref(), Some("Nov 20"));
        assert_eq!(details[2].prompt, "old", "only the first prompt line");
        assert_eq!(details[2].length, "3");

        let hour = 3600;
        assert_eq!(relative_time(now - 5, now), "just now");
        assert_eq!(relative_time(now + 500, now), "just now", "clock skew");
        assert_eq!(relative_time(now - 4 * 60, now), "4m ago");
        assert_eq!(relative_time(now - 3 * hour, now), "3h ago");
        assert_eq!(relative_time(now - 30 * hour, now), "yesterday");
        assert_eq!(relative_time(now - 60 * hour, now), "Nov 25");
        let last_year = parse_rfc3339("2025-12-31T23:00:00Z").unwrap();
        assert_eq!(relative_time(last_year, now), "2025-12-31");
    }

    #[test]
    fn should_parse_rfc3339_times_with_fractions_and_offsets() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-11-28T21:04:11Z"), Some(1_795_899_851));
        assert_eq!(
            parse_rfc3339("2026-11-28T22:04:11.999+01:00"),
            parse_rfc3339("2026-11-28T21:04:11Z")
        );
        assert_eq!(
            parse_rfc3339("2026-11-28T20:04:11-01:00"),
            parse_rfc3339("2026-11-28T21:04:11Z")
        );
        assert_eq!(parse_rfc3339("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        for bad in [
            "",
            "yesterday",
            "2026-13-01T00:00:00Z",
            "2026-11-28",
            "2026-11-28T21:04:11+0100",
            "２０２６-11-28T21:04:11Z",
        ] {
            assert_eq!(parse_rfc3339(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn should_shorten_lengths_to_thousands() {
        assert_eq!(short_length(0), "0");
        assert_eq!(short_length(999), "999");
        assert_eq!(short_length(4210), "4.2k");
        assert_eq!(short_length(120_400), "120k");
    }

    #[test]
    fn should_find_every_match_ignoring_case_when_searching_text() {
        assert_eq!(
            find_matches("Needle and NEEDLE", "needle"),
            vec![0..6, 11..17]
        );
        assert_eq!(find_matches("ünï ÜNÏ", "ÜnÏ"), vec![0..5, 6..11]);
        assert!(find_matches("abc", "").is_empty());
        assert!(find_matches("ab", "abc").is_empty());
        assert_eq!(find_matches("aaaa", "aa"), vec![0..2, 2..4], "no overlaps");
    }

    #[test]
    fn should_keep_reading_order_markers_and_code_when_building_a_preview() {
        let index = index_of(&[turn(
            "one\n\ntwo\nthree\nfour",
            "## Heading\nfirst line\nsecond line\n\n- item one\n- item two\n1. numbered\n\n```rust\nlet x = 1;\n\nlet y = 2;\n```\nafter",
            None,
        )]);
        let lines = preview_lines(&index.turns[0]);
        let expected = vec![
            PreviewLine::new(LineKind::Prompt, "one"),
            PreviewLine::new(LineKind::Prompt, "two"),
            PreviewLine::new(LineKind::Prompt, "three …"),
            PreviewLine::new(LineKind::Rule, ""),
            PreviewLine::new(LineKind::Heading, "Heading"),
            PreviewLine::new(LineKind::Text, "first line second line"),
            PreviewLine::new(LineKind::Blank, ""),
            PreviewLine::new(LineKind::Text, "- item one"),
            PreviewLine::new(LineKind::Text, "- item two"),
            PreviewLine::new(LineKind::Text, "1. numbered"),
            PreviewLine::new(LineKind::Blank, ""),
            PreviewLine::new(LineKind::Code, "let x = 1;"),
            PreviewLine::new(LineKind::Code, ""),
            PreviewLine::new(LineKind::Code, "let y = 2;"),
            PreviewLine::new(LineKind::Text, "after"),
        ];
        assert_eq!(lines, expected);
    }

    #[test]
    fn should_show_an_unclosed_fence_as_code_to_the_end() {
        let index = index_of(&[turn("", "text\n```\ncode $x$ \\[y\\]", None)]);
        let lines = preview_lines(&index.turns[0]);
        assert_eq!(
            lines.last(),
            Some(&PreviewLine::new(LineKind::Code, "code $x$ \\[y\\]"))
        );
    }

    #[test]
    fn should_paint_without_panicking_when_the_window_is_tiny_or_the_index_is_empty() {
        let (mut page, _) = picker_page(index_of(&[]), Paths::default());
        paint(&mut page, 1200, 800);
        paint(&mut page, 20, 20);
        page.key_input(&key("enter"));
        page.key_input(&key("ctrl+enter"));
        page.key_input(&key("ctrl+d"));
        let (mut page, _) = picker_page(sample(), Paths::default());
        paint(&mut page, 600, 500);
        paint(&mut page, 3, 3);
    }
}
