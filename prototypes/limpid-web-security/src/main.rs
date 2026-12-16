//! Throwaway prototype for issue #22: can WebKitGTK 6 enforce the security
//! rules of #21? Not meant to be kept. README.md says how each question is
//! run.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use webkit6::prelude::*;
use webkit6::{gio, glib, gtk, soup};

const SCHEME: &str = "limpid-page";
/// Let script open windows without a click, so window.open reaches the
/// new-window policy decision instead of WebKit's popup blocker.
/// Question 4 control: run the probe in the page's own world too.
static CONTROL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Question 6: put every local page in the first local page's web process.
static SHARE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
thread_local! {
    static FIRST_LOCAL: RefCell<Option<webkit6::WebView>> = const { RefCell::new(None) };
}
static POPUPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const WORLD: &str = "limpid";
const CDNS: &[&str] = &[
    "https://cdnjs.cloudflare.com",
    "https://cdn.jsdelivr.net",
    "https://unpkg.com",
    "https://cdn.tailwindcss.com",
    "https://code.jquery.com",
    "https://cdn.plot.ly",
    "https://fonts.googleapis.com",
    "https://fonts.gstatic.com",
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// Open the pages, print each page's #results once it sets data-done.
    Probe,
    /// Question 4: probe from an isolated world while the page fights it.
    Isolated,
    /// Question 5: separate processes and storage.
    Separate,
    /// Question 6: time to window and memory.
    Bench,
}

struct Options {
    mode: Mode,
    csp: bool,
    /// Stop navigations that leave the page (the #21 rules). Off for the
    /// control run that shows each escape attempt reaches the server.
    guard: bool,
    timeout_ms: u64,
    start_ns: Option<u128>,
    files: Vec<PathBuf>,
    urls: Vec<String>,
    decoy: Option<PathBuf>,
}

fn parse_options() -> Options {
    let mut options = Options {
        mode: Mode::Probe,
        csp: true,
        guard: true,
        timeout_ms: 15000,
        start_ns: None,
        files: Vec::new(),
        urls: Vec::new(),
        decoy: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--isolated" => options.mode = Mode::Isolated,
            "--main-world-control" => {
                options.mode = Mode::Isolated;
                CONTROL.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            "--separate" => options.mode = Mode::Separate,
            "--bench" => options.mode = Mode::Bench,
            "--no-csp" => options.csp = false,
            "--no-guard" => options.guard = false,
            "--share-process" => SHARE.store(true, std::sync::atomic::Ordering::Relaxed),
            "--allow-popups" => POPUPS.store(true, std::sync::atomic::Ordering::Relaxed),
            "--timeout" => options.timeout_ms = args.next().unwrap().parse().unwrap(),
            "--start-ns" => options.start_ns = Some(args.next().unwrap().parse().unwrap()),
            "--decoy" => options.decoy = Some(PathBuf::from(args.next().unwrap())),
            _ if arg.starts_with("http") => options.urls.push(arg),
            _ => options.files.push(PathBuf::from(arg)),
        }
    }
    options
}

/// The Content-Security-Policy every local response carries.
fn local_policy() -> String {
    let cdns = CDNS.join(" ");
    [
        "default-src 'none'".to_string(),
        format!("script-src 'self' 'unsafe-inline' 'unsafe-eval' {cdns}"),
        format!("style-src 'self' 'unsafe-inline' {cdns}"),
        format!("font-src 'self' data: {cdns}"),
        "img-src 'self' data: blob:".to_string(),
        "media-src 'self' data: blob:".to_string(),
        "connect-src 'self'".to_string(),
        "worker-src 'self' blob:".to_string(),
        "frame-src 'self'".to_string(),
        "form-action 'none'".to_string(),
        "base-uri 'self'".to_string(),
        "object-src 'none'".to_string(),
        "manifest-src 'none'".to_string(),
    ]
    .join("; ")
}

fn now_ns() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
}

fn log(line: impl AsRef<str>) {
    println!("{}", line.as_ref());
}

