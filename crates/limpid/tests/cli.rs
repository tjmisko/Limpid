use limpid_shared::transport::{Handoff, Scheme, view_socket_path};
use limpid_platform::ipc;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    thread::JoinHandle,
    time::{Duration, Instant},
};

fn receive_view_handoff(runtime: &Path, scheme: Scheme) -> JoinHandle<Option<Handoff>> {
    listen_on(view_socket_path(runtime, scheme))
}

/// A fake viewer at `socket`: the first handoff it is sent within five
/// seconds, or `None`.
fn listen_on(socket: std::path::PathBuf) -> JoinHandle<Option<Handoff>> {
    let listener = ipc::bind(&socket).unwrap();
    let (found, handoff) = std::sync::mpsc::channel();
    // Left waiting in `accept` when the test ends; the process ends it.
    std::thread::spawn(move || {
        loop {
            let mut stream = listener.accept().expect("socket accept failed");
            // macOS refuses a timeout once the client has closed.
            let _ = ipc::set_read_timeout(&stream, Some(Duration::from_secs(1)));
            let mut bytes = Vec::new();
            let _ = stream.read_to_end(&mut bytes);
            // The launcher first connects only to see that the viewer is up.
            if bytes.is_empty() {
                continue;
            }
            let _ = found.send(serde_json::from_slice::<Handoff>(&bytes).unwrap());
            return;
        }
    });
    std::thread::spawn(move || handoff.recv_timeout(Duration::from_secs(5)).ok())
}

/// A directory to keep a test's sockets and files in, by its real path.
fn socket_root() -> std::path::PathBuf {
    limpid_platform::files::canonical(limpid_testkit::socket_root()).unwrap()
}

/// Whether something listens at `socket`.
fn listening(socket: &Path) -> bool {
    ipc::connect(socket).is_ok()
}

