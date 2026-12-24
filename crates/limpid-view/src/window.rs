//! Window lifecycle: one winit window and one softbuffer surface per page,
//! redraw coalescing, scale and resize handling.

use crate::{
    buffers::{AppRequest, BufferId, Buffers},
    nav::{
        Position,
        command::{BufferCommand, ListKind},
    },
    paint::Canvas,
    picker::FixedList,
};
use limpid_core::{
    paths::Paths,
    transport::{Handoff, Pick, Scheme},
};
use softbuffer::{Context, Surface};
use std::{
    collections::HashMap,
    num::NonZeroU32,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, OwnedDisplayHandle},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, Fullscreen, Window, WindowId},
};

/// Set the Wayland app id and X11 class, which compositor rules match on.
/// Other platforms have no such name.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn with_class(
    attributes: winit::window::WindowAttributes,
    class: &str,
) -> winit::window::WindowAttributes {
    use winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
    let attributes = WindowAttributesExtWayland::with_name(attributes, class, class);
    WindowAttributesExtX11::with_name(attributes, class, class)
}

#[cfg(not(all(unix, not(target_vendor = "apple"))))]
fn with_class(
    attributes: winit::window::WindowAttributes,
    _class: &str,
) -> winit::window::WindowAttributes {
    attributes
}

/// The title bar and taskbar icon, from the program's own resources
/// (build.rs). Elsewhere the icon belongs to the app, not to a window.
#[cfg(windows)]
fn with_icon(
    attributes: winit::window::WindowAttributes,
    event_loop: &ActiveEventLoop,
) -> winit::window::WindowAttributes {
    use winit::{
        dpi::PhysicalSize,
        platform::windows::{IconExtWindows, WindowAttributesExtWindows},
        window::Icon,
    };
    let scale = event_loop
        .primary_monitor()
        .map_or(1.0, |monitor| monitor.scale_factor());
    // A program without the resource, as in tests, has the system's icon.
    let icon = |points: f64| {
        let side = (points * scale).round() as u32;
        Icon::from_resource(1, Some(PhysicalSize::new(side, side))).ok()
    };
    attributes
        .with_window_icon(icon(16.0))
        .with_taskbar_icon(icon(32.0))
}

#[cfg(not(windows))]
fn with_icon(
    attributes: winit::window::WindowAttributes,
    _event_loop: &ActiveEventLoop,
) -> winit::window::WindowAttributes {
    attributes
}

/// Give a viewer started outside `Limpid.app`, such as a development build,
/// the icon in the Dock and the app switcher. Inside it, macOS has read the
/// icon from the bundle.
#[cfg(target_os = "macos")]
fn set_dock_icon() {
    use objc2::ClassType;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{MainThreadMarker, NSBundle, NSData};
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: plain AppKit calls with valid arguments, on the main thread.
    unsafe {
        if NSBundle::mainBundle().bundleIdentifier().is_some() {
            return;
        }
        let data = NSData::with_bytes(&crate::app_icon::macos_png(512));
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
            NSApplication::sharedApplication(main_thread).setApplicationIconImage(Some(&image));
        }
    }
}