/// Page folders by host: limpid-page://p0/ is the folder of the first file.
type Roots = Rc<RefCell<HashMap<String, PathBuf>>>;
/// Which host each local view may read from.
type ViewHosts = Rc<RefCell<Vec<(webkit6::WebView, String)>>>;

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" | "htm" => "text/html",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "woff2" => "font/woff2",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Resolve a limpid-page URI to a file inside the folder of the view that
/// asked, or say why not.
fn resolve(uri: &str, asking_host: Option<&str>, roots: &Roots) -> Result<PathBuf, String> {
    let parsed = glib::Uri::parse(uri, glib::UriFlags::ENCODED_PATH)
        .map_err(|e| format!("bad uri: {e}"))?;
    let host = parsed.host().map(|h| h.to_string()).unwrap_or_default();
    match asking_host {
        Some(asking) if asking == host => {}
        Some(asking) => return Err(format!("view of {asking} asked for {host}")),
        None => return Err("no web view on the request".into()),
    }
    let root = roots
        .borrow()
        .get(&host)
        .cloned()
        .ok_or_else(|| format!("unknown host {host}"))?;
    let mut relative = PathBuf::new();
    for part in parsed.path().split('/') {
        let part = glib::Uri::unescape_string(part, None::<&str>)
            .ok_or("bad escape")?
            .to_string();
        if part.is_empty() {
            continue;
        }
        if part.starts_with('.') {
            return Err(format!("hidden or parent component {part:?}"));
        }
        if part.contains('/') || part.contains('\0') {
            return Err("slash or NUL inside a component".into());
        }
        relative.push(part);
    }
    let resolved = root
        .join(&relative)
        .canonicalize()
        .map_err(|e| format!("{e}"))?;
    let inside = resolved
        .strip_prefix(&root)
        .map_err(|_| format!("resolves outside the folder: {}", resolved.display()))?;
    if inside
        .components()
        .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
    {
        return Err("resolves to a hidden path".into());
    }
    if !resolved.is_file() {
        return Err("not a file".into());
    }
    Ok(resolved)
}

fn serve_local(request: &webkit6::URISchemeRequest, roots: &Roots, hosts: &ViewHosts, csp: bool) {
    let uri = request.uri().map(|u| u.to_string()).unwrap_or_default();
    let asking = request.web_view().and_then(|view| {
        hosts
            .borrow()
            .iter()
            .find(|(v, _)| *v == view)
            .map(|(_, h)| h.clone())
    });
    match resolve(&uri, asking.as_deref(), roots) {
        Err(reason) => {
            log(format!("scheme deny {uri} ({reason})"));
            let mut error = glib::Error::new(gio::IOErrorEnum::PermissionDenied, &reason);
            request.finish_error(&mut error);
        }
        Ok(path) => {
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(e) => {
                    let mut error = glib::Error::new(gio::IOErrorEnum::Failed, &e.to_string());
                    request.finish_error(&mut error);
                    return;
                }
            };
            log(format!("scheme serve {uri}"));
            let length = bytes.len() as i64;
            let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(bytes));
            let response = webkit6::URISchemeResponse::new(&stream, length);
            response.set_content_type(content_type(&path));
            response.set_status(200, None);
            let headers = soup::MessageHeaders::new(soup::MessageHeadersType::Response);
            if csp {
                headers.append("Content-Security-Policy", &local_policy());
            }
            response.set_http_headers(headers);
            request.finish_with_response(&response);
        }
    }
}

fn host_of(uri: &str) -> Option<String> {
    glib::Uri::parse(uri, glib::UriFlags::NONE)
        .ok()
        .and_then(|u| u.host().map(|h| h.to_string()))
}

/// The #21 rule for leaving a page. Local: stay only inside its own folder
/// (and about:blank / about:srcdoc for frames). Website: stay on its host.
fn allowed(target: &str, own_scheme: &str, own_host: &str) -> bool {
    if target == "about:blank" || target == "about:srcdoc" {
        return true;
    }
    let scheme = target.split(':').next().unwrap_or("");
    let same_kind = match own_scheme {
        SCHEME => scheme == SCHEME,
        _ => scheme == "http" || scheme == "https",
    };
    same_kind && host_of(target).as_deref() == Some(own_host)
}

