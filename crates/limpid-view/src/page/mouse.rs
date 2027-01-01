//! Pointer gestures use the same cursor and visual selection as the keys.

use super::*;
use crate::{
    editor::paint::cell_size,
    feedback::{BoxGesture, StopRef, boxes::scaled_theme},
    layout::field::box_inner,
    nav::FeedbackAction,
    paint::{self, Rect},
};
use std::ops::Range;
use winit::{event::MouseButton, window::CursorIcon};

const DOUBLE_CLICK_MS: u64 = 500;
const DRAG_DISTANCE: f32 = 5.0;
const RESIZE_REACH: f32 = 6.0;
const MIN_RAIL_WIDTH: f32 = 100.0;

// One row of the right-click menu. The labels are the actions the keys run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuAction {
    Copy,
    CopyMarkdown,
    Comment,
    EditBlock,
    Answer,
    Edit,
    Delete,
    CommentSelection,
}

impl MenuAction {
    fn label(self) -> &'static str {
        match self {
            Self::Copy => "Copy",
            Self::CopyMarkdown => "Copy as Markdown",
            Self::Comment => "Comment",
            Self::EditBlock => "Edit block",
            Self::Answer => "Answer",
            Self::Edit => "Edit",
            Self::Delete => "Delete",
            Self::CommentSelection => "Comment on selection",
        }
    }
}

// A small menu at the pointer, acting on the stop or selection under it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ContextMenu {
    items: Vec<MenuAction>,
    target: Option<Range<usize>>,
    selection: Option<Range<usize>>,
    active: usize,
    origin: (f32, f32),
}

impl ContextMenu {
    fn labels(&self) -> Vec<&'static str> {
        self.items.iter().map(|item| item.label()).collect()
    }
}

#[derive(Default)]
pub(super) struct Mouse {
    position: Option<(f32, f32)>,
    gesture: Option<Gesture>,
    last_click: Option<Click>,
    box_click: Option<BoxClick>,
}

enum Gesture {
    Selecting {
        anchor: Range<usize>,
        origin: (f32, f32),
        dragging: bool,
    },
    BoxSelecting {
        origin: (f32, f32),
        dragging: bool,
    },
    Resizing {
        offset: f32,
    },
}

struct Click {
    src: Range<usize>,
    position: (f32, f32),
    time_ms: u64,
}

struct BoxClick {
    position: (f32, f32),
    time_ms: u64,
}

impl Mouse {
    pub(super) fn interrupt(&mut self) {
        self.gesture = None;
        self.last_click = None;
        self.box_click = None;
    }
}

impl DocPage {
    fn menu_rect(&self) -> Option<Rect> {
        let menu = self.menu.as_ref()?;
        Some(paint::menu_rect(
            menu.origin,
            &menu.labels(),
            &self.theme,
            self.scale,
            (self.viewport_width, self.viewport_height),
        ))
    }

    fn menu_item_at(&self, (x, y): (f32, f32)) -> Option<usize> {
        let menu = self.menu.as_ref()?;
        let rect = self.menu_rect()?;
        if x < rect.x || x >= rect.right() || y < rect.y || y >= rect.bottom() {
            return None;
        }
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        let size = (self.theme.font_size * 0.85 * scale).max(11.0 * scale);
        let row = (size * 1.9).max(24.0 * scale);
        let at = ((y - rect.y - 6.0 * scale) / row).floor();
        (at >= 0.0)
            .then_some(at as usize)
            .filter(|at| *at < menu.items.len())
    }

    fn menu_hover(&mut self, position: (f32, f32)) -> bool {
        let Some(at) = self.menu_item_at(position) else {
            return false;
        };
        let Some(menu) = self.menu.as_mut() else {
            return false;
        };
        if menu.active == at {
            return false;
        }
        menu.active = at;
        true
    }

    fn open_menu(&mut self) -> bool {
        let Some((x, y)) = self.mouse.position else {
            return false;
        };
        let selection = self
            .layout
            .as_ref()
            .and_then(|layout| self.nav.selection_range(layout));
        let target = self.block_at_pointer(x, y);
        let stop = target.as_ref().and_then(|src| {
            self.feedback
                .as_ref()
                .map(|feedback| feedback.borrow().classify(src))
        });
        let items = if selection.is_some() && target.is_some() {
            vec![MenuAction::Copy, MenuAction::CommentSelection]
        } else if target.is_none() {
            return false;
        } else {
            match stop {
                Some(StopRef::Reply(_) | StopRef::Comment(_)) => {
                    vec![MenuAction::Edit, MenuAction::Delete]
                }
                Some(StopRef::Field(_)) => vec![MenuAction::Answer],
                Some(StopRef::Box) => return false,
                Some(StopRef::Plain(_)) | None => vec![
                    MenuAction::Copy,
                    MenuAction::CopyMarkdown,
                    MenuAction::Comment,
                    MenuAction::EditBlock,
                ],
            }
        };
        self.mouse.gesture = None;
        self.mouse.last_click = None;
        self.menu = Some(ContextMenu {
            items,
            target,
            selection,
            active: 0,
            origin: (x, y),
        });
        true
    }