/// What a window shows.
pub trait Page {
    fn title(&self) -> String;
    /// Paint the whole viewport. `canvas` is in device pixels.
    fn paint(&mut self, canvas: &mut Canvas, scale: f32);
    /// Handle a key event. Returns true when the page changed and needs a
    /// repaint.
    fn key(&mut self, event: &KeyEvent) -> bool;
    fn modifiers_changed(&mut self, _modifiers: ModifiersState) {}
    /// The mouse moved, clicked or scrolled. Returns whether the page changed.
    fn pointer(&mut self, _event: PointerEvent) -> bool {
        false
    }
    fn cursor_icon(&self) -> CursorIcon {
        CursorIcon::Default
    }
    /// An input-method event (committed text, uncommitted preedit text, or
    /// the method turning on or off). Returns whether the page changed.
    fn ime(&mut self, _event: &Ime) -> bool {
        false
    }
    /// The window lost focus; write any open draft.
    fn focus_lost(&mut self) {}
    // The window was asked to close; save and send what is left first.
    fn close_requested(&mut self) {}
    /// `:wq` closed the page: save and send, even where a plain close would
    /// keep the feedback on disk (after a send that failed).
    fn write_and_close_requested(&mut self) {
        self.close_requested();
    }
    /// Whether the page asked for its window to close.
    fn closing(&self) -> bool {
        false
    }
    /// Whether the page needs [`Page::tick`] calls (an embedded editor is
    /// running); the event loop then wakes up every [`TICK_INTERVAL`].
    fn wants_ticks(&self) -> bool {
        false
    }
    /// Called while [`Page::wants_ticks`] is true. Returns true when the page
    /// changed and needs a repaint.
    fn tick(&mut self) -> bool {
        false
    }
    /// How long the loop may sleep before the next [`Page::tick`] while
    /// [`Page::wants_ticks`] is true. A page that only polls slowly should
    /// say so, so an idle window does not wake sixty times a second.
    fn tick_period(&self) -> Duration {
        TICK_INTERVAL
    }
    /// What the page asks of its window: a page to open as a buffer, a
    /// buffer command, a row chosen from a list. The window asks after each
    /// event and tick.
    fn take_requests(&mut self) -> Vec<WindowRequest> {
        Vec::new()
    }
    /// A message from the window for the status line, as when a buffer
    /// command is refused or a page could not be opened.
    fn show_message(&mut self, _message: String) {}
    /// The last message the page showed, taken when its buffer closes so the
    /// buffer shown next can carry it.
    fn take_message(&mut self) -> Option<String> {
        None
    }
    /// Draw `list` over the page; a chosen row comes back as
    /// [`WindowRequest::Chose`].
    fn show_list(&mut self, _kind: ListKind, _list: FixedList) {}
    /// Whether the page has unsaved working changes (vim's modified flag).
    fn modified(&self) -> bool {
        false
    }
    /// The file the page shows, which names its buffer.
    fn buffer_path(&self) -> Option<PathBuf> {
        None
    }
    /// The title and project shown for the buffer in `:ls`.
    fn buffer_label(&self) -> (String, Option<String>) {
        (self.title(), None)
    }
    /// The page was hidden and is now shown: look at its file again now.
    fn became_visible(&mut self) {}
    /// `:bd!` and `:q!`: drop unsaved working changes. Saved feedback stays,
    /// and is still sent when the page closes.
    fn discard_unsaved(&mut self) {}
    /// `:wa`: save the page's unsaved changes locally. Never sends.
    fn write(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Where the cursor was before each jump since the last call, for the
    /// window's jumplist.
    fn take_jumps(&mut self) -> Vec<Position> {
        Vec::new()
    }
    /// Where the cursor is now.
    fn position(&self) -> Option<Position> {
        None
    }
    /// Put the cursor back at `position` (`ctrl+o`, `ctrl+i`).
    fn restore(&mut self, _position: Position) {}
    /// The window's argument list entry and length, for the status bar.
    fn set_arg_position(&mut self, _position: Option<(usize, usize)>) {}
    /// The window's working directory, which `:e`, `:open` and `:!` work
    /// in; `:cd` changes it for every page of the window.
    fn set_working_dir(&mut self, _dir: &Path) {}
    /// Whether the bar along the top that names the page's file shows. The
    /// window tells every page, so that it stays as it is across buffers.
    fn set_path_bar(&mut self, _shown: bool) {}
    /// Whether this page is fleeting: shown to be read and gone soon, so
    /// that `q` and Esc close its buffer rather than the window.
    fn set_fleeting(&mut self, _fleeting: bool) {}
    /// Whether this is the empty page of a window opened with no document,
    /// which counts as no buffer and gives way to the first page opened.
    fn is_placeholder(&self) -> bool {
        false
    }
}

/// What a page asks of the window it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowRequest {
    /// Show this page, as a new buffer or the one that already has it.
    Open(Handoff),
    /// Show this page as a fleeting buffer: a message or output to read,
    /// which `q` and Esc close without closing the window.
    Fleeting(Handoff),
    Command(BufferCommand),
    /// A row was chosen from the list the window drew with [`Page::show_list`].
    Chose(ListKind, usize),
}

/// A pointer event, in device pixels from the top-left of the canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerEvent {
    /// The pointer moved to `(x, y)`.
    Moved { x: f32, y: f32 },
    /// A wheel turn of `lines`, positive for a scroll down.
    Wheel { lines: f32 },
    /// A trackpad scroll of `dy` device pixels, positive for a scroll down.
    Scroll { dy: f32 },
    /// A sideways wheel turn of `columns`, positive to reveal what is to the
    /// right.
    HWheel { columns: f32 },
    /// A sideways trackpad scroll of `dx` device pixels, positive to reveal
    /// what is to the right.
    HScroll { dx: f32 },
    /// A button was pressed or released.
    Button {
        button: MouseButton,
        state: ElementState,
    },
    /// The pointer left the window or the window lost focus.
    Cancel,
}

impl PointerEvent {
    /// The event for a scroll `delta`, locked to its dominant axis so that a
    /// slightly slanted trackpad swipe does not move the other way. With
    /// `shift` held, a vertical turn scrolls sideways.
    fn from_scroll(delta: MouseScrollDelta, shift: bool) -> Self {
        // Winit deltas describe content motion (positive moves content down
        // or right), while pages use viewport motion (positive reveals content
        // below or to the right).
        let (x, y) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (-x, -y),
            MouseScrollDelta::PixelDelta(position) => (-position.x as f32, -position.y as f32),
        };
        let (sideways, down) = if shift {
            (if y.abs() >= x.abs() { y } else { x }, 0.0)
        } else {
            (x, y)
        };
        if sideways.abs() <= down.abs() || sideways == 0.0 {
            return match delta {
                MouseScrollDelta::LineDelta(..) => Self::Wheel { lines: y },
                MouseScrollDelta::PixelDelta(_) => Self::Scroll { dy: y },
            };
        }
        match delta {
            MouseScrollDelta::LineDelta(..) => Self::HWheel { columns: sideways },
            MouseScrollDelta::PixelDelta(_) => Self::HScroll { dx: sideways },
        }
    }
}