fn guard_navigation(view: &webkit6::WebView, home: String, guard: bool) {
    let own_scheme = home.split(':').next().unwrap_or("").to_string();
    let own_host = host_of(&home).unwrap_or_default();
    view.connect_decide_policy(move |_, decision, kind| {
        let kind_name = match kind {
            webkit6::PolicyDecisionType::NavigationAction => "navigation",
            webkit6::PolicyDecisionType::NewWindowAction => "new-window",
            webkit6::PolicyDecisionType::Response => {
                let response = decision
                    .downcast_ref::<webkit6::ResponsePolicyDecision>()
                    .unwrap();
                let uri = response.request().and_then(|r| r.uri()).unwrap_or_default();
                let main = response.is_main_frame_main_resource();
                // A navigation action does not say which frame it is for, so
                // a same-folder page is let through above and stopped here if
                // it would replace the main document. For local pages nothing
                // has left the machine yet: the scheme handler read a file.
                let leaves = guard
                    && main
                    && own_scheme == SCHEME
                    && uri.split('#').next() != Some(home.as_str());
                log(format!(
                    "policy response {uri} main-frame-main-resource={main} -> {}",
                    if leaves { "ignore (would open as its own page)" } else { "default" }
                ));
                if leaves {
                    decision.ignore();
                    return true;
                }
                return false;
            }
            _ => "other",
        };
        let navigation = decision
            .downcast_ref::<webkit6::NavigationPolicyDecision>()
            .unwrap();
        let Some(action) = navigation.navigation_action() else {
            return false;
        };
        let target = action
            .request()
            .and_then(|r| r.uri())
            .map(|u| u.to_string())
            .unwrap_or_default();
        let stay = kind == webkit6::PolicyDecisionType::NavigationAction
            && allowed(&target, &own_scheme, &own_host);
        let verdict = if !guard || stay { "use" } else { "ignore (would open in browser)" };
        log(format!(
            "policy {kind_name} {target} type={:?} redirect={} gesture={} frame={:?} -> {verdict}",
            action.navigation_type(),
            action.is_redirect(),
            action.is_user_gesture(),
            action.frame_name(),
        ));
        if !guard || stay {
            decision.use_();
        } else {
            decision.ignore();
        }
        true
    });
    view.connect_create(|_, action| {
        let action = action.clone();
        let target = action.request().and_then(|r| r.uri()).unwrap_or_default();
        log(format!("create-signal {target} -> no window"));
        None
    });
}

/// Run `script` in `world` (None is the page's own world) and hand back its
/// result as JSON.
fn probe(view: &webkit6::WebView, script: &str, world: Option<&str>, done: impl FnOnce(String) + 'static) {
    view.evaluate_javascript(script, world, None, None::<&gio::Cancellable>, move |result| {
        done(match result {
            Ok(value) => value.to_json(0).map(|s| s.to_string()).unwrap_or_else(|| "undefined".into()),
            Err(e) => format!("error: {e}"),
        })
    });
}

const READ_RESULTS: &str = "document.documentElement && document.documentElement.dataset.done === '1' ? document.getElementById('results').textContent : null";

/// Live descendants of this process and itself: pid, name, RSS and PSS in KiB.
fn process_tree() -> Vec<(u32, String, u64, Option<u64>)> {
    let me = std::process::id();
    let mut parents = HashMap::new();
    let mut names = HashMap::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let close = stat.rfind(')').unwrap();
        let name = stat[stat.find('(').unwrap() + 1..close].to_string();
        let ppid: u32 = stat[close + 2..].split(' ').nth(1).unwrap().parse().unwrap();
        parents.insert(pid, ppid);
        names.insert(pid, name);
    }
    let mut tree = Vec::new();
    for (&pid, name) in &names {
        let mut p = pid;
        let mut inside = pid == me;
        while !inside && p > 1 {
            p = *parents.get(&p).unwrap_or(&1);
            inside = p == me;
        }
        if !inside {
            continue;
        }
        let field = |file: &str, key: &str| -> Option<u64> {
            let text = std::fs::read_to_string(format!("/proc/{pid}/{file}")).ok()?;
            let line = text.lines().find(|l| l.starts_with(key))?;
            line.split_whitespace().nth(1)?.parse().ok()
        };
        let rss = field("status", "VmRSS:").unwrap_or(0);
        let pss = field("smaps_rollup", "Pss:");
        tree.push((pid, name.clone(), rss, pss));
    }
    tree.sort();
    tree
}

