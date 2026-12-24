use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// `/read` writes Markdown and meta only.
fn assert_no_html(cache_home: &Path) {
    let names: Vec<String> = fs::read_dir(cache_home.join("limpid"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!names.is_empty());
    assert!(
        names
            .iter()
            .all(|name| name.ends_with(".md") || name.ends_with(".meta.json")),
        "{names:?}"
    );
}

#[test]
fn feedback_reads_edit_only_journals_for_files_and_cached_agent_pages() {
    use limpid_core::replies::{FeedbackPage, replace_block_with_feedback};
    let root = std::env::temp_dir().join(format!("limpid-edits-cli-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    for agent in [false, true] {
        let dir = root.join(if agent { "agent" } else { "file" });
        fs::create_dir_all(&dir).unwrap();
        let markdown = dir.join("page.md");
        fs::write(&markdown, "old wording\n").unwrap();
        if agent {
            fs::write(markdown.with_extension("meta.json"), serde_json::json!({
                "agent": "codex", "session_id": "test", "turn_spec": "0", "source": null, "title": "Plan"
            }).to_string()).unwrap();
        }
        let request = FeedbackPage {
            path: markdown.clone(),
            source: (!agent).then(|| markdown.clone()),
            source_hash: None,
        };
        replace_block_with_feedback(&request, "old wording\n", 0..12, "new wording\n").unwrap();
        let run = |json: bool| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_limpid-core"));
            command.arg("feedback");
            if json {
                command.arg("--json");
            }
            command
                .arg(&markdown)
                .env(limpid_platform::dirs::CONFIG_HOME, &root)
                .env(limpid_platform::dirs::CACHE_HOME, &root)
                .output()
                .unwrap()
        };
        let output = run(false);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("User edits"), "{text}");
        assert!(text.contains("-old wording\n+new wording\n"), "{text}");
        let output = run(true);
        assert!(output.status.success());
        let saved: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(saved["edits"][0]["before"], "old wording\n");
        assert_eq!(saved["edits"][0]["after"], "new wording\n");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn pi_command_writes_page_and_metadata() {
    let temp = std::env::temp_dir().join(format!("limpid-pi-cli-{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_limpid-core"))
        .args(["pi", "0"])
        .env(limpid_platform::dirs::CACHE_HOME, &temp)
        .env(limpid_platform::dirs::CONFIG_HOME, &temp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = serde_json::json!({
        "model": "test",
        "session_id": "pi-1",
        "branch": [
            {"type": "message", "message": {"role": "user", "content": "pick"}},
            {"type": "message", "message": {"role": "assistant", "content": "## Questions\n\n1. Which?\n   - A"}}
        ]
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&input).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let path = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "## Questions\n\n1. Which?\n   - A"
    );
    assert_no_html(&temp);
    let mut meta = path.clone();
    meta.set_extension("meta.json");
    let meta: serde_json::Value = serde_json::from_slice(&fs::read(meta).unwrap()).unwrap();
    assert_eq!(meta["agent"], "pi");
    assert_eq!(meta["session_id"], "pi-1");
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn claude_read_uses_latest_completed_turn_and_ignores_read_invocation() {
    let temp = std::env::temp_dir().join(format!("limpid-claude-read-{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_limpid-core"))
        .args(["claude", "0"])
        .env(limpid_platform::dirs::CACHE_HOME, &temp)
        .env(limpid_platform::dirs::CONFIG_HOME, &temp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = serde_json::json!({
        "model": "opus",
        "session_id": "claude-1",
        "messages": [
            {"role": "user", "text": "first"},
            {"role": "assistant", "text": "first answer"},
            {"role": "user", "text": "second"},
            {"role": "assistant", "text": "working"},
            {"role": "user", "text": "", "toolResults": [{"text": "tool output"}]},
            {"role": "assistant", "text": "final answer"},
            {"role": "user", "text": "<command-name>/read</command-name><command-args>0</command-args>"}
        ]
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&input).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let page = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
    let markdown = fs::read_to_string(&page).unwrap();
    assert_eq!(markdown, "final answer");
    let mut meta_path = page;
    meta_path.set_extension("meta.json");
    let meta: serde_json::Value = serde_json::from_slice(&fs::read(meta_path).unwrap()).unwrap();
    assert_eq!(meta["agent"], "claude");
    assert_eq!(meta["session_id"], "claude-1");
    assert_eq!(meta["turn_spec"], "0");
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn claude_read_keeps_outcome_answer_before_background_agent_followup() {
    // The session.messages() view does not necessarily include background
    // notifications as user rows. These are separate visible assistant replies,
    // even though no human prompt separates the last two.
    let temp = std::env::temp_dir().join(format!("limpid-claude-followup-{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    let recorded = "The Replicate rulings are recorded and pushed.";
    let outcome = "## The problem `Outcome` solves\n\nValue, Failed and Absent.\n\n## Decisions for you\n\n1. Honest types?";
    let followup = "The Replicate drift trace is back. The four Outcome decisions from my last message are still waiting on you.";
    let mut input = serde_json::json!({
        "model": "opus",
        "session_id": "claude-background-followup",
        "messages": [
            {"role": "user", "text": "Record the Replicate rulings."},
            {"role": "assistant", "text": recorded},
            {"role": "user", "text": "Let's discuss Outcome typing now."},
            {"role": "assistant", "text": outcome},
            {"role": "user", "text": "<local-command-stdout>Settings dialog dismissed</local-command-stdout>"},
            {"role": "assistant", "text": "", "toolUses": [{"tool": "Bash"}]},
            {"role": "user", "text": "", "toolResults": [{"text": "follow-up task updated"}]},
            {"role": "assistant", "text": followup},
            {"role": "user", "text": "<command-name>/read</command-name><command-args>0</command-args>"}
        ]
    });
    for (spec, expected) in [
        ("0", followup),
        ("1", outcome),
        ("2", recorded),
        ("0..3", ""),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_limpid-core"))
            .args(["claude", spec])
            .env(limpid_platform::dirs::CACHE_HOME, &temp)
            .env(limpid_platform::dirs::CONFIG_HOME, &temp)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(&input).unwrap())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let page = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
        let markdown = fs::read_to_string(&page).unwrap();
        if spec == "0..3" {
            let positions = [recorded, outcome, followup].map(|text| markdown.find(text).unwrap());
            assert!(positions[0] < positions[1] && positions[1] < positions[2]);
        } else {
            assert_eq!(markdown, expected, "spec {spec}");
        }
        // Previous read invocations must not consume an index on later reads.
        input["messages"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "role": "user", "text": format!("/read {spec}")
            }));
    }
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn codex_command_selects_fixture_turn_and_records_source() {
    let temp = std::env::temp_dir().join(format!("limpid-codex-cli-{}", std::process::id()));
    let sessions = temp.join("sessions/2026/10/15");
    fs::create_dir_all(&sessions).unwrap();
    let source = sessions.join("rollout-2026-10-15T10-00-00-x.jsonl");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/codex/simple.jsonl"
        ),
        &source,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_limpid-core"))
        .args(["codex", "0"])
        .env("CODEX_HOME", &temp)
        .env("CODEX_THREAD_ID", "x")
        .env(limpid_platform::dirs::CACHE_HOME, &temp)
        .env(limpid_platform::dirs::CONFIG_HOME, &temp)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let path = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
    assert_no_html(&temp);
    let markdown = fs::read_to_string(&path).unwrap();
    assert!(markdown.contains("second answer"));
    assert!(!markdown.contains("first answer"));
    let mut meta = path.clone();
    meta.set_extension("meta.json");
    let meta: serde_json::Value = serde_json::from_slice(&fs::read(meta).unwrap()).unwrap();
    assert_eq!(meta["agent"], "codex");
    assert_eq!(meta["turn_spec"], "0");
    // As paths: the separators may differ on Windows.
    assert_eq!(PathBuf::from(meta["source"].as_str().unwrap()), source);
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn pi_page_path_is_stable_and_session_specific() {
    let temp = std::env::temp_dir().join(format!("limpid-identity-cli-{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    let run = |session: &str, extra: bool| -> PathBuf {
        let mut branch = vec![
            serde_json::json!({"type": "message", "message": {"role": "user", "content": "pick"}}),
            serde_json::json!({"type": "message", "message": {"role": "assistant", "content": "## Questions\n\n1. Which?\n   - A"}}),
        ];
        if extra {
            branch.push(serde_json::json!({"type": "message", "message": {"role": "user", "content": "again"}}));
            branch.push(serde_json::json!({"type": "message", "message": {"role": "assistant", "content": "## Questions\n\n1. Which?\n   - B"}}));
        }
        let input = serde_json::json!({"model": "test", "session_id": session, "branch": branch});
        let mut child = Command::new(env!("CARGO_BIN_EXE_limpid-core"))
            .args(["pi", "0"])
            .env(limpid_platform::dirs::CACHE_HOME, &temp)
            .env(limpid_platform::dirs::CONFIG_HOME, &temp)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&serde_json::to_vec(&input).unwrap())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
    };
    let first = run("s1", false);
    assert_eq!(first, run("s1", false));
    assert_ne!(first, run("s2", false));
    assert_ne!(first, run("s1", true));
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn feedback_reads_agent_pages_and_file_annotations() {
    let temp = std::env::temp_dir().join(format!("limpid-feedback-cli-{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    let page = temp.join("pi-abc.md");
    fs::write(&page, "# Plan\n").unwrap();
    fs::write(
        page.with_extension("replies.json"),
        r#"{"replies":{"q1":"SQLite"},"comments":{}}"#,
    )
    .unwrap();
    let mut meta = page.clone();
    meta.set_extension("meta.json");
    fs::write(
        &meta,
        serde_json::to_vec(&serde_json::json!({
            "agent": "pi",
            "session_id": "s1",
            "turn_spec": "2",
            "source": null,
            "title": "Plan",
        }))
        .unwrap(),
    )
    .unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_limpid-core"))
            .arg("feedback")
            .args(args)
            .env(limpid_platform::dirs::CACHE_HOME, &temp)
            .output()
            .unwrap()
    };
    let output = run(&[page.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "re: Plan (pi, turn 2)\nq1: SQLite"
    );
    let output = run(&["--json", page.to_str().unwrap()]);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["replies"]["q1"], "SQLite");

    let markdown = temp.join("notes.md");
    fs::write(
        &markdown,
        "Use the pool.\n\n<!-- limpid comment\nThis leaks.\n-->\n\n<!-- limpid reply q1\nPostgres\n-->\n",
    )
    .unwrap();
    let output = run(&[markdown.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("q1: Postgres"));
    assert!(text.contains("This leaks."));
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn feedback_resolves_sessions_and_reports_empty_and_unknown() {
    let temp = std::env::temp_dir().join(format!("limpid-feedback-session-{}", std::process::id()));
    let cache = temp.join("limpid");
    fs::create_dir_all(&cache).unwrap();
    for (name, spec) in [("pi-old", "0"), ("pi-new", "1")] {
        let meta = cache.join(format!("{name}.meta.json"));
        fs::write(
            &meta,
            serde_json::to_vec(&serde_json::json!({
                "agent": "pi",
                "session_id": "s1",
                "turn_spec": spec,
                "source": null,
                "title": name,
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(cache.join(format!("{name}.md")), "# Answer\n").unwrap();
        fs::write(
            cache.join(format!("{name}.replies.json")),
            br#"{"replies":{},"comments":{}}"#,
        )
        .unwrap();
    }
    let old = cache.join("pi-old.meta.json");
    let old_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    // Opened for writing: Windows refuses to set times through a read-only handle.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&old)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old_time))
        .unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_limpid-core"))
            .arg("feedback")
            .args(args)
            .env(limpid_platform::dirs::CACHE_HOME, &temp)
            .output()
            .unwrap()
    };
    let output = run(&["--session", "s1"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("No feedback"));
    let output = run(&["--session", "s1", "--spec", "0"]);
    assert!(String::from_utf8_lossy(&output.stdout).contains("pi-old"));
    let output = run(&["--session", "missing"]);
    assert!(!output.status.success());
    let output = run(&[cache.join("missing.md").to_str().unwrap()]);
    assert!(!output.status.success());
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn should_refuse_a_file_that_is_not_utf8_when_reading_its_blocks() {
    let temp = std::env::temp_dir().join(format!("limpid-utf8-cli-{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    let source = temp.join("invalid.md");
    fs::write(&source, b"# Title\n\xff").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_limpid-core"))
        .args(["page", "blocks"])
        .arg(&source)
        .env(limpid_platform::dirs::CACHE_HOME, &temp)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("UTF-8"));
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn should_print_a_usage_line_without_render_when_render_is_asked_for() {
    let output = Command::new(env!("CARGO_BIN_EXE_limpid-core"))
        .args(["render", "a.md"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("usage: limpid-core"), "{stderr}");
    assert!(!stderr.contains("render"), "{stderr}");
}

#[test]
fn should_print_view_saved_replies_when_pulling_feedback_for_an_agent_page() {
    let temp = std::env::temp_dir().join(format!("limpid-feedback-view-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(&temp).unwrap();
    fs::write(temp.join("claude-abc.md"), "# Q\n").unwrap();
    fs::write(
        temp.join("claude-abc.meta.json"),
        r#"{"agent":"claude","turn_spec":"2","title":"Pick a store"}"#,
    )
    .unwrap();
    fs::write(
        temp.join("claude-abc.replies.json"),
        r#"{"replies":{"q1":"SQLite"}}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_limpid-core"))
        .arg("feedback")
        .arg(temp.join("claude-abc.md"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("q1: SQLite"), "{stdout}");
    assert!(stdout.contains("Pick a store"), "{stdout}");
    fs::remove_dir_all(temp).unwrap();
}