/// How often a page that wants ticks is woken.
pub const TICK_INTERVAL: Duration = Duration::from_millis(16);

pub type PageFactory = Box<dyn FnMut(&Handoff) -> Result<Box<dyn Page>, String>>;

/// Makes the empty page a window opened with no document shows: the picker
/// searching `dir`, listing what the request asks for.
pub type EmptyFactory = Box<dyn FnMut(&Path, &Pick) -> Box<dyn Page>>;

/// Makes the turn picker `limpid --turns INDEX` opens: called with the
/// window's working directory and the path of a turn index that has already
/// loaded once.
pub type TurnPickerFactory = Box<dyn FnMut(&Path, PathBuf) -> Result<Box<dyn Page>, String>>;

/// The viewer's own working directory, for a window whose launcher did not
/// say where it ran.
fn own_working_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

/// Sent to the event loop from the socket thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserEvent {
    Open(Handoff),
    /// `limpid` with no target, or `limpid DIR`: a window with the picker
    /// over an empty page.
    Pick(Pick),
    CloseAll,
    // SIGINT or SIGTERM: close every window as if its close button was used.
    Terminate,
    /// A worker thread has a result for a page. Handling the event is enough:
    /// the loop then ticks every page that asks for it.
    Wake,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowConfig {
    /// Wayland app id and X11 class; compositor rules match on it.
    pub class: String,
    /// Initial inner size in logical pixels.
    pub width: f64,
    pub height: f64,
    /// The scheme of pages a window opens by path (`:next`, `:argadd`).
    pub scheme: Scheme,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            class: "limpid".into(),
            width: 1000.0,
            height: 800.0,
            scheme: Scheme::Dark,
        }
    }
}

struct OpenWindow {
    window: Rc<Window>,
    surface: Surface<OwnedDisplayHandle, Rc<Window>>,
    /// The pages this window has open; only the current one is shown.
    buffers: Buffers,
    redraw_queued: bool,
    /// The title last given to the window.
    title: String,
    /// The modifiers held; shift turns the wheel sideways.
    modifiers: ModifiersState,
}

/// `F11` alone belongs to the window, whatever page, prompt or editor has the
/// keyboard. With a modifier it is left to the page.
fn is_fullscreen_key(key: &Key, modifiers: ModifiersState) -> bool {
    modifiers.is_empty() && *key == Key::Named(NamedKey::F11)
}

impl OpenWindow {
    /// Fill the screen, or go back. The window's own state decides, so a
    /// change the compositor made counts.
    fn toggle_fullscreen(&self) {
        let target = match self.window.fullscreen() {
            Some(_) => None,
            None => Some(Fullscreen::Borderless(None)),
        };
        self.window.set_fullscreen(target);
    }

    fn page(&mut self) -> &mut dyn Page {
        self.buffers.current_mut()
    }

    /// Carry out what the pages asked of the window (open a buffer, switch,
    /// list), then drop the buffers whose pages closed. Returns whether the
    /// window has no buffers left and must close.
    fn settle(&mut self, factory: &mut PageFactory) -> bool {
        let shown = self.buffers.current_id();
        let mut changed = self.buffers.drain_requests(factory);
        let reaped = self.buffers.reap();
        if self.buffers.is_empty() {
            return true;
        }
        changed |= reaped || self.buffers.current_id() != shown;
        if changed {
            self.sync_title();
            self.request_redraw();
        }
        false
    }

    fn request_redraw(&mut self) {
        if self.redraw_queued {
            return;
        }
        self.redraw_queued = true;
        self.window.request_redraw();
    }

    /// Give the window the page's title if it changed (a document's heading
    /// arrives after its window opened).
    fn sync_title(&mut self) {
        let title = self.buffers.current().title();
        if title == self.title {
            return;
        }
        self.window.set_title(&title);
        self.title = title;
    }

    fn redraw(&mut self) {
        self.redraw_queued = false;
        let size = self.window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };
        if let Err(error) = self.surface.resize(width, height) {
            eprintln!("limpid-view: could not resize the surface: {error}");
            return;
        }
        let mut buffer = match self.surface.buffer_mut() {
            Ok(buffer) => buffer,
            Err(error) => {
                eprintln!("limpid-view: could not map the surface: {error}");
                return;
            }
        };
        let mut canvas = Canvas::new(&mut buffer, width.get(), height.get());
        let scale = self.window.scale_factor() as f32;
        let page = self.buffers.current_mut();
        page.paint(&mut canvas, scale);
        self.window.set_cursor(page.cursor_icon());
        if let Err(error) = buffer.present() {
            eprintln!("limpid-view: could not present: {error}");
        }
    }
}