fn report_processes(label: &str) {
    let tree = process_tree();
    let mut rss = 0;
    let mut pss = 0;
    for (pid, name, r, p) in &tree {
        let p_text = p.map(|p| format!("{p}KiB")).unwrap_or("unreadable".into());
        log(format!("process {label} {pid} {name} rss={r}KiB pss={p_text}"));
        rss += r;
        pss += p.unwrap_or(*r);
    }
    log(format!(
        "memory {label} processes={} rss_total={}MiB pss_total={}MiB",
        tree.len(),
        rss / 1024,
        pss / 1024
    ));
}

struct Contexts {
    local: webkit6::WebContext,
    local_session: webkit6::NetworkSession,
    web: webkit6::WebContext,
    web_session: webkit6::NetworkSession,
    roots: Roots,
    hosts: ViewHosts,
}

fn make_contexts(csp: bool) -> Contexts {
    let roots: Roots = Rc::default();
    let hosts: ViewHosts = Rc::default();
    let local = webkit6::WebContext::new();
    let security = local.security_manager().unwrap();
    // PROTO_SKIP_SECURE and PROTO_SKIP_CORS show what each registration is for.
    if std::env::var_os("PROTO_SKIP_SECURE").is_none() {
        security.register_uri_scheme_as_secure(SCHEME);
    }
    if std::env::var_os("PROTO_SKIP_CORS").is_none() {
        security.register_uri_scheme_as_cors_enabled(SCHEME);
    }
    let (r, h) = (roots.clone(), hosts.clone());
    local.register_uri_scheme(SCHEME, move |request| serve_local(request, &r, &h, csp));
    Contexts {
        local,
        local_session: webkit6::NetworkSession::new_ephemeral(),
        web: webkit6::WebContext::new(),
        web_session: webkit6::NetworkSession::new_ephemeral(),
        roots,
        hosts,
    }
}

fn settings() -> webkit6::Settings {
    let settings = webkit6::Settings::new();
    settings.set_enable_javascript(true);
    settings.set_allow_file_access_from_file_urls(false);
    settings.set_allow_universal_access_from_file_urls(false);
    settings.set_enable_write_console_messages_to_stdout(true);
    settings.set_javascript_can_open_windows_automatically(
        POPUPS.load(std::sync::atomic::Ordering::Relaxed),
    );
    settings
}

/// One page in one window. Local pages go to the local context and session,
/// websites to the web ones.
fn open_view(app: &gtk::Application, c: &Contexts, target: &str, local: bool, guard: bool) -> webkit6::WebView {
    let manager = webkit6::UserContentManager::new();
    // Only the isolated world gets a way to talk to Limpid.
    manager.register_script_message_handler("limpid", Some(WORLD));
    manager.connect_script_message_received(Some("limpid"), |_, value| {
        log(format!("message-from-isolated-world {}", value.to_json(0).unwrap_or_default()));
    });
    let builder = webkit6::WebView::builder()
        .user_content_manager(&manager)
        .settings(&settings());
    let related = FIRST_LOCAL.with(|f| f.borrow().clone())
        .filter(|_| local && SHARE.load(std::sync::atomic::Ordering::Relaxed));
    let view = if let Some(first) = related {
        // A related view takes the first view's context, session and process.
        builder.related_view(&first).build()
    } else if local {
        let view = builder.web_context(&c.local).network_session(&c.local_session).build();
        FIRST_LOCAL.with(|f| {
            f.borrow_mut().get_or_insert(view.clone());
        });
        view
    } else {
        builder.web_context(&c.web).network_session(&c.web_session).build()
    };
    let uri = if local {
        let host = format!("p{}", c.roots.borrow().len());
        let path = Path::new(target).canonicalize().unwrap();
        let root = path.parent().unwrap().to_path_buf();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        c.roots.borrow_mut().insert(host.clone(), root);
        c.hosts.borrow_mut().push((view.clone(), host.clone()));
        format!("{SCHEME}://{host}/{name}")
    } else {
        target.to_string()
    };
    guard_navigation(&view, uri.clone(), guard);
    view.connect_web_process_terminated(|view, reason| {
        log(format!("web-process-terminated {:?} {reason:?}", view.uri()));
    });
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .default_width(900)
        .default_height(700)
        .child(&view)
        .build();
    window.connect_map(|window| {
        if FIRST_MAP.with(|f| f.replace(true)) {
            return;
        }
        log(format!("time first-window-mapped {}ms", since_start()));
        let Some(clock) = window.frame_clock() else {
            return;
        };
        let painted = Cell::new(false);
        clock.connect_after_paint(move |_| {
            if !painted.replace(true) {
                log(format!("time first-window-painted {}ms", since_start()));
            }
        });
    });
    window.present();
    view.load_uri(&uri);
    view
}