    pub(super) fn menu_key(&mut self, input: &KeyInput) -> bool {
        let Some(menu) = self.menu.as_ref() else {
            return false;
        };
        let last = menu.items.len().saturating_sub(1);
        let chord = &input.chord;
        match (chord.key.as_str(), chord.ctrl, chord.alt) {
            ("escape", false, false) => {
                self.menu = None;
                true
            }
            ("up" | "k", false, false) => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.active = menu.active.saturating_sub(1);
                }
                true
            }
            ("down" | "j", false, false) => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.active = (menu.active + 1).min(last);
                }
                true
            }
            ("home", false, false) => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.active = 0;
                }
                true
            }
            ("end", false, false) => {
                if let Some(menu) = self.menu.as_mut() {
                    menu.active = last;
                }
                true
            }
            ("enter" | " ", false, false) => {
                let at = self.menu.as_ref().map_or(0, |menu| menu.active);
                self.choose_menu(at);
                true
            }
            _ => {
                self.menu = None;
                true
            }
        }
    }

    fn choose_menu(&mut self, at: usize) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        let Some(action) = menu.items.get(at).copied() else {
            return;
        };
        match action {
            MenuAction::Copy => self.copy_menu(menu.target, false),
            MenuAction::CopyMarkdown => self.copy_menu(menu.target, true),
            MenuAction::Comment => {
                self.feedback_at(FeedbackAction::OpenComment, menu.target);
            }
            MenuAction::EditBlock => {
                self.feedback_at(FeedbackAction::EditBlock, menu.target);
            }
            MenuAction::Answer => {
                self.feedback_at(FeedbackAction::OpenReply, menu.target);
            }
            MenuAction::Edit => {
                self.feedback_at(FeedbackAction::OpenReply, menu.target);
            }
            MenuAction::Delete => {
                self.feedback_at(FeedbackAction::DeleteComment, menu.target);
            }
            MenuAction::CommentSelection => {
                self.feedback_at(FeedbackAction::OpenComment, menu.selection);
            }
        }
    }

    fn copy_menu(&mut self, src: Option<Range<usize>>, markdown: bool) {
        let now = self.now_ms();
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        let clipboard: &mut dyn Clipboard = if markdown {
            &mut *self.clipboard
        } else {
            &mut *self.mouse_clipboard
        };
        let mut fonts = self.fonts.borrow_mut();
        let mut env = Env {
            doc: &self.doc,
            layout,
            fonts: &mut fonts,
            scroll: &mut self.scroll,
            viewport: self.viewport_height,
        };
        self.nav.copy_at(src, now, &mut env, clipboard);
    }

    fn feedback_at(&mut self, action: FeedbackAction, stop: Option<Range<usize>>) {
        let now = self.now_ms();
        let result = self.actions.feedback(action, stop.as_ref());
        let message = match result {
            ActionResult::Done(message)
            | ActionResult::Nothing(message)
            | ActionResult::Pending(message)
            | ActionResult::Failed(message) => message,
            ActionResult::Unsupported => "not available in this viewer yet".to_owned(),
        };
        self.nav.flash(message, now);
        self.sync_feedback();
    }

    pub(super) fn paint_menu(&mut self, canvas: &mut Canvas, scale: f32) {
        let Some(menu) = self.menu.as_ref() else {
            return;
        };
        let labels = menu.labels();
        let Some(rect) = self.menu_rect() else {
            return;
        };
        let active = menu.active;
        paint::paint_menu(
            canvas,
            &mut self.fonts.borrow_mut(),
            &self.theme,
            scale,
            rect,
            &labels,
            Some(active),
        );
    }

    pub(super) fn keyboard_mode(&mut self) -> bool {
        let switched = self.input_mode != InputMode::Keyboard;
        self.input_mode = InputMode::Keyboard;
        self.mouse.interrupt();
        switched
    }

    fn mouse_blocked(&self) -> bool {
        self.box_open() || self.review_open() || self.nav.in_prompt()
    }

    fn block_under_pointer(&self, x: f32, y: f32) -> Option<Range<usize>> {
        if y < 0.0 || y >= self.viewport_height {
            return None;
        }
        let layout = self.layout.as_ref()?;
        let reach = cursor::band_reach(layout.gutter, self.scale);
        if x < layout.column_x - reach || x >= layout.column_x + layout.column_width + reach {
            return None;
        }
        let y = self.scroll + y;
        fn walk(
            block: &crate::layout::LaidBlock,
            column_x: f32,
            x: f32,
            y: f32,
            found: &mut Option<Range<usize>>,
        ) {
            let rect = block.rect;
            if x >= column_x + rect.x
                && x < column_x + rect.right()
                && y >= rect.y
                && y < rect.bottom()
            {
                *found = Some(block.src.clone());
            }
            for child in block.children() {
                walk(child, column_x, x, y, found);
            }
        }
        let mut found = None;
        for block in &layout.blocks {
            walk(block, layout.column_x, x, y, &mut found);
        }
        found
    }

    fn box_outer(&self) -> Option<Rect> {
        let src = self.feedback.as_ref()?.borrow().box_src()?;
        let layout = self.layout.as_ref()?;
        let stop = cursor::collect_stops(layout)
            .into_iter()
            .find(|stop| stop.src == src)?;
        Some(Rect::new(
            stop.rect.x + layout.column_x,
            stop.rect.y - self.scroll,
            stop.rect.w,
            stop.rect.h,
        ))
    }

    fn box_cell(&mut self, (x, y): (f32, f32), clamp: bool) -> Option<(u16, u16)> {
        let outer = self.box_outer()?;
        let inner = box_inner(outer, self.scale);
        if !clamp && (x < inner.x || x >= inner.right() || y < inner.y || y >= inner.bottom()) {
            return None;
        }
        let x = x.clamp(inner.x, (inner.right() - 0.01).max(inner.x));
        let y = y.clamp(inner.y, (inner.bottom() - 0.01).max(inner.y));
        let theme = scaled_theme(&self.theme, self.scale);
        let (width, height) = cell_size(&mut self.fonts.borrow_mut(), &theme);
        let column = ((x - inner.x) / width).floor().max(0.0) as u16;
        let row = ((y - inner.y) / height).floor().max(0.0) as u16;
        Some((row, column))
    }

    fn box_pointer(&mut self, event: PointerEvent, now_ms: u64) -> bool {
        match event {
            PointerEvent::Cancel => {
                self.mouse.interrupt();
                self.mouse.position = None;
                false
            }
            PointerEvent::Moved { x, y } => {
                self.mouse.position = Some((x, y));
                self.drag_box()
            }
            PointerEvent::Button {
                button: MouseButton::Left,
                state: ElementState::Pressed,
            } => self.press_box(now_ms),
            PointerEvent::Button {
                button: MouseButton::Left,
                state: ElementState::Released,
            } => self.release_box(now_ms),
            PointerEvent::Button { .. } => {
                self.mouse.gesture = None;
                false
            }
            PointerEvent::Wheel { .. }
            | PointerEvent::Scroll { .. }
            | PointerEvent::HWheel { .. }
            | PointerEvent::HScroll { .. } => false,
        }
    }

    fn press_box(&mut self, now_ms: u64) -> bool {
        let Some(position) = self.mouse.position else {
            return false;
        };
        let Some((row, column)) = self.box_cell(position, false) else {
            return false;
        };
        let previous = self.mouse.box_click.take();
        let copied = previous.is_some_and(|click| {
            now_ms.saturating_sub(click.time_ms) <= DOUBLE_CLICK_MS
                && (position.0 - click.position.0).hypot(position.1 - click.position.1)
                    <= DRAG_DISTANCE * self.scale
        });
        let Some(feedback) = self.feedback.clone() else {
            return false;
        };
        if copied {
            self.mouse.gesture = None;
            let changed = feedback
                .borrow_mut()
                .pointer(BoxGesture::SelectWord, row, column);
            self.sync_feedback();
            return changed;
        }
        let changed = feedback
            .borrow_mut()
            .pointer(BoxGesture::Click, row, column);
        self.mouse.gesture = Some(Gesture::BoxSelecting {
            origin: position,
            dragging: false,
        });
        self.sync_feedback();
        changed
    }

    fn drag_box(&mut self) -> bool {
        let Some((origin, dragging)) = self.mouse.gesture.as_ref().and_then(|gesture| {
            if let Gesture::BoxSelecting { origin, dragging } = gesture {
                Some((*origin, *dragging))
            } else {
                None
            }
        }) else {
            return false;
        };
        let Some(position) = self.mouse.position else {
            return false;
        };
        if !dragging
            && (position.0 - origin.0).hypot(position.1 - origin.1) < DRAG_DISTANCE * self.scale
        {
            return false;
        }
        let Some((row, column)) = self.box_cell(position, true) else {
            return false;
        };
        let Some(feedback) = self.feedback.clone() else {
            return false;
        };
        let changed = feedback.borrow_mut().pointer(BoxGesture::Drag, row, column);
        if let Some(Gesture::BoxSelecting { dragging, .. }) = self.mouse.gesture.as_mut() {
            *dragging = true;
        }
        self.sync_feedback();
        changed
    }

    fn release_box(&mut self, now_ms: u64) -> bool {
        let Some(Gesture::BoxSelecting { origin, dragging }) = self.mouse.gesture.take() else {
            return false;
        };
        if !dragging {
            self.mouse.box_click = Some(BoxClick {
                position: origin,
                time_ms: now_ms,
            });
        }
        true
    }

    fn on_divider(&self, x: f32, y: f32) -> bool {
        self.layout
            .as_ref()
            .and_then(|layout| layout.rail.as_ref())
            .is_some_and(|rail| {
                y >= 0.0
                    && y < self.viewport_height
                    && (x - rail.width).abs() <= RESIZE_REACH * self.scale
            })
    }

    fn rail_section(&self, x: f32, y: f32) -> Option<usize> {
        if y >= self.viewport_height {
            return None;
        }
        self.layout.as_ref()?.rail.as_ref()?.section_at(x, y)
    }

    pub(super) fn mouse_cursor(&self) -> CursorIcon {
        if self.input_mode != InputMode::Mouse || self.mouse_blocked() {
            return CursorIcon::Default;
        }
        if matches!(self.mouse.gesture, Some(Gesture::Resizing { .. })) {
            return CursorIcon::ColResize;
        }
        let Some((x, y)) = self.mouse.position else {
            return CursorIcon::Default;
        };
        if self.on_divider(x, y) {
            CursorIcon::ColResize
        } else if self.rail_section(x, y).is_some() {
            CursorIcon::Pointer
        } else {
            CursorIcon::Default
        }
    }

    /// Whether the pointer was last seen over the path bar, above the document.
    pub(super) fn mouse_over_path_bar(&self) -> bool {
        self.mouse.position.is_some_and(|(_, y)| y < 0.0)
    }

    /// The path bar grew by `rows`: the pointer, which has not moved on the
    /// screen, is that much further from the top of the document.
    pub(super) fn path_bar_grew(&mut self, rows: f32) {
        if let Some((_, y)) = self.mouse.position.as_mut() {
            *y -= rows;
        }
    }

    /// Return the last pointer position, in the document area's coordinates.
    pub(super) fn mouse_position(&self) -> Option<(f32, f32)> {
        self.mouse.position
    }

    pub(super) fn pointer_source(&self) -> Option<Range<usize>> {
        let (x, y) = self.mouse.position?;
        self.block_at_pointer(x, y)
    }

    /// Exact hits include the full painted band; nested stops win over their
    /// containers. Hover only changes the input mode, never the block cursor.
    fn block_at_pointer(&self, x: f32, y: f32) -> Option<Range<usize>> {
        if y < 0.0 || y >= self.viewport_height {
            return None;
        }
        let layout = self.layout.as_ref()?;
        let reach = cursor::band_reach(layout.gutter, self.scale);
        if x < layout.column_x - reach || x >= layout.column_x + layout.column_width + reach {
            return None;
        }
        let y = self.scroll + y;
        cursor::collect_stops(layout)
            .into_iter()
            .rev()
            .find(|stop| stop.rect.y <= y && y < stop.rect.bottom())
            .map(|stop| stop.src)
    }

    pub(super) fn pointer_at(&mut self, event: PointerEvent, now_ms: u64) -> bool {
        if event == PointerEvent::Cancel {
            self.mouse.interrupt();
            self.mouse.position = None;
            return self.menu.take().is_some();
        }
        let switched = self.input_mode != InputMode::Mouse;
        self.input_mode = InputMode::Mouse;
        if let PointerEvent::Moved { x, y } = event {
            self.mouse.position = Some((x, y));
        }
        if self.special_yank.is_some() {
            return self.special_yank_pointer(event) || switched;
        }
        if self.menu.is_some() {
            match event {
                PointerEvent::Moved { x, y } => {
                    let changed = self.menu_hover((x, y));
                    return changed || switched;
                }
                PointerEvent::Button {
                    button: MouseButton::Left,
                    state: ElementState::Pressed,
                } => {
                    if let Some(at) = self
                        .mouse
                        .position
                        .and_then(|position| self.menu_item_at(position))
                    {
                        self.choose_menu(at);
                    } else {
                        self.menu = None;
                    }
                    return true;
                }
                PointerEvent::Button {
                    button: MouseButton::Right,
                    state: ElementState::Pressed,
                } => {
                    let opened = self.open_menu();
                    return opened || switched;
                }
                PointerEvent::Button {
                    state: ElementState::Released,
                    ..
                } => return switched,
                _ => return switched,
            }
        }
        if self.box_open() {
            return self.box_pointer(event, now_ms) || switched;
        }
        if self.mouse_blocked() {
            self.mouse.interrupt();
            return switched;
        }
        let changed = match event {
            PointerEvent::Moved { .. } => self.move_mouse(),
            PointerEvent::Wheel { lines } => {
                self.mouse.last_click = None;
                let changed = self.wheel(lines);
                self.move_mouse() || changed
            }
            PointerEvent::Scroll { dy } => {
                self.mouse.last_click = None;
                let changed = self.scroll_by(dy);
                self.move_mouse() || changed
            }
            PointerEvent::HWheel { columns } => {
                self.mouse.last_click = None;
                self.scroll_sideways(columns * self.line_height() * WHEEL_LINES)
            }
            PointerEvent::HScroll { dx } => {
                self.mouse.last_click = None;
                self.scroll_sideways(dx)
            }
            PointerEvent::Button {
                button: MouseButton::Left,
                state: ElementState::Pressed,
            } => self.press_mouse(now_ms),
            PointerEvent::Button {
                button: MouseButton::Left,
                state: ElementState::Released,
            } => {
                let changed = self.move_mouse();
                if let Some(Gesture::Selecting {
                    anchor,
                    origin,
                    dragging: false,
                }) = self.mouse.gesture.take()
                {
                    self.mouse.last_click = Some(Click {
                        src: anchor,
                        position: origin,
                        time_ms: now_ms,
                    });
                }
                changed
            }
            PointerEvent::Button {
                button: MouseButton::Right,
                state: ElementState::Pressed,
            } => self.open_menu(),
            PointerEvent::Button { .. } => {
                self.mouse.last_click = None;
                false
            }
            PointerEvent::Cancel => unreachable!(),
        };
        changed || switched
    }

    fn press_mouse(&mut self, now_ms: u64) -> bool {
        self.mouse.gesture = None;
        let previous = self.mouse.last_click.take();
        let Some((x, y)) = self.mouse.position else {
            return false;
        };
        if self.on_divider(x, y) {
            let rail = self.layout.as_ref().unwrap().rail.as_ref().unwrap();
            self.mouse.gesture = Some(Gesture::Resizing {
                offset: x - rail.width,
            });
            return false;
        }
        if let Some(block) = self.rail_section(x, y) {
            return self
                .with_nav(|nav, env, _| nav.jump_section(env, block))
                .unwrap_or(false);
        }
        if let Some(src) = self.block_under_pointer(x, y) {
            let opens = self.feedback.as_ref().is_some_and(|feedback| {
                matches!(
                    feedback.borrow().classify(&src),
                    StopRef::Reply(_) | StopRef::Comment(_)
                )
            });
            if opens {
                self.feedback_at(FeedbackAction::OpenReply, Some(src));
                return true;
            }
        }
        let Some(src) = self.block_at_pointer(x, y) else {
            return false;
        };
        let copied = previous.is_some_and(|click| {
            click.src == src
                && now_ms.saturating_sub(click.time_ms) <= DOUBLE_CLICK_MS
                && (x - click.position.0).hypot(y - click.position.1) <= DRAG_DISTANCE * self.scale
        });
        let changed = self.nav.focus_source(src.clone(), None);
        if copied {
            self.copy_mouse(now_ms);
            return true;
        }
        self.mouse.gesture = Some(Gesture::Selecting {
            anchor: src,
            origin: (x, y),
            dragging: false,
        });
        changed
    }

    fn copy_mouse(&mut self, now_ms: u64) {
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        let mut fonts = self.fonts.borrow_mut();
        let mut env = Env {
            doc: &self.doc,
            layout,
            fonts: &mut fonts,
            scroll: &mut self.scroll,
            viewport: self.viewport_height,
        };
        self.nav
            .copy_focused(now_ms, &mut env, &mut *self.mouse_clipboard);
    }

    pub(super) fn copy_under_pointer(&mut self, now_ms: u64) -> bool {
        let src = self.pointer_source();
        let Some(layout) = self.layout.as_mut() else {
            return false;
        };
        let mut fonts = self.fonts.borrow_mut();
        let mut env = Env {
            doc: &self.doc,
            layout,
            fonts: &mut fonts,
            scroll: &mut self.scroll,
            viewport: self.viewport_height,
        };
        self.nav
            .copy_at(src, now_ms, &mut env, &mut *self.mouse_clipboard);
        true
    }

    /// Scroll the wide code block or table under the pointer sideways by `dx`
    /// device pixels, positive to reveal what is to the right. Does nothing
    /// when the pointer is not over one: the page itself never moves sideways.
    pub(super) fn scroll_sideways(&mut self, dx: f32) -> bool {
        let Some((x, y)) = self.mouse.position else {
            return false;
        };
        if y < 0.0 || y >= self.viewport_height {
            return false;
        }
        let scroll = self.scroll;
        let Some(layout) = self.layout.as_mut() else {
            return false;
        };
        let (x, y) = (x - layout.column_x, y + scroll);
        layout
            .scroller_at(x, y)
            .is_some_and(|block| block.scroll_by_x(dx))
    }

    pub(super) fn move_mouse(&mut self) -> bool {
        let Some((x, y)) = self.mouse.position else {
            return false;
        };
        let Some(gesture) = self.mouse.gesture.as_mut() else {
            return false;
        };
        match gesture {
            Gesture::BoxSelecting { .. } => false,
            Gesture::Resizing { offset } => {
                let max_width = self.viewport_width / 2.0;
                let width = (x - *offset)
                    .clamp((MIN_RAIL_WIDTH * self.scale).min(max_width), max_width)
                    / self.scale
                    / crate::layout::rail::zoom_of(&self.theme);
                if (self.theme.rail_width - width).abs() < 0.5 {
                    return false;
                }
                // An explicitly resized rail stays visible even if its new
                // width crosses the automatic layout's threshold.
                self.options.rail = RailMode::On;
                self.theme.rail_width = width;
                self.laid_for = None;
                true
            }
            Gesture::Selecting {
                anchor,
                origin,
                dragging,
            } => {
                *dragging |= (x - origin.0).hypot(y - origin.1) >= DRAG_DISTANCE * self.scale;
                if !*dragging {
                    return false;
                }
                self.mouse.last_click = None;
                let Some(layout) = self.layout.as_ref() else {
                    return false;
                };
                let y = self.scroll + y.clamp(0.0, (self.viewport_height - 1.0).max(0.0));
                let stops = cursor::collect_stops(layout);
                let hit = stops
                    .iter()
                    .rev()
                    .find(|stop| stop.rect.y <= y && y < stop.rect.bottom())
                    .or_else(|| {
                        stops.iter().min_by(|a, b| {
                            let distance = |stop: &cursor::Stop| {
                                (stop.rect.y - y).max(y - stop.rect.bottom()).max(0.0)
                            };
                            distance(a).total_cmp(&distance(b))
                        })
                    });
                hit.is_some_and(|stop| {
                    self.nav
                        .focus_source(stop.src.clone(), Some(anchor.clone()))
                })
            }
        }
    }

    pub(super) fn drag_scroll_delta(&self) -> f32 {
        if !matches!(
            self.mouse.gesture,
            Some(Gesture::Selecting { dragging: true, .. })
        ) {
            return 0.0;
        }
        let Some((_, y)) = self.mouse.position else {
            return 0.0;
        };
        let edge = (24.0 * self.scale).min(self.viewport_height / 4.0);
        if y < edge && self.scroll > 0.0 {
            -18.0 * self.scale
        } else if y > self.viewport_height - edge
            && !self
                .layout
                .as_ref()
                .and_then(|layout| layout.max_scroll())
                .is_some_and(|max| self.scroll >= max)
        {
            18.0 * self.scale
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{layout::rail::zoom_of, nav::status::StateName, snapshot::render};

    struct Copies(Rc<RefCell<Vec<String>>>);
    impl Clipboard for Copies {
        fn copy(&mut self, text: &str) -> Result<(), String> {
            self.0.borrow_mut().push(text.into());
            Ok(())
        }
    }

    fn page(source: &str) -> DocPage {
        let mut page = DocPage::from_source(
            source,
            "mouse".into(),
            &Settings::default(),
            Scheme::Dark,
            Rc::new(RefCell::new(Fonts::new())),
        )
        .with_chrome(true);
        paint(&mut page, 1400, 600, 1.0);
        page
    }

    fn paint(page: &mut DocPage, width: u32, height: u32, scale: f32) {
        render(page, width, height, scale).unwrap();
    }

    /// Where the rail's right edge is painted, in device pixels.
    fn rail_edge(page: &DocPage) -> f32 {
        page.layout.as_ref().unwrap().rail.as_ref().unwrap().width
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-3,
            "{actual} is not {expected}"
        );
    }

    fn point(page: &DocPage, block: usize) -> (f32, f32) {
        let layout = page.layout.as_ref().unwrap();
        let rect = layout.blocks[block].rect;
        (layout.column_x + 10.0, rect.y + rect.h / 2.0 - page.scroll)
    }

    fn move_to(page: &mut DocPage, (x, y): (f32, f32), time: u64) -> bool {
        page.pointer_at(PointerEvent::Moved { x, y }, time)
    }

    fn button(page: &mut DocPage, state: ElementState, time: u64) -> bool {
        page.pointer_at(
            PointerEvent::Button {
                button: MouseButton::Left,
                state,
            },
            time,
        )
    }

    fn click(page: &mut DocPage, position: (f32, f32), time: u64) {
        move_to(page, position, time);
        button(page, ElementState::Pressed, time);
        button(page, ElementState::Released, time + 10);
    }

    fn press(page: &mut DocPage, name: &str) {
        page.handle_input(&KeyInput::named(name));
    }

    fn focused(page: &DocPage) -> String {
        let src = page.nav.cursor().src.clone().unwrap();
        page.doc.source[src].trim().to_owned()
    }

    #[test]
    fn clicks_focus_blocks_and_keyboard_navigation_continues_from_them() {
        let mut page = page("one\n\ntwo\n\nthree\n");
        let second = point(&page, 1);
        move_to(&mut page, second, 0);
        assert_eq!(focused(&page), "one");
        assert_eq!(page.input_mode(), InputMode::Mouse);
        click(&mut page, second, 10);
        assert_eq!(focused(&page), "two");
        press(&mut page, "j");
        assert_eq!(page.input_mode(), InputMode::Keyboard);
        assert_eq!(focused(&page), "three");
        move_to(&mut page, second, 30);
        assert_eq!(page.input_mode(), InputMode::Mouse);
        assert_eq!(focused(&page), "three");
    }

    #[test]
    fn should_focus_code_in_a_list_item_when_it_is_clicked() {
        let mut page = page("- one\n\n  ```\n  code\n  ```\n- two\n");
        let (at, x, y) = {
            let layout = page.layout.as_ref().unwrap();
            let code = &cursor::collect_stops(layout)[1];
            assert_eq!(code.kind, cursor::StopKind::Special);
            let rect = code.rect;
            (
                code.src.clone(),
                layout.column_x + rect.x + 5.0,
                rect.y + rect.h / 2.0,
            )
        };
        let y = y - page.scroll;
        click(&mut page, (x, y), 10);
        assert_eq!(page.nav.cursor().src, Some(at));
    }

    #[test]
    fn drags_select_ranges_in_both_directions_and_keyboard_y_copies_them() {
        for (from, to) in [(0, 2), (2, 0)] {
            let mut page = page("one\n\ntwo\n\nthree\n\nfour\n");
            let copied = Rc::new(RefCell::new(Vec::new()));
            page.clipboard = Box::new(Copies(copied.clone()));
            let start = point(&page, from);
            let end = point(&page, to);
            move_to(&mut page, start, 0);
            button(&mut page, ElementState::Pressed, 10);
            move_to(&mut page, end, 20);
            button(&mut page, ElementState::Released, 30);
            assert_eq!(page.nav.state(), StateName::Visual);
            assert_eq!(page.input_mode(), InputMode::Mouse);
            assert!(
                page.nav
                    .bands(page.layout.as_ref().unwrap())
                    .selection
                    .is_some()
            );
            assert!(page.mouse.gesture.is_none());
            assert!(
                copied.borrow().is_empty(),
                "dragging does not copy automatically"
            );
            press(&mut page, "y");
            assert_eq!(*copied.borrow(), vec!["one\n\ntwo\n\nthree\n"]);
            assert_eq!(page.nav.state(), StateName::Page);
            assert_eq!(page.input_mode(), InputMode::Keyboard);
        }
    }

    #[test]
    fn double_click_copies_code_to_the_desktop_clipboard_without_sending_feedback() {
        let mut page = page("one\n\n```rust\nlet n = 1;\n```\n");
        let desktop = Rc::new(RefCell::new(Vec::new()));
        let replies = Rc::new(RefCell::new(Vec::new()));
        page.mouse_clipboard = Box::new(Copies(desktop.clone()));
        page.clipboard = Box::new(Copies(replies.clone()));
        let code = point(&page, 1);
        click(&mut page, code, 0);
        assert!(desktop.borrow().is_empty());
        click(&mut page, code, 100);
        assert_eq!(*desktop.borrow(), vec!["let n = 1;\n"]);
        assert!(replies.borrow().is_empty());
        assert_eq!(page.input_mode(), InputMode::Mouse);
        assert_eq!(page.nav.status_view(110).message, "Yanked code");
        click(&mut page, code, 200);
        assert_eq!(
            desktop.borrow().len(),
            1,
            "a third click does not copy again"
        );
        press(&mut page, "y");
        press(&mut page, "y");
        assert_eq!(*replies.borrow(), vec!["let n = 1;\n"]);
    }

    #[test]
    fn ctrl_c_copies_the_block_under_the_pointer() {
        let mut page = page("one\n\ntwo\n\nthree\n");
        let copied = Rc::new(RefCell::new(Vec::new()));
        page.mouse_clipboard = Box::new(Copies(copied.clone()));
        let second = point(&page, 1);
        move_to(&mut page, second, 0);
        press(&mut page, "ctrl+c");
        assert_eq!(*copied.borrow(), vec!["two\n"]);
        assert_eq!(focused(&page), "one", "copying does not move focus");
        assert_eq!(page.nav.status_view(10).message, "Yanked 1 block");
    }

    #[test]
    fn ctrl_c_copies_the_focused_block_when_the_pointer_is_over_none() {
        let mut page = page("one\n\ntwo\n\nthree\n");
        let copied = Rc::new(RefCell::new(Vec::new()));
        page.mouse_clipboard = Box::new(Copies(copied.clone()));
        press(&mut page, "j");
        let status = (point(&page, 0).0, page.viewport_height + 1.0);
        move_to(&mut page, status, 0);
        assert!(page.pointer_source().is_none());
        press(&mut page, "ctrl+c");
        assert_eq!(*copied.borrow(), vec!["two\n"]);
    }

    #[test]
    fn ctrl_c_copies_the_selection_when_one_is_dragged() {
        let mut page = page("one\n\ntwo\n\nthree\n\nfour\n");
        let copied = Rc::new(RefCell::new(Vec::new()));
        page.mouse_clipboard = Box::new(Copies(copied.clone()));
        let start = point(&page, 0);
        let end = point(&page, 2);
        move_to(&mut page, start, 0);
        button(&mut page, ElementState::Pressed, 10);
        move_to(&mut page, end, 20);
        button(&mut page, ElementState::Released, 30);
        press(&mut page, "ctrl+c");
        assert_eq!(*copied.borrow(), vec!["one\n\ntwo\n\nthree\n"]);
        assert_eq!(page.nav.state(), StateName::Page);
    }

    #[test]
    fn slow_clicks_and_clicks_on_different_blocks_do_not_copy() {
        let mut page = page("one\n\ntwo\n");
        let copied = Rc::new(RefCell::new(Vec::new()));
        page.mouse_clipboard = Box::new(Copies(copied.clone()));
        let first = point(&page, 0);
        let second = point(&page, 1);
        click(&mut page, first, 0);
        click(&mut page, first, 1000);
        click(&mut page, second, 1100);
        assert!(copied.borrow().is_empty());
    }

    #[test]
    fn right_clicks_and_status_bar_clicks_do_not_retarget_the_block_cursor() {
        let mut page = page("one\n\ntwo\n");
        let second = point(&page, 1);
        move_to(&mut page, second, 0);
        page.pointer_at(
            PointerEvent::Button {
                button: MouseButton::Right,
                state: ElementState::Pressed,
            },
            10,
        );
        assert_eq!(focused(&page), "one");
        let status = (second.0, page.viewport_height + 1.0);
        click(&mut page, status, 100);
        assert_eq!(focused(&page), "one");
    }

    #[test]
    fn keyboard_input_interrupts_dragging_and_clears_the_double_click_history() {
        let mut page = page("one\n\ntwo\n\nthree\n");
        let copied = Rc::new(RefCell::new(Vec::new()));
        page.mouse_clipboard = Box::new(Copies(copied.clone()));
        let first = point(&page, 0);
        let second = point(&page, 1);
        click(&mut page, first, 0);
        press(&mut page, "escape");
        click(&mut page, first, 100);
        assert!(copied.borrow().is_empty());
        button(&mut page, ElementState::Pressed, 200);
        press(&mut page, "j");
        move_to(&mut page, first, 210);
        assert_eq!(focused(&page), "two");
        assert_eq!(page.nav.state(), StateName::Page);
        move_to(&mut page, second, 220);
        assert_eq!(focused(&page), "two");
    }

    #[test]
    fn clicking_cancels_an_incomplete_keyboard_yank() {
        let mut page = page("one\n\ntwo\n");
        let copied = Rc::new(RefCell::new(Vec::new()));
        page.clipboard = Box::new(Copies(copied.clone()));
        press(&mut page, "y");
        let second = point(&page, 1);
        click(&mut page, second, 0);
        press(&mut page, "y");
        assert!(copied.borrow().is_empty());
        press(&mut page, "y");
        assert_eq!(*copied.borrow(), vec!["two\n"]);
    }

    #[test]
    fn prompts_and_help_keep_mouse_actions_out_of_the_document() {
        for prompt in [&[":"][..], &[":", "h", "enter"], &["/"]] {
            let mut page = page("one\n\ntwo\n");
            let second = point(&page, 1);
            for key in prompt {
                press(&mut page, key);
            }
            let state = page.nav.state();
            click(&mut page, second, 0);
            click(&mut page, second, 100);
            assert_eq!(focused(&page), "one");
            assert_eq!(page.nav.state(), state);
            assert_eq!(page.input_mode(), InputMode::Mouse);
            assert!(page.mouse.gesture.is_none());
            press(&mut page, "escape");
            assert_eq!(page.input_mode(), InputMode::Keyboard);
        }
    }

    fn sections(count: usize) -> String {
        (0..count)
            .map(|n| format!("## Section {n}\n\n{}", "body\n\n".repeat(30)))
            .collect()
    }

    #[test]
    fn sidebar_clicks_jump_to_lazy_sections_and_focus_their_headings() {
        let mut page = page(&sections(10));
        let rail = page.layout.as_ref().unwrap().rail.as_ref().unwrap();
        let entry = &rail.entries[5];
        let block = entry.block_index.unwrap();
        let position = (20.0, entry.top + entry.height / 2.0);
        assert!(
            page.layout.as_ref().unwrap().blocks.len() <= block,
            "target starts outside the layout"
        );
        click(&mut page, position, 0);
        assert_eq!(focused(&page), "## Section 5");
        let expected = page.layout.as_ref().unwrap().blocks[block].rect.y - 24.0;
        assert!((page.scroll - expected).abs() < 0.5);
        paint(&mut page, 1400, 600, 1.0);
        assert_eq!(page.input_mode(), InputMode::Mouse);
        assert_eq!(
            page.layout
                .as_ref()
                .unwrap()
                .rail_spy(page.scroll, page.viewport_height),
            Some(5)
        );
        press(&mut page, "j");
        assert_eq!(focused(&page), "body");
    }

    #[test]
    fn sidebar_hit_testing_uses_the_offset_of_the_painted_long_outline() {
        let mut page = page(&sections(40));
        press(&mut page, "G");
        paint(&mut page, 1400, 600, 1.0);
        let rail = page.layout.as_ref().unwrap().rail.as_ref().unwrap();
        let last = rail.entries.last().unwrap();
        let visible = page.viewport_height;
        let offset = (last.top + last.height - visible).max(0.0);
        let entry = &rail.entries[37];
        let position = (20.0, entry.top - offset + entry.height / 2.0);
        assert!(position.1 > 0.0 && position.1 < page.viewport_height);
        move_to(&mut page, position, 0);
        assert_eq!(page.cursor_icon(), CursorIcon::Pointer);
        click(&mut page, position, 10);
        assert_eq!(focused(&page), "## Section 37");
    }

    #[test]
    fn sidebar_resizing_scales_clamps_and_stays_visible_past_the_auto_threshold() {
        for scale in [1.0, 2.0] {
            let mut page = page(&sections(3));
            let width = 1400;
            let height = 600;
            paint(&mut page, width, height, scale);
            let initial_focus = page.nav.cursor().src.clone();
            let zoom = zoom_of(&page.theme);
            let edge = rail_edge(&page);
            assert_close(edge, page.theme.rail_width * zoom * scale);
            move_to(&mut page, (edge + 3.0 * scale, 200.0 * scale), 0);
            assert_eq!(page.cursor_icon(), CursorIcon::ColResize);
            button(&mut page, ElementState::Pressed, 10);
            let dragged = edge + 200.0 * scale;
            move_to(&mut page, (dragged + 3.0 * scale, 200.0 * scale), 20);
            paint(&mut page, width, height, scale);
            assert_close(rail_edge(&page), dragged);
            assert_close(page.theme.rail_width, dragged / scale / zoom);
            assert_eq!(page.options.rail, RailMode::On);
            assert_eq!(page.nav.cursor().src, initial_focus);
            move_to(&mut page, (-100.0, 200.0 * scale), 30);
            assert_close(page.theme.rail_width * zoom, MIN_RAIL_WIDTH);
            let widest = width as f32 / 2.0 / zoom;
            move_to(&mut page, (5000.0, 200.0 * scale), 40);
            assert_close(page.theme.rail_width, widest);
            button(&mut page, ElementState::Released, 50);
            move_to(&mut page, (300.0, 200.0 * scale), 60);
            assert_eq!(page.theme.rail_width, widest, "release stops resizing");
        }
    }

    #[test]
    fn resizing_preserves_the_viewport_anchor_and_keyboard_input_stops_the_resize() {
        let mut page = page(&sections(3));
        page.scroll_by(700.0);
        paint(&mut page, 1400, 600, 1.0);
        let layout = page.layout.as_ref().unwrap();
        let block = layout.block_at(page.scroll).unwrap();
        let offset = page.scroll - layout.blocks[block].rect.y;
        let focus = page.nav.cursor().src.clone();
        let edge = rail_edge(&page);
        move_to(&mut page, (edge, 200.0), 0);
        button(&mut page, ElementState::Pressed, 10);
        move_to(&mut page, (edge + 100.0, 200.0), 20);
        paint(&mut page, 1400, 600, 1.0);
        let layout = page.layout.as_ref().unwrap();
        assert!((page.scroll - layout.blocks[block].rect.y - offset).abs() < 0.5);
        assert_eq!(page.nav.cursor().src, focus);
        press(&mut page, "escape");
        let resized = (edge + 100.0) / zoom_of(&page.theme);
        move_to(&mut page, (edge + 280.0, 200.0), 30);
        assert_close(page.theme.rail_width, resized);
        assert_eq!(page.input_mode(), InputMode::Mouse);
        assert!(page.mouse.gesture.is_none());
    }

    #[test]
    fn unbound_keys_and_ime_commits_switch_back_to_keyboard_mode() {
        let mut page = page("one\n");
        move_to(&mut page, (0.0, 0.0), 0);
        assert!(
            page.handle_input(&KeyInput::named("f12")),
            "mode change needs a repaint"
        );
        assert_eq!(page.input_mode(), InputMode::Keyboard);
        move_to(&mut page, (0.0, 0.0), 10);
        assert!(page.ime(&Ime::Commit("a".into())));
        assert_eq!(page.input_mode(), InputMode::Keyboard);
    }

    #[test]
    fn clipboard_errors_are_reported_on_the_page() {
        let mut page = page("one\n");
        let first = point(&page, 0);
        click(&mut page, first, 0);
        click(&mut page, first, 100);
        assert!(
            page.nav
                .status_view(110)
                .message
                .starts_with("Yank failed:")
        );
        assert_eq!(focused(&page), "one");
    }

    #[test]
    fn dragging_near_an_edge_scrolls_and_stops_when_the_gesture_ends() {
        let mut page = page(&"paragraph\n\n".repeat(200));
        let start = point(&page, 0);
        move_to(&mut page, start, 0);
        button(&mut page, ElementState::Pressed, 10);
        let bottom = (start.0, page.viewport_height - 2.0);
        move_to(&mut page, bottom, 20);
        assert!(page.wants_ticks());
        page.tick();
        assert!(page.scroll > 0.0);
        assert_eq!(page.nav.state(), StateName::Visual);
        button(&mut page, ElementState::Released, 30);
        assert!(!page.wants_ticks());
        let scroll = page.scroll;
        page.tick();
        assert_eq!(page.scroll, scroll);
    }

    #[test]
    fn leaving_the_window_cancels_gestures_and_document_reload_cancels_click_history() {
        let mut page = page("one\n\ntwo\n");
        let first = point(&page, 0);
        let second = point(&page, 1);
        move_to(&mut page, first, 0);
        button(&mut page, ElementState::Pressed, 10);
        page.pointer(PointerEvent::Cancel);
        move_to(&mut page, second, 20);
        assert_eq!(focused(&page), "one");
        assert_eq!(page.nav.state(), StateName::Page);
        click(&mut page, first, 30);
        assert!(page.mouse.last_click.is_some());
        page.replace_source("new\n");
        assert!(page.mouse.last_click.is_none());
        assert!(page.mouse.gesture.is_none());
    }

    fn right_click(page: &mut DocPage, position: (f32, f32), time: u64) {
        move_to(page, position, time);
        page.pointer_at(
            PointerEvent::Button {
                button: MouseButton::Right,
                state: ElementState::Pressed,
            },
            time + 1,
        );
    }

    fn menu_labels(page: &DocPage) -> Vec<&'static str> {
        page.menu.as_ref().unwrap().labels()
    }

    fn click_menu(page: &mut DocPage, at: usize, time: u64) {
        let rect = page.menu_rect().unwrap();
        let scale = page.scale;
        let size = (page.theme.font_size * 0.85 * scale).max(11.0 * scale);
        let row = (size * 1.9).max(24.0 * scale);
        let position = (
            rect.x + 8.0 * scale,
            rect.y + 6.0 * scale + (at as f32 + 0.5) * row,
        );
        click(page, position, time);
    }

    type RecordedActions = Rc<RefCell<Vec<(FeedbackAction, Option<Range<usize>>)>>>;

    #[derive(Default)]
    struct Recorded(RecordedActions);

    impl PageActions for Recorded {
        fn feedback(
            &mut self,
            action: FeedbackAction,
            stop: Option<&Range<usize>>,
        ) -> ActionResult {
            self.0.borrow_mut().push((action, stop.cloned()));
            ActionResult::Done("ok".into())
        }
    }

    #[test]
    fn block_menu_copies_like_ctrl_c_and_y_and_closes_on_escape() {
        let mut page = page("one\n\ntwo\n");
        let desktop = Rc::new(RefCell::new(Vec::new()));
        let markdown = Rc::new(RefCell::new(Vec::new()));
        page.mouse_clipboard = Box::new(Copies(desktop.clone()));
        page.clipboard = Box::new(Copies(markdown.clone()));
        let second = point(&page, 1);
        right_click(&mut page, second, 0);
        assert_eq!(
            menu_labels(&page),
            vec!["Copy", "Copy as Markdown", "Comment", "Edit block"]
        );
        click_menu(&mut page, 0, 10);
        assert_eq!(*desktop.borrow(), vec!["two\n"]);
        assert!(markdown.borrow().is_empty());

        right_click(&mut page, second, 20);
        press(&mut page, "j");
        press(&mut page, "enter");
        assert_eq!(*markdown.borrow(), vec!["two\n"]);

        right_click(&mut page, second, 30);
        press(&mut page, "escape");
        assert!(page.menu.is_none());
        assert_eq!(focused(&page), "one");
    }

    #[test]
    fn block_menu_comment_and_edit_block_run_the_same_actions_as_c_and_e() {
        for (item, key, expected) in [
            (2, "c", FeedbackAction::OpenComment),
            (3, "e", FeedbackAction::EditBlock),
        ] {
            let log = Rc::new(RefCell::new(Vec::new()));
            let mut page = page("one\n\ntwo\n").with_actions(Box::new(Recorded(log.clone())));
            paint(&mut page, 1400, 600, 1.0);
            let second = point(&page, 1);
            let target = page.doc.blocks[1].src.clone();
            right_click(&mut page, second, 0);
            click_menu(&mut page, item, 10);
            assert_eq!(
                *log.borrow(),
                vec![(expected, Some(target.clone()))],
                "{key}"
            );
            log.borrow_mut().clear();
            click(&mut page, second, 20);
            press(&mut page, key);
            assert_eq!(*log.borrow(), vec![(expected, Some(target))], "{key}");
        }
    }

    #[test]
    fn selection_menu_copies_and_comments_on_the_whole_selection() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut page = page("one\n\ntwo\n\nthree\n").with_actions(Box::new(Recorded(log.clone())));
        paint(&mut page, 1400, 600, 1.0);
        let copied = Rc::new(RefCell::new(Vec::new()));
        page.mouse_clipboard = Box::new(Copies(copied.clone()));
        press(&mut page, "v");
        press(&mut page, "j");
        let second = point(&page, 1);
        right_click(&mut page, second, 0);
        assert_eq!(menu_labels(&page), vec!["Copy", "Comment on selection"]);
        click_menu(&mut page, 0, 10);
        assert_eq!(*copied.borrow(), vec!["one\n\ntwo\n"]);
        assert_eq!(page.nav.state(), StateName::Page);

        press(&mut page, "g");
        press(&mut page, "g");
        press(&mut page, "v");
        press(&mut page, "j");
        right_click(&mut page, second, 20);
        press(&mut page, "j");
        press(&mut page, "enter");
        let expected = page.doc.blocks[0].src.start..page.doc.blocks[1].src.end;
        assert_eq!(
            *log.borrow(),
            vec![(FeedbackAction::OpenComment, Some(expected))]
        );
    }

    #[test]
    fn menu_arrows_cycle_items_and_a_click_outside_closes_it() {
        let mut page = page("one\n\ntwo\n");
        let first = point(&page, 0);
        right_click(&mut page, first, 0);
        press(&mut page, "j");
        press(&mut page, "j");
        press(&mut page, "k");
        assert_eq!(page.menu.as_ref().unwrap().active, 1);
        press(&mut page, "end");
        assert_eq!(page.menu.as_ref().unwrap().active, 3);
        press(&mut page, "home");
        assert_eq!(page.menu.as_ref().unwrap().active, 0);
        let outside = (page.viewport_width - 1.0, page.viewport_height - 1.0);
        click(&mut page, outside, 20);
        assert!(page.menu.is_none());
    }

    #[test]
    fn question_and_annotation_menus_offer_answer_or_edit_and_delete() {
        use crate::nav::FeedbackAction::*;
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut page = page("one\n\ntwo\n").with_actions(Box::new(Recorded(log.clone())));
        paint(&mut page, 1400, 600, 1.0);
        let target = page.doc.blocks[1].src.clone();
        let second = point(&page, 1);
        for (items, action) in [
            (vec![MenuAction::Answer], OpenReply),
            (vec![MenuAction::Edit, MenuAction::Delete], OpenReply),
        ] {
            page.menu = Some(ContextMenu {
                items,
                target: Some(target.clone()),
                selection: None,
                active: 0,
                origin: second,
            });
            press(&mut page, "enter");
            assert_eq!(*log.borrow(), vec![(action, Some(target.clone()))]);
            log.borrow_mut().clear();
        }
        page.menu = Some(ContextMenu {
            items: vec![MenuAction::Edit, MenuAction::Delete],
            target: Some(target.clone()),
            selection: None,
            active: 1,
            origin: second,
        });
        press(&mut page, "enter");
        assert_eq!(
            *log.borrow(),
            vec![(DeleteComment, Some(target))],
            "delete is the x action"
        );
    }
}