pub struct App {
    factory: PageFactory,
    config: WindowConfig,
    windows: HashMap<WindowId, OpenWindow>,
    context: Option<Context<OwnedDisplayHandle>>,
    ever_opened: bool,
    exit_on_failed_open: bool,
    initial_page: Option<Box<dyn Page>>,
    empty: Option<EmptyFactory>,
    turn_picker: Option<TurnPickerFactory>,
    events: Option<crate::events::Lifecycle<WindowId>>,
}

impl App {
    /// With `exit_on_failed_open`, a request that cannot be opened ends the
    /// process when no window exists (used when there is no socket to wait on).
    pub fn new(factory: PageFactory, config: WindowConfig, exit_on_failed_open: bool) -> Self {
        Self {
            factory,
            config,
            windows: HashMap::new(),
            context: None,
            ever_opened: false,
            exit_on_failed_open,
            initial_page: None,
            empty: None,
            turn_picker: None,
            events: None,
        }
    }
    pub fn with_events(mut self, emitter: Option<crate::events::Emitter>) -> Self {
        self.events = emitter.map(crate::events::Lifecycle::new);
        self
    }

    // Send close for windows that are gone and show for windows whose buffer changed.
    fn sync_events(&mut self) {
        let Some(events) = &mut self.events else {
            return;
        };
        let windows = &self.windows;
        events.retain(|id| windows.contains_key(id));
        for (id, open) in windows {
            let page = open.buffers.current();
            events.show(*id, open.buffers.current_id(), page.buffer_path(), || {
                page.title()
            });
        }
    }

    /// What [`UserEvent::Pick`] opens.
    pub fn with_empty_page(mut self, empty: EmptyFactory) -> Self {
        self.empty = Some(empty);
        self
    }

    /// What [`UserEvent::Pick`] opens when it names a turn index.
    pub fn with_turn_picker(mut self, turn_picker: TurnPickerFactory) -> Self {
        self.turn_picker = Some(turn_picker);
        self
    }

    pub fn with_initial_page(mut self, page: Box<dyn Page>) -> Self {
        self.initial_page = Some(page);
        self
    }

    fn open(&mut self, event_loop: &ActiveEventLoop, request: &Handoff) -> Result<(), String> {
        if self.focus_open_page(request) {
            return Ok(());
        }
        let page = (self.factory)(request)?;
        let dir = request.cwd.clone().unwrap_or_else(own_working_dir);
        let id = self.open_page(event_loop, page, dir)?;
        if !request.args.is_empty()
            && let Some(open) = self.windows.get_mut(&id)
        {
            open.buffers.set_args(request.args.clone());
        }
        Ok(())
    }

    /// When a window already has the page `request` names, show it there and
    /// focus that window instead of opening a second one: two windows on one
    /// page would both write its replies sidecar. Returns whether it did.
    fn focus_open_page(&mut self, request: &Handoff) -> bool {
        let paths = crate::paths::paths();
        let key_of = |path: &Path| page_key(&paths, path);
        let key = key_of(&request.path);
        let windows = self.windows.iter().map(|(id, open)| (*id, &open.buffers));
        let Some((id, buffer)) = find_open_page(windows, &key, key_of) else {
            return false;
        };
        let Some(open) = self.windows.get_mut(&id) else {
            return false;
        };
        if open.buffers.show(buffer) {
            open.sync_title();
        }
        if !request.args.is_empty() {
            open.buffers.set_args(request.args.clone());
        }
        open.request_redraw();
        open.window.focus_window();
        eprintln!(
            "limpid-view: {} is already open; focusing its window",
            request.path.display()
        );
        true
    }

    /// Open `page` in a window of its own, whose working directory is `dir`.
    pub fn open_page(
        &mut self,
        event_loop: &ActiveEventLoop,
        page: Box<dyn Page>,
        dir: PathBuf,
    ) -> Result<WindowId, String> {
        let class = self.config.class.clone();
        let title = page.title();
        let attributes = Window::default_attributes()
            .with_title(title.clone())
            .with_inner_size(LogicalSize::new(self.config.width, self.config.height));
        let attributes = with_icon(with_class(attributes, &class), event_loop);
        let window = Rc::new(
            event_loop
                .create_window(attributes)
                .map_err(|error| error.to_string())?,
        );
        // Input methods deliver committed and preedit text as Ime events,
        // which the editor box forwards to nvim.
        window.set_ime_allowed(true);
        let context = match self.context.take() {
            Some(context) => context,
            None => Context::new(event_loop.owned_display_handle())
                .map_err(|error| error.to_string())?,
        };
        let surface = Surface::new(&context, window.clone()).map_err(|error| error.to_string());
        self.context = Some(context);
        let mut open = OpenWindow {
            window: window.clone(),
            surface: surface?,
            buffers: Buffers::new(page)
                .with_scheme(self.config.scheme)
                .with_working_dir(dir),
            redraw_queued: false,
            title,
            modifiers: ModifiersState::empty(),
        };
        open.request_redraw();
        self.windows.insert(window.id(), open);
        self.ever_opened = true;
        self.sync_events();
        Ok(window.id())
    }

