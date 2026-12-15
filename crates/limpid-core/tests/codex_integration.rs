#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

fn paths() -> limpid_core::paths::Paths {
    limpid_core::paths::Paths {
        home: limpid_platform::dirs::home(),
        config: limpid_platform::dirs::config(),
        cache: limpid_platform::dirs::cache(),
        data: limpid_platform::dirs::data(),
    }
}

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Harness {
    root: PathBuf,
    _serial: std::sync::MutexGuard<'static, ()>,
}
impl Harness {
    fn new(name: &str) -> Self {
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::path::Path::new("/tmp")
            .canonicalize()
            .unwrap()
            .join(format!("limpid-codex-{name}-{}", std::process::id()));
        fs::create_dir_all(root.join("bin")).unwrap();
        let executable = root.join("bin/limpid-core");
        fs::hard_link(env!("CARGO_BIN_EXE_limpid-core"), &executable)
            .or_else(|_| fs::copy(env!("CARGO_BIN_EXE_limpid-core"), &executable).map(|_| ()))
            .unwrap();
        fs::copy(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/codex/simple.jsonl"
            ),
            root.join("source.jsonl"),
        )
        .unwrap();
        Self {
            root,
            _serial: serial,
        }
    }
    fn script(&self, name: &str, body: &str) {
        let path = self.root.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn command(&self) -> Command {
        let mut cmd = Command::new(self.root.join("bin/limpid-core"));
        cmd.env(limpid_platform::dirs::CACHE_HOME, &self.root)
            .env(limpid_platform::dirs::CONFIG_HOME, &self.root)
            .env("CODEX_HOME", &self.root)
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CODEX_SESSION_ID")
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            )
            .env("LIMPID_TEST_ARGS", self.root.join("args"));
        cmd
    }
    fn hook(&self, prompt: &str, session: &str) -> Output {
        let event = json!({"hook_event_name":"UserPromptSubmit", "session_id":session,
            "transcript_path":self.root.join("source.jsonl"), "cwd": self.root, "prompt":prompt});
        let mut child = self
            .command()
            .arg("codex-hook")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

#[test]
fn hook_opens_exact_session_and_consumes_read_without_a_model() {
    let h = Harness::new("hook-open");
    h.script("limpid", "printf '%s\\n' \"$@\" > \"$LIMPID_TEST_ARGS\"");
    for (spec, expected) in [
        ("/read", "second answer"),
        ("$read", "second answer"),
        ("limpid-read", "second answer"),
        ("/read 1", "first answer"),
        ("/read 0..2", "first answer"),
    ] {
        let output = h.hook(spec, "x");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["decision"], "block");
        assert!(
            result["reason"].as_str().unwrap().contains("Opened Limpid"),
            "{result}"
        );
        let argv = fs::read_to_string(h.root.join("args")).unwrap();
        let mut argv = argv.lines();
        assert_eq!(argv.next(), Some("--source-backed"));
        let page = PathBuf::from(argv.next().unwrap());
        assert!(
            fs::read_to_string(page.with_extension("md"))
                .unwrap()
                .contains(expected)
        );
        let meta: Value =
            serde_json::from_slice(&fs::read(page.with_extension("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["session_id"], "x");
        assert_eq!(
            meta["source"],
            h.root.join("source.jsonl").to_str().unwrap()
        );
    }
}

#[test]
fn hook_ignores_normal_prompts_and_blocks_invalid_or_unreadable_requests() {
    let h = Harness::new("hook-failure");
    let normal = h.hook("Please read this code", "x");
    assert!(normal.status.success());
    assert!(normal.stdout.is_empty());
    for (prompt, session, reason) in [
        ("/read bad", "x", "Invalid argument"),
        ("/read 0 extra", "x", "usage:"),
        ("/read", "other-thread", "different session"),
    ] {
        let output = h.hook(prompt, session);
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["decision"], "block");
        assert!(
            result["reason"].as_str().unwrap().contains(reason),
            "{result}"
        );
    }
    h.script("limpid", "echo viewer-failed >&2\nexit 1");
    let output = h.hook("/read", "x");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(result["reason"].as_str().unwrap().contains("viewer-failed"));
    fs::remove_file(h.root.join("source.jsonl")).unwrap();
    let result: Value = serde_json::from_slice(&h.hook("/read", "x").stdout).unwrap();
    assert_eq!(result["decision"], "block");
    assert!(!h.root.join("args").exists());
}

#[test]
fn send_targets_page_session_and_reports_queue_and_resume_failures() {
    let h = Harness::new("send");
    // Shell syntax in feedback must remain literal argv data.
    let message = "q1: yes; $(touch SHOULD_NOT_EXIST)\ncomment: café";
    let run = || {
        let mut child = h
            .command()
            .arg("send")
            .env("LIMPID_AGENT", "codex")
            .env("LIMPID_SESSION", "page-thread")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(message.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    h.script("codex", "printf '%s\\n' \"$@\" > \"$LIMPID_TEST_ARGS\"");
    assert!(run().status.success());
    assert_eq!(
        fs::read_to_string(h.root.join("args")).unwrap(),
        format!("queue\n--thread\npage-thread\n--message\n{message}\n--resume\n")
    );
    h.script("codex", "echo 'warning: could not resume' >&2\nexit 0");
    let output = run();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("do not resend"));
    h.script("codex", "echo 'queue failed' >&2\nexit 1");
    assert!(!run().status.success());
    let mut child = h
        .command()
        .arg("send")
        .env("LIMPID_AGENT", "codex")
        .env_remove("LIMPID_SESSION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"answer").unwrap();
    assert!(!child.wait_with_output().unwrap().status.success());
}

#[test]
fn should_copy_to_the_clipboard_and_never_run_wezterm_when_sending_for_another_agent() {
    let h = Harness::new("send-clipboard");
    h.script("wezterm", "touch \"$LIMPID_TEST_ARGS.wezterm\"");
    h.script("fake-copy", "cat > \"$LIMPID_TEST_ARGS.clipboard\"");
    fs::create_dir_all(h.root.join("limpid")).unwrap();
    fs::write(
        h.root.join("limpid/config.toml"),
        "[clipboard]\ncopy = 'fake-copy'\n",
    )
    .unwrap();
    let mut child = h
        .command()
        .arg("send")
        .env("LIMPID_AGENT", "claude")
        .env("LIMPID_PANE", "3")
        .env("WEZTERM_PANE", "3")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"q1: yes").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(h.root.join("args.clipboard")).unwrap(),
        "q1: yes"
    );
    assert!(!h.root.join("args.wezterm").exists(), "wezterm was run");
}

#[test]
fn default_delivery_reaches_codex_and_preserves_explicit_clipboard_override() {
    const CHILD_ROOT: &str = "LIMPID_TEST_DELIVERY_ROOT";
    const MESSAGE: &str = "q1: yes; $(touch SHOULD_NOT_EXIST)\ncomment: café";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let request = limpid_core::replies::FeedbackPage {
            path: PathBuf::from(root).join("page.md"),
            source: None,
            source_hash: None,
        };
        let result = limpid_core::replies::deliver_or_wake(&paths(), &request, MESSAGE);
        if std::env::var_os("LIMPID_TEST_DELIVERY_ERROR").is_some() {
            let error = result.unwrap_err().to_string();
            assert!(error.contains("do not resend"), "{error}");
        } else {
            result.unwrap();
        }
        return;
    }

    let h = Harness::new("default-delivery");
    let page = h.root.join("page.md");
    fs::write(&page, "Response\n").unwrap();
    fs::write(
        page.with_extension("meta.json"),
        json!({"agent":"codex", "session_id":"page-thread", "turn_spec":"0"}).to_string(),
    )
    .unwrap();
    let saved = r#"{"replies":{"q1":"yes"},"comments":{}}"#;
    fs::write(page.with_extension("replies.json"), saved).unwrap();
    h.script("codex", "printf '%s\\n' \"$@\" > \"$LIMPID_TEST_ARGS\"");
    h.script("wl-copy", "cat > \"$LIMPID_TEST_CLIPBOARD\"");
    let run = |expect_error: bool| {
        let environment = h.command();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.current_dir(&h.root);
        for (key, value) in environment.get_envs() {
            match value {
                Some(value) => {
                    child.env(key, value);
                }
                None => {
                    child.env_remove(key);
                }
            }
        }
        child
            .args([
                "--exact",
                "default_delivery_reaches_codex_and_preserves_explicit_clipboard_override",
                "--nocapture",
            ])
            .env(CHILD_ROOT, &h.root)
            .env("CODEX_THREAD_ID", "unrelated-active-thread")
            .env("LIMPID_TEST_CLIPBOARD", h.root.join("clipboard"));
        if expect_error {
            child.env("LIMPID_TEST_DELIVERY_ERROR", "1");
        } else {
            child.env_remove("LIMPID_TEST_DELIVERY_ERROR");
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run(false);
    assert!(
        h.root.join("args").exists(),
        "default Codex delivery must queue feedback, rather than only copy it"
    );
    let message = limpid_core::replies::wake_message(&page, MESSAGE);
    assert_eq!(
        fs::read_to_string(h.root.join("args")).unwrap(),
        format!("queue\n--thread\npage-thread\n--message\n{message}\n--resume\n")
    );
    assert!(!h.root.join("clipboard").exists());

    fs::remove_file(h.root.join("args")).unwrap();
    fs::create_dir_all(h.root.join("limpid")).unwrap();
    fs::write(
        h.root.join("limpid/config.toml"),
        "[reply]\ncommand = 'wl-copy'\n",
    )
    .unwrap();
    run(false);
    assert!(
        !h.root.join("args").exists(),
        "explicit reply commands take precedence"
    );
    assert_eq!(
        fs::read_to_string(h.root.join("clipboard")).unwrap(),
        message
    );

    fs::write(
        h.root.join("limpid/config.toml"),
        "[editor]\ninit = 'clean'\n",
    )
    .unwrap();
    h.script("codex", "echo 'warning: could not resume' >&2\nexit 0");
    run(true);
    assert_eq!(
        fs::read_to_string(page.with_extension("replies.json")).unwrap(),
        saved
    );
    assert!(!h.root.join("SHOULD_NOT_EXIST").exists());
}

#[test]
fn directory_discovery_records_the_actual_session_and_explicit_missing_id_fails() {
    let h = Harness::new("identity");
    let sessions = h.root.join("sessions/2026/01/01");
    fs::create_dir_all(&sessions).unwrap();
    let source = fs::read_to_string(h.root.join("source.jsonl"))
        .unwrap()
        .replace("\"cwd\":\"/work\"", &format!("\"cwd\":{}", json!(h.root)));
    fs::write(sessions.join("rollout-date-x.jsonl"), source).unwrap();
    let output = h
        .command()
        .arg("codex")
        .current_dir(&h.root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let page = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
    let meta: Value =
        serde_json::from_slice(&fs::read(page.with_extension("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["session_id"], "x");
    assert!(
        !h.command()
            .args(["codex", "--session", "missing"])
            .current_dir(&h.root)
            .output()
            .unwrap()
            .status
            .success()
    );
}