static START_NS: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
thread_local! {
    static FIRST_MAP: Cell<bool> = const { Cell::new(false) };
}

fn since_start() -> u128 {
    (now_ns() - START_NS.get().copied().unwrap_or(0)) / 1_000_000
}

fn main() {
    let options = parse_options();
    let start_ns = options.start_ns.unwrap_or_else(now_ns);
    START_NS.set(start_ns).unwrap();
    // The compositor puts windows of this class on a hidden workspace.
    glib::set_prgname(Some("limpid-test"));
    let app = gtk::Application::builder()
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let options = Rc::new(options);
    app.connect_activate(move |app| activate(app, options.clone(), start_ns));
    app.run_with_args(&["proto"]);
}

fn activate(app: &gtk::Application, options: Rc<Options>, start_ns: u128) {
    log(format!(
        "webkitgtk {}.{}.{} gtk {}.{}.{} mode={:?} csp={} guard={}",
        webkit6::functions::major_version(),
        webkit6::functions::minor_version(),
        webkit6::functions::micro_version(),
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version(),
        options.mode,
        options.csp,
        options.guard
    ));
    let c = Rc::new(make_contexts(options.csp));
    if let Some(decoy) = &options.decoy {
        // A folder that belongs to no open view.
        c.roots.borrow_mut().insert("p9".into(), decoy.canonicalize().unwrap());
    }
    let mut views = Vec::new();
    for file in &options.files {
        views.push(open_view(app, &c, &file.to_string_lossy(), true, options.guard));
    }
    for url in &options.urls {
        views.push(open_view(app, &c, url, false, options.guard));
    }
    let finished = Rc::new(Cell::new(0usize));
    for view in &views {
        let finished = finished.clone();
        let total = views.len();
        view.connect_load_changed(move |view, event| {
            if event != webkit6::LoadEvent::Finished {
                return;
            }
            log(format!("load-finished {:?}", view.uri()));
            finished.set(finished.get() + 1);
            if finished.get() == total {
                log(format!("time all-loads-finished {}ms", (now_ns() - start_ns) / 1_000_000));
            }
        });
    }
    let app = app.clone();
    glib::timeout_add_local_once(Duration::from_millis(options.timeout_ms), {
        let app = app.clone();
        move || {
            log("timeout");
            report_processes("at-timeout");
            app.quit();
        }
    });
    match options.mode {
        Mode::Probe => poll_results(app, views),
        Mode::Isolated => run_isolated(app, views[0].clone()),
        Mode::Separate => run_separate(app, c, views),
        Mode::Bench => run_bench(app, views, finished),
    }
}

fn poll_results(app: gtk::Application, views: Vec<webkit6::WebView>) {
    let done = Rc::new(Cell::new(0));
    let reported = Rc::new(RefCell::new(vec![false; views.len()]));
    glib::timeout_add_local(Duration::from_millis(200), move || {
        for (i, view) in views.iter().enumerate() {
            if reported.borrow()[i] {
                continue;
            }
            let (reported, done, app, total) = (reported.clone(), done.clone(), app.clone(), views.len());
            let uri = view.uri().unwrap_or_default();
            probe(view, READ_RESULTS, Some(WORLD), move |json| {
                if json == "null" || reported.borrow()[i] {
                    return;
                }
                reported.borrow_mut()[i] = true;
                log(format!("result {uri} {json}"));
                done.set(done.get() + 1);
                if done.get() == total {
                    report_processes("after-results");
                    app.quit();
                }
            });
        }
        glib::ControlFlow::Continue
    });
}

const ISOLATED_PROBE: &str = r#"(() => {
  window.limpidIsolated = 1;
  const result = {
    target_text: document.querySelector('#target').textContent,
    stringify: JSON.stringify({ a: 1 }),
    map: [1, 2].map((x) => x * 2).join(','),
    sees_page_secret: typeof window.pageSecret,
    has_own_handler: typeof window.webkit?.messageHandlers?.limpid?.postMessage,
  };
  try { window.webkit.messageHandlers.limpid.postMessage({ from: 'probe', target_text: result.target_text }); result.posted = true; } catch (e) { result.posted = 'threw ' + e.message; }
  const holder = {};
  holder.limpidResult = 'secret result';
  result.object_setter_trap_fired = 'stolen' in window;
  return result;
})()"#;