    /// Carry out what pages asked of their windows, drop closed buffers, and
    /// close the windows left with none. Commands that reach every window
    /// (`:qa`, `:wa`) run here, and may close more.
    fn reap_closing(&mut self, event_loop: &ActiveEventLoop) {
        let before = self.windows.len();
        loop {
            let factory = &mut self.factory;
            let mut app_requests = Vec::new();
            self.windows.retain(|id, open| {
                let empty = open.settle(factory);
                app_requests.extend(
                    open.buffers
                        .take_app_requests()
                        .into_iter()
                        .map(|request| (*id, request)),
                );
                !empty
            });
            if app_requests.is_empty() {
                break;
            }
            for (from, request) in app_requests {
                self.app_request(from, request);
            }
        }
        if self.windows.len() != before {
            self.exit_if_finished(event_loop);
        }
    }

    fn app_request(&mut self, from: WindowId, request: AppRequest) {
        let mut windows: Vec<&mut Buffers> = Vec::new();
        // The window that asked comes first, so its buffers are named first.
        let mut asking = None;
        for (id, open) in self.windows.iter_mut() {
            if *id == from {
                asking = Some(&mut open.buffers);
            } else {
                windows.push(&mut open.buffers);
            }
        }
        if let Some(asking) = asking {
            windows.insert(0, asking);
        }
        let message = app_request(&mut windows, request);
        if let (Some(message), Some(open)) = (message, self.windows.get_mut(&from)) {
            open.buffers.message(message);
            open.request_redraw();
        }
    }

    fn exit_if_finished(&self, event_loop: &ActiveEventLoop) {
        if self.ever_opened && self.windows.is_empty() {
            event_loop.exit();
        }
    }
}

/// The key that says two paths are one page: the canonical path, with an
/// agent page's `.md` and `.meta.json` both keyed by its `.md`.
///
/// A page is named by the handoff's `path`, not its `source`: that path is
/// the file the window watches, the buffer's name, and what the replies
/// sidecar is keyed by, so two windows on one `path` write one sidecar.
pub fn page_key(paths: &Paths, path: &Path) -> PathBuf {
    let canonical = limpid_platform::files::canonical(path).unwrap_or_else(|_| path.to_path_buf());
    limpid_core::recent::key(paths, &canonical)
}

/// The window and buffer among `windows` whose page has `key`, keying each
/// buffer's path with `key_of`. A window showing the page as its current
/// buffer wins over one that has it hidden.
pub fn find_open_page<'a, W: Copy>(
    windows: impl IntoIterator<Item = (W, &'a Buffers)>,
    key: &Path,
    key_of: impl Fn(&Path) -> PathBuf,
) -> Option<(W, BufferId)> {
    let mut hidden = None;
    for (window, buffers) in windows {
        for id in buffers.ids() {
            let Some(path) = buffers.get(id).and_then(|buffer| buffer.path.as_deref()) else {
                continue;
            };
            if key_of(path) != key {
                continue;
            }
            if id == buffers.current_id() {
                return Some((window, id));
            }
            hidden.get_or_insert((window, id));
        }
    }
    hidden
}

/// Carry out `:qa`, `:wa` or `:wqa` over `windows`, the asking window first.
/// Returns what to tell the asking window.
pub fn app_request(windows: &mut [&mut Buffers], request: AppRequest) -> Option<String> {
    match request {
        AppRequest::WriteAll => Some(match write_all(windows) {
            Ok(0) => "Nothing to write".to_owned(),
            Ok(1) => "Wrote 1 buffer".to_owned(),
            Ok(count) => format!("Wrote {count} buffers"),
            Err(error) => error,
        }),
        AppRequest::QuitAll { force } => quit_all(windows, force),
        AppRequest::WriteQuitAll => match write_all(windows) {
            Ok(_) => quit_all(windows, false),
            Err(error) => Some(error),
        },
    }
}

fn write_all(windows: &mut [&mut Buffers]) -> Result<usize, String> {
    let mut wrote = 0;
    for buffers in windows.iter_mut() {
        wrote += buffers.write_modified()?;
    }
    Ok(wrote)
}