#[test]
fn markdown_open_hands_the_file_to_the_view() {
    let directory = socket_root()
        .join(format!(
            "limpid-front-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("notes.md");
    fs::write(
        &source,
        "# Notes\n\n## Questions\n\n1. Which?\n   - SQLite\n",
    )
    .unwrap();
    let receiver = receive_view_handoff(&directory, Scheme::Light);

    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .arg("--light")
        .arg(&source)
        .env(limpid_platform::dirs::RUNTIME_DIR, &directory)
        .env(limpid_platform::dirs::CACHE_HOME, &directory)
        .env(limpid_platform::dirs::CONFIG_HOME, &directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let request = receiver.join().unwrap().expect("no handoff received");
    assert_eq!(request.theme, Scheme::Light);
    assert_eq!(request.source, Some(limpid_platform::files::canonical(&source).unwrap()));
    assert!(request.source_hash.is_some());
    assert!(request.source_backed);
    assert_eq!(request.path, limpid_platform::files::canonical(&source).unwrap());
    assert_eq!(
        request.source_hash.as_deref(),
        Some(limpid_shared::replies::source_hash(&fs::read(&source).unwrap()).as_str())
    );

    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_hand_the_first_file_and_the_whole_argument_list_when_given_several() {
    let directory = std::env::temp_dir().join(format!(
        "limpid-args-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir_all(&directory).unwrap();
    let names = ["a.md", "b.md", "c.md"];
    for name in names {
        fs::write(directory.join(name), format!("# {name}\n")).unwrap();
    }
    let receiver = receive_view_handoff(&directory, Scheme::Dark);
    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .args(names.map(|name| directory.join(name)))
        .env(limpid_platform::dirs::RUNTIME_DIR, &directory)
        .env(limpid_platform::dirs::CACHE_HOME, &directory)
        .env(limpid_platform::dirs::CONFIG_HOME, &directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let request = receiver.join().unwrap().expect("no handoff received");
    let canonical = |name: &str| limpid_platform::files::canonical(&directory.join(name)).unwrap();
    assert_eq!(request.path, canonical("a.md"), "the first opens");
    assert_eq!(request.args, names.map(canonical).to_vec());
    fs::remove_dir_all(directory).unwrap();
}

/// Run `limpid` in `cwd` with `args` against a fake viewer socket in
/// `runtime`, and return the one frame the launcher sent it.
fn pick_frame(runtime: &Path, cwd: &Path, args: &[&str]) -> String {
    let listener = ipc::bind(&view_socket_path(runtime, Scheme::Dark)).unwrap();
    let frame = std::thread::spawn(move || {
        // The launcher first connects only to see that the viewer is up.
        loop {
            let mut stream = listener.accept().unwrap();
            // macOS refuses a timeout once the client has closed.
            let _ = ipc::set_read_timeout(&stream, Some(Duration::from_secs(2)));
            let mut bytes = String::new();
            stream.read_to_string(&mut bytes).unwrap();
            if !bytes.is_empty() {
                return bytes;
            }
        }
    });
    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .args(args)
        .current_dir(cwd)
        .env(limpid_platform::dirs::RUNTIME_DIR, runtime)
        .env(limpid_platform::dirs::CACHE_HOME, runtime)
        .env(limpid_platform::dirs::CONFIG_HOME, runtime)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    frame.join().unwrap()
}

fn scratch_dir(name: &str) -> std::path::PathBuf {
    // Under `/tmp`, not `temp_dir()`: the socket path must stay shorter than
    // `SUN_LEN`, and the macOS temporary directory alone uses half of it.
    let directory = limpid_testkit::socket_root().join(format!(
        "limpid-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    limpid_platform::files::canonical(&directory).unwrap()
}

#[test]
fn should_ask_the_view_for_a_picker_window_in_the_callers_directory_when_given_no_target() {
    let directory = scratch_dir("pick");
    let frame = pick_frame(&directory, &directory, &[]);
    let value: serde_json::Value = serde_json::from_str(frame.trim()).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"pick": true, "dir": directory}),
        "no picker process, no second window: one frame to the viewer"
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_ask_for_a_picker_over_that_directory_only_when_given_a_directory() {
    let directory = scratch_dir("pick-dir");
    let plans = directory.join("2026-11-25 - Sprint Master Plan");
    fs::create_dir_all(&plans).unwrap();
    let frame = pick_frame(&directory, &plans, &["."]);
    let value: serde_json::Value = serde_json::from_str(frame.trim()).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"pick": true, "dir": plans, "dir_only": true})
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_resolve_a_relative_directory_against_the_callers_directory() {
    let directory = scratch_dir("pick-relative");
    fs::create_dir_all(directory.join("notes/sub")).unwrap();
    let frame = pick_frame(&directory, &directory.join("notes"), &["sub/"]);
    let value: serde_json::Value = serde_json::from_str(frame.trim()).unwrap();
    assert_eq!(
        value["dir"],
        serde_json::json!(directory.join("notes").join("sub"))
    );
    assert_eq!(value["dir_only"], serde_json::json!(true));
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_send_the_callers_directory_with_a_file_it_opens() {
    let directory = scratch_dir("open-cwd");
    fs::write(directory.join("a.md"), "# A\n").unwrap();
    let frame = pick_frame(&directory, &directory, &["a.md"]);
    let handoff: Handoff = serde_json::from_str(frame.trim()).unwrap();
    assert_eq!(handoff.cwd.as_deref(), Some(directory.as_path()));
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_refuse_a_directory_among_several_targets() {
    let directory = scratch_dir("dir-among");
    fs::write(directory.join("a.md"), "# A\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .args([".", "a.md"])
        .current_dir(&directory)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("directory"), "{stderr}");
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_refuse_out_as_an_unknown_option_when_it_is_given() {
    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .args(["--out", "x", "a.md"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown option: --out"), "{stderr}");
}

#[test]
fn should_keep_feedback_in_the_sidecar_when_the_target_is_an_agent_page() {
    let directory = socket_root()
        .join(format!(
            "limpid-agent-route-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
    fs::create_dir_all(&directory).unwrap();
    let page = directory.join("claude-abc.md");
    fs::write(&page, "# Answer\n").unwrap();
    fs::write(
        directory.join("claude-abc.meta.json"),
        r#"{"agent":"claude"}"#,
    )
    .unwrap();
    let receiver = receive_view_handoff(&directory, Scheme::Dark);
    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .arg("--source-backed")
        .arg(&page)
        .env(limpid_platform::dirs::RUNTIME_DIR, &directory)
        .env(limpid_platform::dirs::CACHE_HOME, &directory)
        .env(limpid_platform::dirs::CONFIG_HOME, &directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let request = receiver.join().unwrap().expect("no handoff received");
    assert_eq!(
        request.path,
        limpid_platform::files::canonical(&directory.join("claude-abc.md")).unwrap()
    );
    assert_eq!(request.source, None, "replies go to the page's sidecar");
    assert!(request.source_backed);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn standard_input_opens_as_cached_markdown_in_the_view() {
    let directory = socket_root()
        .join(format!(
            "limpid-stdin-route-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
    fs::create_dir_all(&directory).unwrap();
    let receiver = receive_view_handoff(&directory, Scheme::Dark);
    let mut child = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .arg("-")
        .env(limpid_platform::dirs::RUNTIME_DIR, &directory)
        .env(limpid_platform::dirs::CACHE_HOME, &directory)
        .env(limpid_platform::dirs::CONFIG_HOME, &directory)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"# From a pipe\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    let request = receiver.join().unwrap().expect("no handoff received");
    assert_eq!(request.path.extension().unwrap(), "md");
    assert_eq!(
        fs::read_to_string(&request.path).unwrap(),
        "# From a pipe\n"
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_reject_the_viewer_flag_when_there_is_only_one_viewer() {
    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .args(["--viewer", "view", "x.md"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown option: --viewer"));
}

#[test]
fn should_refuse_html_and_point_at_a_browser_even_when_an_agent_page_is_beside_it() {
    for name in ["page.html", "page.htm", "PAGE.HTML"] {
        let directory = scratch_dir("plain-html");
        let page = directory.join(name);
        fs::write(&page, "<!doctype html><p>x</p>").unwrap();
        fs::write(page.with_extension("md"), "# x\n").unwrap();
        fs::write(page.with_extension("meta.json"), r#"{"agent":"claude"}"#).unwrap();
        for flags in [&[][..], &["--source-backed"], &["--separate"]] {
            let output = run_limpid_isolated(
                &directory,
                &directory,
                &[flags, &[page.to_str().unwrap()]].concat(),
            );
            assert_eq!(output.status.code(), Some(1), "{name} {flags:?}");
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                "limpid: Limpid reads Markdown; open HTML files in a browser\n",
                "{name} {flags:?}"
            );
        }
        assert!(
            !view_socket_path(&directory, Scheme::Dark).exists(),
            "no viewer is started for {name}"
        );
        fs::remove_dir_all(directory).unwrap();
    }
}

#[test]
fn should_refuse_plain_html_when_it_is_one_of_several_targets() {
    let directory = scratch_dir("plain-html-several");
    fs::write(directory.join("page.html"), "<p>x</p>").unwrap();
    fs::write(directory.join("a.md"), "# A\n").unwrap();
    let output = run_limpid_isolated(&directory, &directory, &["page.html", "a.md"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("open HTML files in a browser"), "{stderr}");
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_ignore_a_leftover_viewer_variable_when_opening_markdown() {
    // Under /tmp: a socket path has to fit in SUN_LEN, and macOS's own
    // temporary directory is too deep for that.
    let directory = socket_root()
        .join(format!("limpid-leftover-viewer-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("a.md");
    fs::write(&source, "# A\n").unwrap();
    let receiver = receive_view_handoff(&directory, Scheme::Dark);
    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .arg(&source)
        .env("LIMPID_VIEWER", "host")
        .env(limpid_platform::dirs::RUNTIME_DIR, &directory)
        .env(limpid_platform::dirs::CACHE_HOME, &directory)
        .env(limpid_platform::dirs::CONFIG_HOME, &directory)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let request = receiver.join().unwrap().expect("no handoff received");
    assert_eq!(request.path, limpid_platform::files::canonical(&source).unwrap());
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn missing_markdown_fails_fast() {
    let directory = socket_root()
        .join(format!("limpid-missing-{}", std::process::id()));
    fs::create_dir_all(&directory).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .arg(directory.join("nope.md"))
        .env(limpid_platform::dirs::CONFIG_HOME, &directory)
        .env(limpid_platform::dirs::CACHE_HOME, &directory)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Unix says "No such file", Windows "cannot find the file".
    let stderr = stderr.to_lowercase();
    assert!(
        stderr.contains("no such file") || stderr.contains("cannot find"),
        "{stderr}"
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_print_usage_when_help_is_asked_for() {
    let help = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("Usage: limpid"));
}

/// Windows always has a desktop to open a window on; Unix needs a display
/// server named in the environment.
fn display_available() -> bool {
    cfg!(windows)
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some()
}

/// `limpid-view` is built by the same workspace build; it sits beside
/// `limpid`, which is where the command looks for it.
fn sibling_view() -> Option<std::path::PathBuf> {
    let view = Path::new(env!("CARGO_BIN_EXE_limpid"))
        .with_file_name(format!("limpid-view{}", std::env::consts::EXE_SUFFIX));
    view.exists().then_some(view)
}

/// Asks a test view to exit when dropped, so a failed assertion does not
/// leave a window and a process behind. Harmless once the socket is gone.
struct CloseViewOnDrop(std::path::PathBuf);

impl Drop for CloseViewOnDrop {
    fn drop(&mut self) {
        if let Ok(mut stream) = ipc::connect(&self.0) {
            let _ = stream.write_all(b"{\"close\":true}\n");
        }
    }
}

#[test]
fn opening_markdown_starts_the_view_and_its_socket_when_a_display_exists() {
    if !display_available() || sibling_view().is_none() {
        return;
    }
    let runtime = socket_root()
        .join(format!("limpid-e2e-{}", std::process::id()));
    let _ = fs::remove_dir_all(&runtime);
    fs::create_dir_all(&runtime).unwrap();
    // The Wayland socket lives in the runtime directory the test replaces.
    #[cfg(unix)]
    if let (Some(display), Some(real)) = (
        std::env::var_os("WAYLAND_DISPLAY"),
        std::env::var_os(limpid_platform::dirs::RUNTIME_DIR),
    ) {
        let _ = std::os::unix::fs::symlink(Path::new(&real).join(&display), runtime.join(display));
    }
    let source = runtime.join("small.md");
    fs::write(&source, "# Small\n\nA paragraph.\n").unwrap();
    let _guard = CloseViewOnDrop(view_socket_path(&runtime, Scheme::Dark));
    let output = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .arg(&source)
        .env(limpid_platform::dirs::RUNTIME_DIR, &runtime)
        .env(limpid_platform::dirs::CACHE_HOME, &runtime)
        .env(limpid_platform::dirs::CONFIG_HOME, &runtime)
        .env(limpid_platform::dirs::DATA_HOME, &runtime)
        .env("LIMPID_WINDOW_CLASS", "limpid-test")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let socket = view_socket_path(&runtime, Scheme::Dark);
    assert!(listening(&socket), "the view should be listening");
    // Test-only close request: accepted because the class is set.
    let mut stream = ipc::connect(&socket).unwrap();
    stream.write_all(b"{\"close\":true}\n").unwrap();
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(5);
    while listening(&socket) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !listening(&socket),
        "the view should exit and stop listening"
    );
    // On Unix the socket is a file, which the view removes as it goes.
    #[cfg(unix)]
    assert!(!socket.exists(), "the view should remove its socket");
    let _ = fs::remove_dir_all(runtime);
}

#[test]
fn should_prune_old_stdin_pages_when_more_than_fifty_exist() {
    let directory = socket_root()
        .join(format!("limpid-stdin-prune-{}", std::process::id()));
    let cache = directory.join("limpid");
    fs::create_dir_all(&cache).unwrap();
    for index in 0..60 {
        let path = cache.join(format!("stdin-old-{index:02}.md"));
        fs::write(&path, "old").unwrap();
        let age = Duration::from_secs(1000 + index);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - age)
            .unwrap();
    }
    let receiver = receive_view_handoff(&directory, Scheme::Dark);
    let mut child = Command::new(env!("CARGO_BIN_EXE_limpid"))
        .arg("-")
        .env(limpid_platform::dirs::RUNTIME_DIR, &directory)
        .env(limpid_platform::dirs::CACHE_HOME, &directory)
        .env(limpid_platform::dirs::CONFIG_HOME, &directory)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"# new\n").unwrap();
    assert!(child.wait().unwrap().success());
    let request = receiver.join().unwrap().expect("no handoff received");
    let remaining = fs::read_dir(&cache)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("stdin-"))
        .count();
    assert_eq!(remaining, 50);
    assert!(request.path.exists());
    fs::remove_dir_all(directory).unwrap();
}

/// A one-turn index as `limpid-core claude-index` writes it.
fn write_turn_index(path: &Path) {
    let index = limpid_shared::turn_index::TurnIndex {
        agent: "claude".into(),
        session_id: Some("session-1".into()),
        model: None,
        feedback_sock: None,
        cwd: None,
        source: None,
        created_at: "2026-11-28T21:04:11Z".into(),
        turns: vec![limpid_shared::turn_index::IndexedTurn {
            rel: 0,
            ordinal: 1,
            at: None,
            prompt: "What?".into(),
            response: "This.".into(),
            title: "This.".into(),
            chars: 5,
        }],
    };
    fs::write(path, serde_json::to_vec(&index).unwrap()).unwrap();
}

/// `limpid` with `args` in `cwd`, with every directory it could touch
/// pointed at `scratch`.
fn run_limpid_isolated(scratch: &Path, cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_limpid"))
        .args(args)
        .current_dir(cwd)
        .env(limpid_platform::dirs::RUNTIME_DIR, scratch)
        .env(limpid_platform::dirs::CACHE_HOME, scratch)
        .env(limpid_platform::dirs::CONFIG_HOME, scratch)
        .env(limpid_platform::dirs::DATA_HOME, scratch)
        .env(limpid_platform::dirs::HOME, scratch)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Run `limpid` isolated in `scratch` against a fake viewer socket for
/// `scheme`, and return the one frame the launcher sent it.
fn isolated_frame(scratch: &Path, scheme: Scheme, args: &[&str]) -> serde_json::Value {
    let listener = ipc::bind(&view_socket_path(scratch, scheme)).unwrap();
    let receiver = std::thread::spawn(move || {
        // The launcher first connects only to see that the viewer is up.
        loop {
            let mut stream = listener.accept().unwrap();
            // macOS refuses a timeout once the client has closed.
            let _ = ipc::set_read_timeout(&stream, Some(Duration::from_secs(2)));
            let mut bytes = String::new();
            stream.read_to_string(&mut bytes).unwrap();
            if !bytes.is_empty() {
                return bytes;
            }
        }
    });
    let output = run_limpid_isolated(scratch, scratch, args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_str(receiver.join().unwrap().trim()).unwrap()
}

#[test]
fn should_send_a_pick_frame_with_turns_when_limpid_turns_is_given() {
    let directory = scratch_dir("pick-turns");
    write_turn_index(&directory.join("claude-ab-index.json"));
    let frame = isolated_frame(
        &directory,
        Scheme::Dark,
        &["--turns", "claude-ab-index.json"],
    );
    assert_eq!(
        frame,
        serde_json::json!({"pick": true, "turns": directory.join("claude-ab-index.json")}),
        "one pick frame, with a relative index sent as an absolute path"
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_fail_with_a_plain_message_when_the_turns_index_file_is_missing() {
    let directory = scratch_dir("turns-missing");
    let output = run_limpid_isolated(&directory, &directory, &["--turns", "absent-index.json"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("limpid: cannot read turn index absent-index.json"),
        "{stderr}"
    );
    assert!(
        !view_socket_path(&directory, Scheme::Dark).exists(),
        "no viewer is started for a missing index"
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_fail_with_a_plain_message_when_the_turns_index_is_malformed() {
    let directory = scratch_dir("turns-malformed");
    fs::write(directory.join("index.json"), "{not json").unwrap();
    let output = run_limpid_isolated(&directory, &directory, &["--turns", "index.json"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("malformed turn index"), "{stderr}");
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_reject_turns_combined_with_a_file_target() {
    let directory = scratch_dir("turns-target");
    write_turn_index(&directory.join("index.json"));
    fs::write(directory.join("a.md"), "# A\n").unwrap();
    for args in [
        &["--turns", "index.json", "a.md"][..],
        &["a.md", "--turns", "index.json"],
    ] {
        let output = run_limpid_isolated(&directory, &directory, args);
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("--turns"), "{args:?}: {stderr}");
        assert!(stderr.contains("usage"), "{args:?}: {stderr}");
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_reject_turns_combined_with_separate_or_given_twice() {
    let directory = scratch_dir("turns-conflicts");
    write_turn_index(&directory.join("index.json"));
    for (args, expected) in [
        (&["--turns", "index.json", "--separate"][..], "--separate"),
        (
            &["--turns", "index.json", "--turns", "index.json"],
            "one turn index",
        ),
        (&["--turns"], "requires a turn index"),
    ] {
        let output = run_limpid_isolated(&directory, &directory, args);
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn should_send_turns_on_the_light_socket_when_light_is_given() {
    let directory = scratch_dir("turns-light");
    write_turn_index(&directory.join("index.json"));
    let frame = isolated_frame(
        &directory,
        Scheme::Light,
        &["--light", "--turns", "index.json"],
    );
    assert_eq!(
        frame["turns"],
        serde_json::json!(directory.join("index.json"))
    );
    fs::remove_dir_all(directory).unwrap();
}
