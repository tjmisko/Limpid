#![cfg_attr(windows, windows_subsystem = "windows")]

use limpid_core::{
    doc::Mode,
    page_meta::is_agent_page,
    settings::{Settings, ZoomSetting},
    transport::{Handoff, Pick, Scheme},
};
use limpid_view::{
    cli::{self, Args, Snapshot},
    feedback::{Feedback, host::EditorHost},
    nav::CloseKind,
    page::{
        Closer, DocPage, SharedFonts, ZoomMemory, empty::EmptyPage, load::Waker, mode_for,
        theme_for,
    },
    picker::{
        PickerPage, PickerScope,
        turns::{TurnPickerPage, TurnPickerSetup, unix_now},
    },
    serve::{self, Request},
    snapshot::{render, write_png},
    text::Fonts,
    watch::WatchedPage,
    window::{App, EmptyFactory, Page, PageFactory, TurnPickerFactory, UserEvent, WindowConfig},
};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};
use winit::event_loop::{EventLoop, EventLoopProxy};

fn main() {
    if let Err(error) = run() {
        eprintln!("limpid-view: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    limpid_core::recent::enable_touch();
    let args =
        cli::parse(std::env::args().skip(1)).map_err(|error| format!("{error}\n{}", cli::USAGE))?;
    if let Some(dir) = &args.install_app {
        return install_app(dir);
    }
    // The Dock, Spotlight, the Start menu and a double click give no
    // arguments; `limpid` always names a scheme.
    let from_menu = std::env::args_os().len() == 1;
    if from_menu && open_in_running_viewer(&args)? {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if from_menu {
        adopt_login_path();
    }
    let paths = limpid_view::paths::paths();
    let settings = match paths.config_dir() {
        Some(dir) => Settings::load_from(&dir).map_err(|error| error.to_string())?,
        None => Settings::default(),
    };
    settings.clipboard.apply();
    let fonts: SharedFonts = Rc::new(RefCell::new(Fonts::new()));
    if let Some(snapshot) = &args.snapshot {
        return run_snapshot(&args, snapshot, &settings, &fonts);
    }
    if args.picker {
        return run_picker(args, &settings, fonts);
    }
    run_windows(args, settings, fonts, from_menu)
}

#[cfg(target_os = "macos")]
fn install_app(applications: &Path) -> Result<(), String> {
    let viewer = std::env::current_exe().map_err(|error| error.to_string())?;
    let app = limpid_view::app_bundle::install(applications, &viewer)?;
    limpid_view::app_bundle::register(&app);
    println!("Added Limpid to your applications ({})", app.display());
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn install_app(_applications: &Path) -> Result<(), String> {
    Err("--install-app is for macOS".into())
}

/// What a menu asks for: the recent files. A search of the whole home
/// directory would be slow, and on macOS it would raise a permission
/// question for each protected folder in it.
fn menu_pick() -> Pick {
    Pick {
        dir: limpid_platform::dirs::home(),
        recent_only: true,
        ..Pick::default()
    }
}

/// Ask a viewer that already runs for the menu's window. False when none does.
fn open_in_running_viewer(args: &Args) -> Result<bool, String> {
    let socket = socket_path(args)?;
    if limpid_platform::ipc::connect(&socket).is_err() {
        return Ok(false);
    }
    limpid_core::transport::send_pick(&socket, &menu_pick()).map_err(|error| error.to_string())?;
    Ok(true)
}

/// Take the `PATH` a terminal would have, for the programs the viewer runs.
/// Keeps the one it was given when the shell does not answer.
#[cfg(target_os = "macos")]
fn adopt_login_path() {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
    let timeout = std::time::Duration::from_secs(3);
    if let Some(path) = limpid_view::login_path::from_shell(shell, timeout) {
        // SAFETY: called before this program reads the environment on any
        // other thread; the thread that read the shell's answer is done.
        unsafe { std::env::set_var("PATH", path) };
    }
}

/// Set to anything to paint the focus band and status bar into snapshots.
/// Snapshots are of the document by default, so they compare with other
/// renderers.
const SNAPSHOT_CHROME_VARIABLE: &str = "LIMPID_SNAPSHOT_CHROME";

fn run_snapshot(
    args: &Args,
    snapshot: &Snapshot,
    settings: &Settings,
    fonts: &SharedFonts,
) -> Result<(), String> {
    let target = args
        .target
        .as_deref()
        .ok_or("--snapshot needs a TARGET file")?;
    let chrome = std::env::var_os(SNAPSHOT_CHROME_VARIABLE).is_some();
    let mut page = DocPage::open(target, settings, args.scheme, fonts.clone())?.with_chrome(chrome);
    let image = render(&mut page, snapshot.width, snapshot.height, snapshot.scale)?;
    write_png(&snapshot.out, &image)
}

fn run_picker(args: Args, settings: &Settings, fonts: SharedFonts) -> Result<(), String> {
    let test_class = std::env::var("LIMPID_WINDOW_CLASS")
        .ok()
        .filter(|class| !class.is_empty());
    let config = WindowConfig {
        class: test_class
            .clone()
            .unwrap_or_else(|| WindowConfig::default().class),
        scheme: args.scheme,
        ..WindowConfig::default()
    };
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|error| error.to_string())?;
    let proxy = event_loop.create_proxy();
    let root = std::env::current_dir().map_err(|error| error.to_string())?;
    let theme = theme_for(settings, args.scheme);
    let done = Box::new(move |path: Option<PathBuf>| {
        if let Some(path) = path {
            use std::io::Write;
            let mut stdout = std::io::stdout().lock();
            let _ = writeln!(stdout, "{}", path.display());
            let _ = stdout.flush();
        }
        let _ = proxy.send_event(UserEvent::CloseAll);
    });
    let page = PickerPage::new(root, args.picker_scope, theme, fonts, done);
    let factory: PageFactory = Box::new(|_| Err("picker mode cannot open handoffs".into()));
    let mut app = App::new(factory, config, true).with_initial_page(Box::new(page));
    event_loop
        .run_app(&mut app)
        .map_err(|error| error.to_string())
}

fn recent_path(request: &Handoff) -> &Path {
    request.source.as_deref().unwrap_or(&request.path)
}

fn record_recent(request: &Handoff) -> Result<(), String> {
    limpid_core::recent::record(&limpid_view::paths::paths(), recent_path(request))
        .map_err(|error| error.to_string())
}

/// Saves each zoom the page settles on as the default for new windows, and
/// under the page's own file when it has a key.
struct SavedZoom {
    key: Option<PathBuf>,
}

impl ZoomMemory for SavedZoom {
    fn remember(&self, zoom: f32) {
        let paths = limpid_view::paths::paths();
        if let Err(error) = limpid_core::zoom::remember(&paths, self.key.as_deref(), zoom) {
            eprintln!("limpid-view: could not save zoom: {error}");
        }
    }
}

/// A fixed `view.zoom` starts every page there; otherwise the page starts at
/// its own remembered zoom, else the default, read now so new windows see the
/// latest values.
fn with_starting_zoom(
    page: DocPage,
    settings: &Settings,
    request: &Handoff,
    mode: Mode,
) -> DocPage {
    if let ZoomSetting::Fixed(zoom) = settings.view.zoom {
        return page.with_zoom(zoom);
    }
    let paths = limpid_view::paths::paths();
    let key = limpid_core::zoom::file_key(&paths, recent_path(request), mode);
    let state = limpid_core::zoom::ZoomState::load(&paths);
    let zoom = state.zoom_for(key.as_deref()).unwrap_or(1.0);
    page.with_zoom(zoom)
        .with_zoom_memory(Box::new(SavedZoom { key }))
}

/// A file named on the command line is its own source: replies and comments
/// are written into it.
fn handoff_for(target: &Path, scheme: Scheme) -> Handoff {
    Handoff {
        path: target.to_path_buf(),
        theme: scheme,
        source: (!is_agent_page(target)).then(|| target.to_path_buf()),
        source_hash: None,
        source_backed: false,
        args: Vec::new(),
        cwd: None,
    }
}

/// Lets one page ask the event loop to close windows. Closing this window
/// sets a flag the loop reads after the page handles an event; the process
/// ends when its last window closes.
struct WindowCloser {
    closing: Cell<bool>,
    proxy: EventLoopProxy<UserEvent>,
}

impl WindowCloser {
    fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        Self {
            closing: Cell::new(false),
            proxy,
        }
    }
}

impl Closer for WindowCloser {
    fn open(&self, handoff: &Handoff) -> bool {
        self.proxy
            .send_event(UserEvent::Open(handoff.clone()))
            .is_ok()
    }

    fn close(&self, kind: CloseKind) -> bool {
        let event = match kind {
            CloseKind::Window => {
                self.closing.set(true);
                UserEvent::Wake
            }
            CloseKind::All => UserEvent::CloseAll,
        };
        self.proxy.send_event(event).is_ok()
    }

    fn closing(&self) -> bool {
        self.closing.get()
    }
}

/// Reads `config.toml` again for each new page. If the file does not load, it
/// returns the last settings that did.
struct LiveSettings {
    file: Option<PathBuf>,
    last: RefCell<Settings>,
}

impl LiveSettings {
    fn new(settings: Settings) -> Self {
        let dir = limpid_view::paths::paths().config_dir();
        Self {
            file: dir.map(|dir| dir.join("config.toml")),
            last: RefCell::new(settings),
        }
    }

    fn now(&self) -> Settings {
        if let Some(file) = &self.file {
            match Settings::load(file) {
                Ok(settings) => *self.last.borrow_mut() = settings,
                Err(error) => eprintln!("limpid-view: {}: {error}", file.display()),
            }
        }
        self.last.borrow().clone()
    }
}

fn run_windows(
    args: Args,
    settings: Settings,
    fonts: SharedFonts,
    from_menu: bool,
) -> Result<(), String> {
    // Tests set a window class so a compositor rule can keep their windows off
    // the live desktop; the same variable switches on the test-only close request.
    let test_class = std::env::var("LIMPID_WINDOW_CLASS")
        .ok()
        .filter(|class| !class.is_empty());
    let config = WindowConfig {
        class: test_class
            .clone()
            .unwrap_or_else(|| WindowConfig::default().class),
        scheme: args.scheme,
        ..WindowConfig::default()
    };
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .map_err(|error| error.to_string())?;
    let proxy = event_loop.create_proxy();
    // Closing the terminal, `kill`, or Ctrl-C asks every window to close the
    // same way its close button does: save locally, then send.
    let signal_proxy = proxy.clone();
    limpid_platform::process::on_shutdown(move || {
        signal_proxy.send_event(UserEvent::Terminate).is_ok()
    })
    .map_err(|error| error.to_string())?;
    let events = settings.events.clone();
    let live = Rc::new(LiveSettings::new(settings));
    let page_live = live.clone();
    let empty_fonts = fonts.clone();
    // Each active window gets its own editor; idle processes are reused.
    let editor_host = EditorHost::shared_default();
    let factory_proxy = proxy.clone();
    let factory: PageFactory = Box::new(move |request: &Handoff| {
        let mode = mode_for(request);
        let settings = page_live.now();
        // The worker parses; it wakes the loop when the document is ready.
        let wake_proxy = factory_proxy.clone();
        let waker: Waker = Arc::new(move || {
            let _ = wake_proxy.send_event(UserEvent::Wake);
        });
        let page = DocPage::open_async(
            &request.path,
            &settings,
            request.theme,
            fonts.clone(),
            mode,
            Some(waker),
        )?;
        let feedback =
            Feedback::new(request.clone(), page.title(), &settings).with_host(editor_host.clone());
        let page = with_starting_zoom(page, &settings, request, mode)
            .with_feedback(feedback)
            .with_closer(Box::new(WindowCloser::new(factory_proxy.clone())));
        let mut watched = WatchedPage::new(page, request.path.clone(), &settings);
        if let Some(file) = &page_live.file {
            watched = watched.with_config(file.clone());
        }
        if let Err(error) = record_recent(request) {
            eprintln!("limpid-view: could not record recent file: {error}");
        }
        Ok(Box::new(watched) as Box<dyn Page>)
    });

    let mut socket = None;
    if args.separate {
        let request = match &args.target {
            Some(target) => handoff_for(target, args.scheme),
            None => serde_json::from_reader(std::io::stdin()).map_err(|error| error.to_string())?,
        };
        proxy
            .send_event(UserEvent::Open(request))
            .map_err(|error| error.to_string())?;
    } else {
        let path = socket_path(&args)?;
        let listener = serve::bind_socket(&path)?;
        let server_proxy = proxy.clone();
        let allow_close = test_class.is_some();
        std::thread::spawn(move || {
            serve::serve(listener, allow_close, |request| {
                let event = match request {
                    Request::Open(handoff) => UserEvent::Open(handoff),
                    Request::Pick(pick) => UserEvent::Pick(pick),
                    Request::Close => UserEvent::CloseAll,
                };
                server_proxy.send_event(event).is_ok()
            });
        });
        socket = Some(path);
        if from_menu {
            proxy
                .send_event(UserEvent::Pick(menu_pick()))
                .map_err(|error| error.to_string())?;
        }
        if let Some(target) = &args.target {
            proxy
                .send_event(UserEvent::Open(handoff_for(target, args.scheme)))
                .map_err(|error| error.to_string())?;
        }
    }

    let scheme = args.scheme;
    let turn_live = live.clone();
    let turn_fonts = empty_fonts.clone();
    let turn_proxy = proxy.clone();
    let turn_picker: TurnPickerFactory = Box::new(move |dir: &Path, index_path: PathBuf| {
        let index = limpid_core::turn_index::TurnIndex::load(&index_path)
            .map_err(|error| error.to_string())?;
        let setup = TurnPickerSetup {
            theme: theme_for(&turn_live.now(), scheme),
            fonts: turn_fonts.clone(),
            paths: limpid_view::paths::paths(),
            now: unix_now(),
        };
        // `ctrl+enter` opens the page the way a handoff does, so a page
        // already open in some window is focused there instead.
        let proxy = turn_proxy.clone();
        let open_aside = Box::new(move |handoff: Handoff| {
            proxy
                .send_event(UserEvent::Open(handoff))
                .map_err(|_| "the viewer is shutting down".to_owned())
        });
        let page = TurnPickerPage::new(index, dir, setup, open_aside);
        Ok(Box::new(page) as Box<dyn Page>)
    });
    let picker_scope = args.picker_scope;
    let empty: EmptyFactory = Box::new(move |dir: &Path, pick: &Pick| {
        let scope = if pick.dir_only {
            PickerScope::All
        } else if pick.recent_only {
            PickerScope::RecentOnly
        } else {
            picker_scope
        };
        let page = EmptyPage::new(
            scope,
            dir.to_path_buf(),
            theme_for(&live.now(), scheme),
            empty_fonts.clone(),
        );
        Box::new(page) as Box<dyn Page>
    });
    let mut app = App::new(factory, config, args.separate)
        .with_empty_page(empty)
        .with_turn_picker(turn_picker);
    let emitter = limpid_view::events::Emitter::from_settings(&events);
    app = app.with_events(emitter);
    let result = event_loop
        .run_app(&mut app)
        .map_err(|error| error.to_string());
    if let Some(socket) = socket {
        let _ = std::fs::remove_file(socket);
    }
    result
}

/// `--socket PATH`, else `limpid-view-<scheme>.sock` in the runtime directory.
fn socket_path(args: &Args) -> Result<PathBuf, String> {
    if let Some(socket) = &args.socket {
        return Ok(socket.clone());
    }
    let runtime = limpid_platform::dirs::runtime_dir()?;
    Ok(default_socket(&runtime, args.scheme))
}

fn default_socket(runtime: &Path, scheme: Scheme) -> PathBuf {
    limpid_core::transport::view_socket_path(runtime, scheme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_make_a_file_its_own_source_when_building_a_handoff() {
        let handoff = handoff_for(Path::new("/tmp/notes.md"), Scheme::Dark);
        assert_eq!(handoff.path, PathBuf::from("/tmp/notes.md"));
        assert_eq!(handoff.source.as_deref(), Some(Path::new("/tmp/notes.md")));
        assert_eq!(handoff.source_hash, None, "Feedback fills the hash in");
    }

    #[test]
    fn should_record_the_source_file_when_a_handoff_has_one() {
        let request = Handoff {
            path: "/cache/page.md".into(),
            theme: Scheme::Dark,
            source: Some("/work/notes.md".into()),
            source_hash: None,
            source_backed: true,
            args: Vec::new(),
            cwd: None,
        };
        assert_eq!(recent_path(&request), Path::new("/work/notes.md"));
        let cached = Handoff {
            source: None,
            ..request
        };
        assert_eq!(recent_path(&cached), Path::new("/cache/page.md"));
    }

    #[test]
    fn should_name_the_socket_after_the_scheme_when_no_path_is_given() {
        assert_eq!(
            default_socket(Path::new("/run/user/1"), Scheme::Light),
            PathBuf::from("/run/user/1/limpid-view-light.sock")
        );
    }
}