/// `:qa`: refuse, naming the first buffer with unsaved changes, unless
/// `force`; else `:q` (or `:q!`) for every window.
fn quit_all(windows: &mut [&mut Buffers], force: bool) -> Option<String> {
    if !force {
        let refusal = windows.iter().enumerate().find_map(|(at, buffers)| {
            let buffer = buffers.first_modified()?;
            let name = buffers.describe(buffer.id);
            Some((at, buffer.id == buffers.current_id(), name))
        });
        if let Some((at, current, name)) = refusal {
            return Some(if at == 0 && current {
                crate::nav::UNSAVED_REFUSAL.to_owned()
            } else {
                format!("E162: No write since last change for buffer {name} (add ! to override)")
            });
        }
    }
    for buffers in windows.iter_mut() {
        buffers.close_all(force, None);
    }
    None
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        set_dock_icon();
        if let Some(page) = self.initial_page.take()
            && let Err(error) = self.open_page(event_loop, page, own_working_dir())
        {
            eprintln!("limpid-view: {error}");
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Open(request) => {
                if let Err(error) = self.open(event_loop, &request) {
                    eprintln!("limpid-view: {error}");
                    if self.exit_on_failed_open && self.windows.is_empty() {
                        event_loop.exit();
                    }
                }
            }
            UserEvent::Pick(Pick {
                dir,
                turns: Some(index),
                ..
            }) => {
                if let Err(error) = limpid_core::turn_index::TurnIndex::load(&index) {
                    eprintln!("limpid-view: {error}");
                    return;
                }
                let Some(turn_picker) = self.turn_picker.as_mut() else {
                    eprintln!("limpid-view: this viewer cannot open the turn picker");
                    return;
                };
                let dir = dir.unwrap_or_else(own_working_dir);
                let opened = turn_picker(&dir, index)
                    .and_then(|page| self.open_page(event_loop, page, dir).map(|_| ()));
                if let Err(error) = opened {
                    eprintln!("limpid-view: {error}");
                }
            }
            UserEvent::Pick(pick) => {
                let Some(empty) = self.empty.as_mut() else {
                    eprintln!("limpid-view: this viewer cannot open the picker");
                    return;
                };
                let dir = pick.dir.clone().unwrap_or_else(own_working_dir);
                let page = empty(&dir, &pick);
                if let Err(error) = self.open_page(event_loop, page, dir) {
                    eprintln!("limpid-view: {error}");
                }
            }
            UserEvent::CloseAll => {
                self.windows.clear();
                event_loop.exit();
            }
            UserEvent::Terminate => {
                for open in self.windows.values_mut() {
                    for page in open.buffers.pages_mut() {
                        page.close_requested();
                    }
                }
                if self.windows.is_empty() {
                    event_loop.exit();
                }
            }
            UserEvent::Wake => {}
        }
        self.reap_closing(event_loop);
        self.sync_events();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let mut next_wake: Option<Duration> = None;
        let now = Instant::now();
        for open in self.windows.values_mut() {
            let ticked = open.buffers.tick(now);
            if ticked.repaint {
                open.sync_title();
                open.request_redraw();
            }
            if let Some(period) = ticked.next {
                next_wake = Some(next_wake.map_or(period, |soonest| soonest.min(period)));
            }
        }
        self.reap_closing(event_loop);
        self.sync_events();
        let flow = match next_wake {
            Some(period) => ControlFlow::WaitUntil(std::time::Instant::now() + period),
            None => ControlFlow::Wait,
        };
        event_loop.set_control_flow(flow);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if !self.windows.contains_key(&id) {
            return;
        }
        if let WindowEvent::Focused(focused) = event {
            self.sync_events();
            if let Some(events) = &mut self.events {
                events.focus(id, focused);
            }
        }
        self.dispatch_window_event(event_loop, id, event);
        self.sync_events();
    }
}