fn run_isolated(app: gtk::Application, view: webkit6::WebView) {
    let fired = Rc::new(Cell::new(false));
    view.connect_load_changed(move |view, event| {
        if event != webkit6::LoadEvent::Finished || fired.replace(true) {
            return;
        }
        probe(view, ISOLATED_PROBE, Some(WORLD), |json| log(format!("isolated-world {json}")));
        // Control: the same script in the page's own world.
        if !CONTROL.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        probe(view, ISOLATED_PROBE, None, |json| log(format!("main-world-control {json}")));
    });
    poll_results(app, vec![view]);
}

/// Views: [local file, website writer]. Then opens a reader of the website in
/// each session, then kills the local page's web process.
fn run_separate(app: gtk::Application, c: Rc<Contexts>, views: Vec<webkit6::WebView>) {
    let done = Rc::new(Cell::new(0));
    let stage = Rc::new(Cell::new(0));
    let reported = Rc::new(RefCell::new(HashMap::<String, bool>::new()));
    let readers: Rc<RefCell<Vec<webkit6::WebView>>> = Rc::default();
    glib::timeout_add_local(Duration::from_millis(250), move || {
        let mut all: Vec<(String, webkit6::WebView)> = vec![
            ("local".into(), views[0].clone()),
            ("web-writer".into(), views[1].clone()),
        ];
        for (i, r) in readers.borrow().iter().enumerate() {
            let label = if i == 0 { "reader-same-session" } else { "reader-local-session" };
            all.push((label.into(), r.clone()));
        }
        for (label, view) in &all {
            if reported.borrow().contains_key(label) {
                continue;
            }
            let (reported, done, label) = (reported.clone(), done.clone(), label.clone());
            probe(view, READ_RESULTS, Some(WORLD), move |json| {
                if json == "null" || reported.borrow().contains_key(&label) {
                    return;
                }
                reported.borrow_mut().insert(label.clone(), true);
                log(format!("result {label} {json}"));
                done.set(done.get() + 1);
            });
        }
        if stage.get() == 0 && done.get() == 2 {
            stage.set(1);
            report_processes("two-contexts");
            let writer_url = views[1].uri().unwrap().to_string();
            let reader_url = writer_url.replace("role=writer", "role=reader");
            // The writer's origin, once in the writer's session and once in
            // the local session.
            let same = webkit6::WebView::builder()
                .web_context(&c.web)
                .network_session(&c.web_session)
                .settings(&settings())
                .build();
            let other = webkit6::WebView::builder()
                .web_context(&c.local)
                .network_session(&c.local_session)
                .settings(&settings())
                .build();
            for v in [&same, &other] {
                v.connect_web_process_terminated(|view, reason| {
                    log(format!("web-process-terminated {:?} {reason:?}", view.uri()));
                });
                let window = gtk::ApplicationWindow::builder().application(&app).child(v).build();
                window.present();
                v.load_uri(&reader_url);
            }
            readers.borrow_mut().extend([same, other]);
        }
        if stage.get() == 1 && done.get() == 4 {
            stage.set(2);
            report_processes("four-views");
            log("terminating the local page's web process");
            views[0].terminate_web_process();
            let app = app.clone();
            let survivor = views[1].clone();
            glib::timeout_add_local_once(Duration::from_millis(500), move || {
                probe(&survivor, "location.href + ' still answers'", Some(WORLD), move |json| {
                    log(format!("website-after-local-killed {json}"));
                    report_processes("after-kill");
                    app.quit();
                });
            });
        }
        glib::ControlFlow::Continue
    });
}

fn run_bench(app: gtk::Application, views: Vec<webkit6::WebView>, finished: Rc<Cell<usize>>) {
    let total = views.len();
    let _ = views;
    glib::timeout_add_local(Duration::from_millis(50), move || {
        if finished.get() < total {
            return glib::ControlFlow::Continue;
        }
        let app = app.clone();
        glib::timeout_add_local_once(Duration::from_millis(2000), move || {
            report_processes("bench-settled");
            app.quit();
        });
        glib::ControlFlow::Break
    });
}