impl App {
    fn dispatch_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: WindowEvent,
    ) {
        let Some(open) = self.windows.get_mut(&id) else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => {
                // Not a vim command: save and send every buffer, hidden ones too.
                for page in open.buffers.pages_mut() {
                    page.close_requested();
                }
                self.reap_closing(event_loop);
            }
            WindowEvent::RedrawRequested => open.redraw(),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                open.request_redraw();
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                open.modifiers = modifiers.state();
                open.buffers.modifiers_changed(modifiers.state());
            }
            WindowEvent::KeyboardInput { event, .. }
                if is_fullscreen_key(&event.logical_key, open.modifiers) =>
            {
                // Held down, the key must not flicker in and out.
                if event.state == ElementState::Pressed && !event.repeat {
                    open.toggle_fullscreen();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let changed = open.page().key(&event);
                if changed {
                    open.request_redraw();
                }
                self.reap_closing(event_loop);
                if let Some(open) = self.windows.get_mut(&id) {
                    let icon = open.page().cursor_icon();
                    open.window.set_cursor(icon);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let event = PointerEvent::Moved {
                    x: position.x as f32,
                    y: position.y as f32,
                };
                if open.page().pointer(event) {
                    open.request_redraw();
                }
                let icon = open.page().cursor_icon();
                open.window.set_cursor(icon);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let event = PointerEvent::from_scroll(delta, open.modifiers.shift_key());
                if open.page().pointer(event) {
                    open.request_redraw();
                }
            }
            WindowEvent::MouseInput { button, state, .. } => {
                if open.page().pointer(PointerEvent::Button { button, state }) {
                    open.request_redraw();
                }
                self.reap_closing(event_loop);
                if let Some(open) = self.windows.get_mut(&id) {
                    let icon = open.page().cursor_icon();
                    open.window.set_cursor(icon);
                }
            }
            WindowEvent::Focused(false) => {
                // Every buffer writes its open draft, as a page did alone.
                for page in open.buffers.pages_mut() {
                    page.focus_lost();
                }
                open.page().pointer(PointerEvent::Cancel);
                let icon = open.page().cursor_icon();
                open.window.set_cursor(icon);
            }
            WindowEvent::CursorLeft { .. } => {
                open.page().pointer(PointerEvent::Cancel);
                let icon = open.page().cursor_icon();
                open.window.set_cursor(icon);
            }
            WindowEvent::Ime(ime) if open.page().ime(&ime) => open.request_redraw(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{page::DocPage, snapshot::render, text::Fonts};
    use limpid_core::{settings::Settings, transport::Scheme};
    use std::cell::RefCell;
    use winit::dpi::PhysicalPosition;

    #[test]
    fn should_take_f11_for_fullscreen_only_when_no_modifier_is_held() {
        let f11 = Key::Named(NamedKey::F11);
        assert!(is_fullscreen_key(&f11, ModifiersState::empty()));
        for held in [
            ModifiersState::SHIFT,
            ModifiersState::CONTROL,
            ModifiersState::ALT,
            ModifiersState::SUPER,
        ] {
            assert!(!is_fullscreen_key(&f11, held), "{held:?}");
        }
        for other in [
            Key::Named(NamedKey::F10),
            Key::Named(NamedKey::Escape),
            Key::Character("f".into()),
        ] {
            assert!(!is_fullscreen_key(&other, ModifiersState::empty()));
        }
    }

    fn assert_scroll_direction(down: MouseScrollDelta, up: MouseScrollDelta) {
        let source: String = (0..100).map(|n| format!("paragraph {n}\n\n")).collect();
        let mut page = DocPage::from_source(
            &source,
            "scroll".into(),
            &Settings::default(),
            Scheme::Dark,
            Rc::new(RefCell::new(Fonts::new())),
        );
        render(&mut page, 400, 300, 1.0).unwrap();
        assert_eq!(page.scroll(), 0.0);

        page.pointer(PointerEvent::from_scroll(down, false));
        render(&mut page, 400, 300, 1.0).unwrap();
        assert!(page.scroll() > 0.0, "scroll down must reveal later content");
        if let MouseScrollDelta::PixelDelta(position) = down {
            assert_eq!(page.scroll(), -position.y as f32);
        }

        page.pointer(PointerEvent::from_scroll(up, false));
        render(&mut page, 400, 300, 1.0).unwrap();
        assert_eq!(page.scroll(), 0.0, "scroll up must return to the top");
    }

    #[test]
    fn should_scroll_in_the_requested_direction_for_mouse_wheel_input() {
        assert_scroll_direction(
            MouseScrollDelta::LineDelta(0.0, -1.0),
            MouseScrollDelta::LineDelta(0.0, 1.0),
        );
    }

    #[test]
    fn should_scroll_in_the_requested_direction_for_trackpad_input() {
        assert_scroll_direction(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(12.0, -37.5)),
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(-12.0, 37.5)),
        );
    }

    #[test]
    fn should_scroll_sideways_when_the_trackpad_moves_mostly_sideways() {
        let swipe = MouseScrollDelta::PixelDelta(PhysicalPosition::new(-40.0, -3.0));
        assert_eq!(
            PointerEvent::from_scroll(swipe, false),
            PointerEvent::HScroll { dx: 40.0 }
        );
    }

    #[test]
    fn should_ignore_sideways_drift_when_the_trackpad_moves_mostly_vertically() {
        let swipe = MouseScrollDelta::PixelDelta(PhysicalPosition::new(-3.0, -40.0));
        assert_eq!(
            PointerEvent::from_scroll(swipe, false),
            PointerEvent::Scroll { dy: 40.0 }
        );
    }

    #[test]
    fn should_scroll_sideways_when_the_wheel_turns_with_shift_held() {
        let turn = MouseScrollDelta::LineDelta(0.0, -1.0);
        assert_eq!(
            PointerEvent::from_scroll(turn, true),
            PointerEvent::HWheel { columns: 1.0 }
        );
        assert_eq!(
            PointerEvent::from_scroll(turn, false),
            PointerEvent::Wheel { lines: 1.0 }
        );
    }

    #[test]
    fn should_scroll_sideways_when_a_sideways_wheel_turns_with_shift_held() {
        let turn = MouseScrollDelta::LineDelta(-2.0, 0.0);
        assert_eq!(
            PointerEvent::from_scroll(turn, true),
            PointerEvent::HWheel { columns: 2.0 }
        );
    }

    struct Still;

    impl Page for Still {
        fn title(&self) -> String {
            "still".into()
        }
        fn paint(&mut self, _canvas: &mut Canvas, _scale: f32) {}
        fn key(&mut self, _event: &KeyEvent) -> bool {
            false
        }
    }

    #[test]
    fn should_not_ask_for_ticks_when_a_page_has_no_editor() {
        let mut page = Still;
        assert!(!page.wants_ticks());
        assert!(!page.tick());
        assert_eq!(page.tick_period(), TICK_INTERVAL);
        assert!(TICK_INTERVAL < Duration::from_millis(100));
    }

    /// A page that names a file, as a buffer of an open window.
    struct PathPage(PathBuf);

    impl Page for PathPage {
        fn title(&self) -> String {
            self.0.display().to_string()
        }
        fn paint(&mut self, _canvas: &mut Canvas, _scale: f32) {}
        fn key(&mut self, _event: &KeyEvent) -> bool {
            false
        }
        fn buffer_path(&self) -> Option<PathBuf> {
            Some(self.0.clone())
        }
    }

    /// A fresh cache dir holding the agent pages `stems` (each as `.md`
    /// and `.meta.json`) and a plain `notes.md`, with the `Paths`
    /// that name it.
    fn page_cache(name: &str, stems: &[&str]) -> (Paths, PathBuf) {
        let base =
            std::env::temp_dir().join(format!("limpid-open-page-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cache = base.join("limpid");
        std::fs::create_dir_all(&cache).unwrap();
        for stem in stems {
            for suffix in [".md", ".meta.json"] {
                std::fs::write(cache.join(format!("{stem}{suffix}")), "page").unwrap();
            }
        }
        std::fs::write(cache.join("notes.md"), "notes").unwrap();
        let paths = Paths {
            cache: Some(limpid_platform::files::canonical(&base).unwrap()),
            ..Paths::default()
        };
        (paths, limpid_platform::files::canonical(&cache).unwrap())
    }

    fn window_of(paths: &[PathBuf]) -> Buffers {
        let mut pages = paths.iter();
        let first = pages.next().expect("a window has a page");
        let mut buffers = Buffers::new(Box::new(PathPage(first.clone())));
        for path in pages {
            buffers.push(Box::new(PathPage(path.clone())));
        }
        buffers
    }

    fn find(paths: &Paths, windows: &[(u8, &Buffers)], path: &Path) -> Option<(u8, BufferId)> {
        let key_of = |path: &Path| page_key(paths, path);
        find_open_page(windows.iter().copied(), &key_of(path), key_of)
    }

    #[test]
    fn should_focus_the_existing_window_when_the_same_page_path_is_opened_twice() {
        let (paths, cache) = page_cache("twice", &["claude-aaaa"]);
        let page = cache.join("claude-aaaa.md");
        let first = window_of(std::slice::from_ref(&page));
        let other = window_of(&[cache.join("notes.md")]);
        let windows = [(1, &other), (2, &first)];

        assert_eq!(find(&paths, &windows, &page), Some((2, 1)));
        let spelled_differently = cache.join(".").join("claude-aaaa.md");
        assert_eq!(
            find(&paths, &windows, &spelled_differently),
            Some((2, 1)),
            "a non-canonical spelling of the path is the same page"
        );
    }

    #[test]
    fn should_switch_to_the_buffer_when_the_page_is_open_in_another_window_but_not_current() {
        let (paths, cache) = page_cache("hidden", &["claude-aaaa"]);
        let page = cache.join("claude-aaaa.md");
        let mut hidden = window_of(&[cache.join("notes.md"), page.clone()]);

        let (window, buffer) = find(&paths, &[(7, &hidden)], &page).expect("the page is open");
        assert_eq!((window, buffer), (7, 2));
        assert_ne!(buffer, hidden.current_id(), "the page is a hidden buffer");

        assert!(hidden.show(buffer), "the window switches to the page");
        assert_eq!(hidden.current_id(), 2);
    }

    #[test]
    fn should_prefer_the_window_showing_the_page_when_another_has_it_hidden() {
        let (paths, cache) = page_cache("prefer", &["claude-aaaa"]);
        let page = cache.join("claude-aaaa.md");
        let hidden = window_of(&[cache.join("notes.md"), page.clone()]);
        let shown = window_of(std::slice::from_ref(&page));
        let windows = [(1, &hidden), (2, &shown)];

        assert_eq!(find(&paths, &windows, &page), Some((2, 1)));
    }

    #[test]
    fn should_treat_the_meta_file_of_an_agent_page_as_the_same_page() {
        let (paths, cache) = page_cache("spellings", &["claude-aaaa"]);
        let open = window_of(&[cache.join("claude-aaaa.md")]);
        assert_eq!(
            find(&paths, &[(3, &open)], &cache.join("claude-aaaa.meta.json")),
            Some((3, 1))
        );
    }

    #[test]
    fn should_open_a_second_window_for_a_different_page_of_the_same_session() {
        let (paths, cache) = page_cache("session", &["claude-aaaa", "claude-bbbb"]);
        let open = window_of(&[cache.join("claude-aaaa.md")]);
        let windows = [(1, &open)];

        assert_eq!(find(&paths, &windows, &cache.join("claude-bbbb.md")), None);
    }

    #[test]
    fn should_find_no_page_when_no_window_is_open_or_a_window_shows_only_a_placeholder() {
        let (paths, cache) = page_cache("empty", &["claude-aaaa"]);
        let page = cache.join("claude-aaaa.md");
        assert_eq!(find(&paths, &[], &page), None);

        let placeholder = Buffers::new(Box::new(Still));
        assert_eq!(find(&paths, &[(1, &placeholder)], &page), None);
    }

    #[test]
    fn should_default_to_the_limpid_class_when_no_class_is_configured() {
        let config = WindowConfig::default();
        assert_eq!(config.class, "limpid");
        assert!(config.width > 0.0 && config.height > 0.0);
    }
}
