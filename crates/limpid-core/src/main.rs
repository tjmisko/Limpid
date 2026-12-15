mod page_cmd;

use limpid_core::{
    AGENT_INSTRUCTIONS,
    agent_page::{self, PageMeta},
    page_meta::is_agent_page,
    paths::Paths,
};
use serde_json::Value;
use std::{
    error::Error,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    if let Err(error) = run() {
        eprintln!("limpid-core: {error}");
        std::process::exit(1);
    }
}

fn paths() -> Paths {
    Paths {
        home: limpid_platform::dirs::home(),
        config: limpid_platform::dirs::config(),
        cache: limpid_platform::dirs::cache(),
        data: limpid_platform::dirs::data(),
    }
}

fn load_settings(paths: &Paths) -> Result<limpid_core::settings::Settings, Box<dyn Error>> {
    let settings = match paths.config_dir() {
        Some(dir) => limpid_core::settings::Settings::load_from(&dir)?,
        None => Default::default(),
    };
    settings.clipboard.apply();
    Ok(settings)
}

fn run() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let paths = paths();
    match args.first().and_then(|arg| arg.to_str()) {
        Some("instructions") if args.len() == 1 => println!("{AGENT_INSTRUCTIONS}"),
        Some("send") if args.len() == 1 => send()?,
        Some("feedback") => feedback(&args[1..], &paths)?,
        Some("codex") => codex(&args[1..], &paths)?,
        Some("codex-hook") if args.len() == 1 => codex_hook()?,
        Some("claude") if args.len() <= 2 => stdin_agent(
            "claude",
            args.get(1).and_then(|arg| arg.to_str()).unwrap_or(""),
            &paths,
        )?,
        Some("claude-index") if args.len() == 1 => agent_index("claude", &paths)?,
        Some("pi") if args.len() <= 2 => stdin_agent(
            "pi",
            args.get(1).and_then(|arg| arg.to_str()).unwrap_or(""),
            &paths,
        )?,
        Some("transcript") => transcript(&args[1..], &paths)?,
        Some("grammars") => grammars(&args[1..], &paths)?,
        Some("math") => math(&args[1..], &paths)?,
        Some("page") => page_cmd::run(&args[1..], &paths)?,
        Some("unsent") => unsent(&args[1..], &paths)?,
        Some("undeliver") => undeliver(&args[1..], &paths)?,
        Some("listen") => listen(&args[1..])?,
        Some("ack") => ack(&args[1..])?,
        Some("clipboard") if args.len() == 2 && args[1] == "image" => clipboard_image()?,
        _ => {
            return Err(
                "usage: limpid-core math FILE.md [--json] | claude [spec] | claude-index | codex [spec] [--session ID] [--transcript PATH] | codex-hook | pi [spec] | transcript AGENT PATH|- [spec] [--feedback-sock PATH] | feedback [--json] [--session ID [--spec S]] [PAGE] | grammars list|sync | instructions | send | page blocks|save|edit-block|review|deliver|send|close|export PAGE [FILE] | unsent [--json] [--all] | undeliver PAGE --reason TEXT | listen SOCKET | ack SOCKET ID 0|1 [queued] | clipboard image".into(),
            );
        }
    }
    Ok(())
}

// A clipboard image saved to a private file; prints its path.
const PASTE_IMAGE: &str = r#"
if [ -n "$WAYLAND_DISPLAY" ] && command -v wl-paste >/dev/null; then
  types=$(wl-paste --list-types) || exit 1; get() { wl-paste --no-newline --type "$1"; }
elif [ -n "$DISPLAY" ] && command -v xclip >/dev/null; then
  types=$(xclip -selection clipboard -o -t TARGETS) || exit 1; get() { xclip -selection clipboard -o -t "$1"; }
else exit 1; fi
for pair in image/png:png image/jpeg:jpg image/webp:webp image/gif:gif image/bmp:bmp image/tiff:tiff; do
  mime=${pair%%:*}
  printf '%s\n' "$types" | grep -qx "$mime" || continue
  dir=$(mktemp -d "${TMPDIR:-/tmp}/limpid-clipboard-XXXXXX") || exit 1
  file="$dir/screenshot.${pair##*:}"
  (umask 077; get "$mime" > "$file") && [ -s "$file" ] && { echo "$file"; exit 0; }
  rm -rf "$dir"; exit 1
done
exit 1"#;

fn clipboard_image() -> Result<(), Box<dyn Error>> {
    let output = limpid_platform::shell(PASTE_IMAGE).output()?;
    let path = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || path.trim().is_empty() {
        return Err("could not read clipboard image".into());
    }
    println!("{}", path.trim());
    Ok(())
}

fn math(args: &[std::ffi::OsString], paths: &Paths) -> Result<(), Box<dyn Error>> {
    let mut json = false;
    let mut file = None;
    for arg in args {
        match arg.to_str() {
            Some("--json") => json = true,
            Some(option) if option.starts_with("--") => {
                return Err(format!("unknown option: {option}").into());
            }
            _ if file.is_some() => return Err("only one file is allowed".into()),
            _ => file = Some(PathBuf::from(arg)),
        }
    }
    let file = file.ok_or("usage: limpid-core math FILE.md [--json]")?;
    let source = std::fs::read_to_string(&file)?;
    let settings = load_math_settings(paths)?;
    settings.validate()?;
    let formulas = limpid_core::math::collect(&source);
    let report = limpid_core::math::render_missing(paths, &formulas, &settings);
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!(
            "{} formulas: {} rendered, {} cached, {} failed",
            formulas.len(),
            report.rendered,
            report.cached,
            report.failed.len()
        );
        for (hash, reason) in &report.failed {
            eprintln!("{hash}: {reason}");
        }
    }
    if report.failed.is_empty() {
        return Ok(());
    }
    std::process::exit(2);
}

fn load_math_settings(paths: &Paths) -> Result<limpid_core::math::MathSettings, Box<dyn Error>> {
    let dir = paths.config_dir().ok_or("a config directory is required")?;
    match std::fs::read_to_string(dir.join("config.toml")) {
        Ok(source) => Ok(limpid_core::math::MathSettings::from_config_source(
            &source,
        )?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(error) => Err(Box::new(error)),
    }
}

fn grammars(args: &[std::ffi::OsString], paths: &Paths) -> Result<(), Box<dyn Error>> {
    let data = paths.data_dir().ok_or("a data directory is required")?;
    let directory = limpid_core::grammars::grammar_dir(&data);
    match args.first().and_then(|arg| arg.to_str()) {
        Some("list") if args.len() == 1 => {
            print!("{}", limpid_core::grammars::list(&directory)?)
        }
        Some("sync") if args.len() == 1 => {
            let settings = load_settings(paths)?;
            limpid_core::grammars::sync(&settings.highlight.grammars, &directory)?;
        }
        Some("generate") if args.len() == 3 => {
            let source = std::fs::read_to_string(&args[1])?;
            let catalog = limpid_core::grammars::generate(&source)?;
            std::fs::write(&args[2], toml::to_string_pretty(&catalog)?)?;
        }
        _ => {
            return Err(
                "usage: limpid-core grammars list | sync | generate HELIX_LANGUAGES_TOML OUTPUT"
                    .into(),
            );
        }
    }
    Ok(())
}

fn codex(args: &[std::ffi::OsString], paths: &Paths) -> Result<(), Box<dyn Error>> {
    let mut spec = None;
    let mut transcript = None;
    let mut thread = std::env::var("CODEX_THREAD_ID")
        .ok()
        .or_else(|| std::env::var("CODEX_SESSION_ID").ok())
        .filter(|id| !id.is_empty());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--session") => {
                thread = Some(
                    args.next()
                        .and_then(|v| v.to_str())
                        .filter(|v| !v.is_empty())
                        .ok_or("--session requires a session ID")?
                        .to_owned(),
                );
            }
            Some("--transcript") => {
                transcript = Some(PathBuf::from(
                    args.next().ok_or("--transcript requires a path")?,
                ))
            }
            Some(value) if !value.starts_with('-') && spec.is_none() => {
                spec = Some(value.to_owned())
            }
            _ => {
                return Err(
                    "usage: limpid-core codex [spec] [--session ID] [--transcript PATH]".into(),
                );
            }
        }
    }
    let spec = spec.as_deref().unwrap_or("0");
    let home = paths.home.as_ref().ok_or("HOME is required")?;
    let root = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"))
        .join("sessions");
    let source = match transcript {
        Some(path) => path,
        None => {
            limpid_core::codex::find_rollout(&root, thread.as_deref(), &std::env::current_dir()?)
                .ok_or("no Codex rollout found for this session or directory")?
        }
    };
    let input = std::fs::read_to_string(&source)?;
    let identity = input
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|record| record["type"] == "session_meta")
        .and_then(|record| {
            record
                .pointer("/payload/id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .ok_or("Codex transcript has no session identity")?;
    if thread.as_ref().is_some_and(|id| id != &identity) {
        return Err("Codex transcript belongs to a different session".into());
    }
    let turns = limpid_core::codex::parse_rollout(&input);
    let cwd = limpid_core::page_meta::transcript_context(&source).0;
    write_agent_page(
        "codex",
        &turns.turns,
        spec,
        Some(identity),
        Some(source),
        None,
        cwd,
        paths,
    )
}

/// A read request is handled locally, then blocked before model generation.
/// Errors also block: a failed reader must never turn /read into a model task.
fn codex_hook() -> Result<(), Box<dyn Error>> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let event: Value = serde_json::from_str(&input)?;
    if event["hook_event_name"] != "UserPromptSubmit" {
        return Ok(());
    }
    let prompt = event["prompt"].as_str().unwrap_or("").trim();
    let mut words = prompt.split_whitespace();
    if !matches!(
        words.next(),
        Some("/read" | "/limpid-read" | "$read" | "limpid-read")
    ) {
        return Ok(());
    }
    let result = (|| -> Result<String, Box<dyn Error>> {
        let spec = words.next().unwrap_or("0");
        if words.next().is_some() {
            return Err("usage: /read [0 | 0..2 | 1..=3 | 2.. | ..4]".into());
        }
        limpid_core::spec::parse(spec)?;
        let session = event["session_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("Codex hook has no session ID")?;
        let source = event["transcript_path"]
            .as_str()
            .filter(|path| !path.is_empty())
            .ok_or("Codex hook has no transcript path; paginated history is not supported yet")?;
        let executable = std::env::current_exe()?;
        let mut render = Command::new(&executable);
        render.args(["codex", spec, "--session", session, "--transcript", source]);
        if let Some(cwd) = event["cwd"].as_str() {
            render.current_dir(cwd);
        }
        let output = render.output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr)
                .trim()
                .to_owned()
                .into());
        }
        let page = String::from_utf8(output.stdout)?.trim().to_owned();
        if page.is_empty() {
            return Err("limpid-core returned no page".into());
        }
        let sibling = executable.with_file_name("limpid");
        let viewer = if sibling.is_file() {
            sibling
        } else {
            PathBuf::from("limpid")
        };
        let opened = Command::new(viewer)
            .args(["--source-backed", &page])
            .output()?;
        if !opened.status.success() {
            return Err(format!(
                "could not open Limpid: {}",
                String::from_utf8_lossy(&opened.stderr).trim()
            )
            .into());
        }
        Ok(format!(
            "Opened Limpid: {page}. :wq sends feedback to this conversation."
        ))
    })();
    let reason = result.unwrap_or_else(|error| format!("Limpid: {error}"));
    println!(
        "{}",
        serde_json::json!({"decision": "block", "reason": reason})
    );
    Ok(())
}

fn stdin_agent(agent: &'static str, spec: &str, paths: &Paths) -> Result<(), Box<dyn Error>> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let value: Value = serde_json::from_str(&input)?;
    let session = value
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let source = value
        .get("source")
        .or_else(|| value.get("transcript_path"))
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let feedback_sock = value
        .get("feedback_sock")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let turns = match agent {
        "pi" => limpid_core::pi::parse_branch(
            value
                .get("branch")
                .and_then(Value::as_array)
                .ok_or("pi input requires a branch array")?,
        ),
        "claude" => {
            if let Some(response) = value.get("last_assistant_message").and_then(Value::as_str) {
                vec![limpid_core::codex::Turn {
                    prompt: String::new(),
                    response: response.to_owned(),
                    at: None,
                }]
            } else {
                claude_message_turns(&value)?
            }
        }
        _ => return Err("unsupported agent".into()),
    };
    // The hook runs in the agent's working directory unless it says otherwise.
    let cwd = value
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|dir| dir.to_string_lossy().into_owned())
        });
    write_agent_page(
        agent,
        &turns,
        spec,
        session,
        source,
        feedback_sock,
        cwd,
        paths,
    )
}

/// Turns from the `messages` rows the Claude Code plugin sends on stdin. They
/// carry no times.
fn claude_message_turns(value: &Value) -> Result<Vec<limpid_core::codex::Turn>, Box<dyn Error>> {
    let messages = value
        .get("messages")
        .and_then(Value::as_array)
        .ok_or("claude input requires a messages array or last_assistant_message")?;
    let messages = messages
        .iter()
        .filter_map(|message| {
            let role = match message.get("role")?.as_str()? {
                "user" => limpid_core::claude::Role::User,
                "assistant" => limpid_core::claude::Role::Assistant,
                _ => return None,
            };
            Some(limpid_core::claude::Message {
                role,
                text: message.get("text")?.as_str()?,
            })
        })
        .collect::<Vec<_>>();
    Ok(limpid_core::claude::collect_turns(&messages))
}

/// `/read ?`: index every response of the session for the turn picker and
/// print the index's path. Reads the same stdin as `limpid-core claude`.
fn agent_index(agent: &'static str, paths: &Paths) -> Result<(), Box<dyn Error>> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let value: Value = serde_json::from_str(&input)?;
    let path = write_agent_index(agent, &value, paths)?;
    println!("{}", path.display());
    Ok(())
}

/// The session's transcript when one is found, because only it has times;
/// else the stdin `messages`.
fn write_agent_index(
    agent: &'static str,
    value: &Value,
    paths: &Paths,
) -> Result<PathBuf, Box<dyn Error>> {
    if agent != "claude" {
        return Err(format!("{agent}-index is not supported yet").into());
    }
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let session = text("session_id");
    let transcript = paths
        .home
        .as_deref()
        .zip(session.as_deref())
        .and_then(|(home, session)| limpid_core::page_meta::find_claude_transcript(home, session));
    let parsed = transcript
        .as_deref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|input| limpid_core::claude::parse_transcript(&input))
        .filter(|(turns, _, _)| !turns.is_empty());
    let (turns, transcript_model, source) = match parsed {
        Some((turns, _, model)) => (turns, model, transcript),
        None => (claude_message_turns(value)?, None, None),
    };
    // The hook runs in the agent's working directory unless it says otherwise.
    let cwd = text("cwd").or_else(|| {
        std::env::current_dir()
            .ok()
            .map(|dir| dir.to_string_lossy().into_owned())
    });
    let index = limpid_core::turn_index::TurnIndex {
        agent: agent.to_owned(),
        session_id: session,
        model: text("model").or(transcript_model),
        feedback_sock: text("feedback_sock"),
        cwd,
        source,
        created_at: limpid_core::turn_index::utc_timestamp(std::time::SystemTime::now()),
        turns: limpid_core::turn_index::index_turns(&turns),
    };
    index.write(paths)
}

/// Render from a transcript on disk, for readers outside the agent (herdr).
/// `-` reads it from stdin.
fn transcript(args: &[std::ffi::OsString], paths: &Paths) -> Result<(), Box<dyn Error>> {
    const USAGE: &str = "usage: limpid-core transcript pi|claude|codex|opencode PATH|- [spec] [--feedback-sock PATH]";
    let mut positional = Vec::new();
    let mut feedback_sock = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--feedback-sock" {
            feedback_sock = Some(
                args.next()
                    .and_then(|v| v.to_str())
                    .ok_or(USAGE)?
                    .to_owned(),
            );
        } else {
            positional.push(arg.to_str().ok_or(USAGE)?);
        }
    }
    let (agent, path, spec) = match positional[..] {
        [agent, path] => (agent, path, "0"),
        [agent, path, spec] => (agent, path, spec),
        _ => return Err(USAGE.into()),
    };
    limpid_core::spec::parse(spec)?;
    let (input, source) = if path == "-" {
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input)?;
        (input, None)
    } else {
        (std::fs::read_to_string(path)?, Some(PathBuf::from(path)))
    };
    type Parsed = (
        Vec<limpid_core::codex::Turn>,
        Option<String>,
        Option<String>,
    );
    let without_model = |(turns, session, _): Parsed| (turns, session);
    let (agent, (turns, session)): (&'static str, _) = match agent {
        "pi" => ("pi", without_model(limpid_core::pi::parse_session(&input))),
        "claude" => (
            "claude",
            without_model(limpid_core::claude::parse_transcript(&input)),
        ),
        "opencode" => (
            "opencode",
            without_model(limpid_core::opencode::parse_export(&input)?),
        ),
        "codex" => {
            let parsed = limpid_core::codex::parse_rollout(&input);
            let session = input
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|record| record["type"] == "session_meta")
                .and_then(|record| record.pointer("/payload/id")?.as_str().map(str::to_owned));
            ("codex", (parsed.turns, session))
        }
        _ => return Err(USAGE.into()),
    };
    let cwd = source
        .as_deref()
        .and_then(|path| limpid_core::page_meta::transcript_context(path).0);
    write_agent_page(
        agent,
        &turns,
        spec,
        session,
        source,
        feedback_sock,
        cwd,
        paths,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_agent_page(
    agent: &'static str,
    turns: &[limpid_core::codex::Turn],
    spec: &str,
    session_id: Option<String>,
    source: Option<PathBuf>,
    feedback_sock: Option<String>,
    cwd: Option<String>,
    paths: &Paths,
) -> Result<(), Box<dyn Error>> {
    load_settings(paths)?;
    let destination = agent_page::write_page(
        turns,
        spec,
        agent_page::PageSession {
            agent,
            session_id,
            source,
            feedback_sock,
            cwd,
        },
        paths,
    )?;
    println!("{}", destination.display());
    agent_page::prune_pages(&cache_dir(paths)?, &destination)?;
    Ok(())
}

fn send() -> Result<(), Box<dyn Error>> {
    let mut message = String::new();
    std::io::stdin().read_to_string(&mut message)?;
    let message = message.trim_end_matches(['\r', '\n']);
    if message.is_empty() {
        return Err("reply message is empty".into());
    }
    if std::env::var("LIMPID_AGENT").as_deref() == Ok("codex") {
        let session = std::env::var("LIMPID_SESSION")
            .ok()
            .filter(|id| !id.is_empty())
            .ok_or("Codex feedback has no session ID")?;
        let output = Command::new("codex")
            .args([
                "queue",
                "--thread",
                &session,
                "--message",
                message,
                "--resume",
            ])
            .output()?;
        // queue can return success when resume fails. Keep that failure visible;
        // do not retry automatically because the message may already be queued.
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() || stderr.to_ascii_lowercase().contains("warning") {
            return Err(format!("Codex feedback delivery needs attention (do not resend without checking the queue): {}", stderr.trim()).into());
        }
        return Ok(());
    }
    // A broken config should not stop the reply; detection still works.
    let _ = load_settings(&paths());
    limpid_platform::copy_to_clipboard(message).map_err(std::io::Error::other)?;
    Ok(())
}

#[derive(Debug, PartialEq)]
struct FeedbackArgs {
    json: bool,
    session: Option<String>,
    spec: Option<String>,
    page: Option<PathBuf>,
}

fn parse_feedback_args(args: &[std::ffi::OsString]) -> Result<FeedbackArgs, String> {
    let mut parsed = FeedbackArgs {
        json: false,
        session: None,
        spec: None,
        page: None,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.to_str() {
            Some("--json") => parsed.json = true,
            Some("--session") => {
                let value = rest.next().ok_or("--session requires an id")?;
                parsed.session = Some(value.to_string_lossy().into_owned());
            }
            Some("--spec") => {
                let value = rest.next().ok_or("--spec requires a value")?;
                parsed.spec = Some(value.to_string_lossy().into_owned());
            }
            Some(value) if value.starts_with("--") => {
                return Err(format!("unknown option: {value}"));
            }
            _ => {
                if parsed.page.is_some() {
                    return Err("only one page is allowed".into());
                }
                parsed.page = Some(PathBuf::from(arg));
            }
        }
    }
    if parsed.session.is_none() && parsed.page.is_none() {
        return Err("feedback requires a page or --session".into());
    }
    if parsed.session.is_some() && parsed.page.is_some() {
        return Err("a page cannot be combined with --session".into());
    }
    Ok(parsed)
}

fn feedback(args: &[std::ffi::OsString], paths: &Paths) -> Result<(), Box<dyn Error>> {
    let parsed = parse_feedback_args(args)?;
    let page = if let Some(session) = &parsed.session {
        resolve_session_page(session, parsed.spec.as_deref(), paths)?
    } else {
        parsed.page.ok_or("feedback requires a page or --session")?
    };
    let file_name = |page: &Path| {
        page.file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let (title, agent, context, replies) = if is_agent_page(&page) {
        let meta: PageMeta =
            serde_json::from_slice(&std::fs::read(page.with_extension("meta.json"))?)?;
        let spec = if meta.turn_spec.is_empty() {
            "0"
        } else {
            &meta.turn_spec
        };
        let context = if meta.agent == "file" {
            "file".to_owned()
        } else {
            format!("turn {spec}")
        };
        let title = if meta.title.is_empty() {
            file_name(&page)
        } else {
            meta.title
        };
        (
            title,
            meta.agent,
            context,
            limpid_core::replies::read_annotations_file(&page)?,
        )
    } else if page.extension().is_some_and(|extension| extension == "md") {
        (
            file_name(&page),
            "file".to_owned(),
            "file".to_owned(),
            limpid_core::replies::read_file_feedback(&page, &page)?,
        )
    } else {
        return Err(format!("{}: not an agent page or a .md file", page.display()).into());
    };
    if parsed.json {
        println!("{}", serde_json::to_string(&replies)?);
    } else if !replies.has_feedback() {
        println!("No feedback for {}.", page.display());
    } else {
        println!(
            "{}",
            limpid_core::replies::compose_message(&title, &agent, &context, &replies)
        );
    }
    Ok(())
}

fn page_for_meta(meta: &Path) -> PathBuf {
    let name = meta
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name.strip_suffix(".meta.json").unwrap_or(&name);
    meta.with_file_name(format!("{stem}.md"))
}

fn resolve_session_page(
    session: &str,
    spec: Option<&str>,
    paths: &Paths,
) -> Result<PathBuf, Box<dyn Error>> {
    let cache = cache_dir(paths)?;
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(&cache)?.flatten() {
        let meta_path = entry.path();
        let Some(name) = meta_path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.ends_with(".meta.json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_slice::<PageMeta>(&bytes) else {
            continue;
        };
        if meta.session_id.as_deref() != Some(session) {
            continue;
        }
        if let Some(spec) = spec
            && meta.turn_spec != spec
        {
            continue;
        }
        let modified = std::fs::metadata(&meta_path)
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
            newest = Some((modified, page_for_meta(&meta_path)));
        }
    }
    newest
        .map(|(_, page)| page)
        .ok_or_else(|| format!("no page found for session {session}").into())
}

/// `limpid-core unsent [--json] [--all]`: every agent page whose saved
/// feedback is not what was last delivered, newest feedback first. Without
/// `--all`, feedback saved before delivery recording started is left out
/// unless a delivery of it was attempted.
fn unsent(args: &[std::ffi::OsString], paths: &Paths) -> Result<(), Box<dyn Error>> {
    let (mut json, mut all) = (false, false);
    for arg in args {
        match arg.to_str() {
            Some("--json") => json = true,
            Some("--all") => all = true,
            _ => return Err("usage: limpid-core unsent [--json] [--all]".into()),
        }
    }
    let since = if all {
        None
    } else {
        match limpid_core::delivery_log::recording_since(paths) {
            Ok(since) => Some(since),
            Err(error) => {
                eprintln!("limpid-core: listing every page: {error}");
                None
            }
        }
    };
    let cache = cache_dir(paths)?;
    let pages = match limpid_core::delivery_log::unsent_pages(&cache, since) {
        Ok(pages) => pages,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(format!("{}: {error}", cache.display()).into()),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&pages)?);
        return Ok(());
    }
    if pages.is_empty() {
        println!("No unsent feedback.");
        return Ok(());
    }
    for page in pages {
        println!(
            "{}  {}  (session {})",
            page.feedback_at.as_deref().unwrap_or("unknown time"),
            page.title,
            page.session_id.as_deref().unwrap_or("none")
        );
        if let Some(error) = page.last_delivery.and_then(|last| last.error) {
            println!("    last error: {error}");
        }
        println!("    {}", page.page.display());
    }
    Ok(())
}

fn cache_dir(paths: &Paths) -> Result<PathBuf, Box<dyn Error>> {
    paths
        .cache_dir()
        .ok_or_else(|| "a cache directory is required".into())
}

/// `limpid-core undeliver PAGE --reason TEXT`: the agent dropped a prompt its
/// listener had acknowledged as queued, so the page's feedback is unsent again.
fn undeliver(args: &[std::ffi::OsString], paths: &Paths) -> Result<(), Box<dyn Error>> {
    const USAGE: &str = "usage: limpid-core undeliver PAGE --reason TEXT";
    let mut page = None;
    let mut reason = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--reason" {
            reason = Some(rest.next().ok_or(USAGE)?.to_string_lossy().into_owned());
            continue;
        }
        if page.is_some() {
            return Err(USAGE.into());
        }
        page = Some(PathBuf::from(arg));
    }
    let (Some(page), Some(reason)) = (page, reason) else {
        return Err(USAGE.into());
    };
    limpid_core::delivery_log::record_undelivered(paths, &page, &reason)?;
    Ok(())
}

/// `limpid-core listen SOCKET`: the Claude Code plugin's feedback wake
/// listener. `--ack-wait-ms N` shortens the wait for an acknowledgment; only
/// the tests pass it.
fn listen(args: &[std::ffi::OsString]) -> Result<(), Box<dyn Error>> {
    const USAGE: &str = "usage: limpid-core listen SOCKET";
    let mut socket = None;
    let mut ack_wait = limpid_core::listen::ACK_WAIT;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--ack-wait-ms" {
            let millis = rest
                .next()
                .and_then(|value| value.to_str())
                .and_then(|value| value.parse().ok())
                .ok_or("--ack-wait-ms requires a number of milliseconds")?;
            ack_wait = std::time::Duration::from_millis(millis);
            continue;
        }
        if socket.is_some() {
            return Err(USAGE.into());
        }
        socket = Some(PathBuf::from(arg));
    }
    let socket = socket.ok_or(USAGE)?;
    match limpid_core::listen::listen(&socket, ack_wait)? {}
}

/// `limpid-core ack SOCKET ID 0|1 [queued]`: tells the listener at SOCKET
/// whether the prompt in frame ID entered the session (1) or was refused (0),
/// and whether it is only held queued behind a running turn.
fn ack(args: &[std::ffi::OsString]) -> Result<(), Box<dyn Error>> {
    const USAGE: &str = "usage: limpid-core ack SOCKET ID 0|1 [queued]";
    let (socket, id, ok, queued) = match args {
        [socket, id, ok] => (socket, id, ok, false),
        [socket, id, ok, queued] if queued == "queued" => (socket, id, ok, true),
        _ => return Err(USAGE.into()),
    };
    let ok = match ok.to_str() {
        Some("1") => true,
        Some("0") => false,
        _ => return Err(USAGE.into()),
    };
    let id = id.to_str().ok_or(USAGE)?;
    limpid_core::listen::ack(Path::new(socket), id, ok, queued)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_agent_page_set(cache: &Path, name: &str, sidecar: Option<&str>) -> PathBuf {
        let page = cache.join(format!("{name}.md"));
        std::fs::write(&page, "# Q\n").unwrap();
        std::fs::write(
            page.with_extension("meta.json"),
            r#"{"agent":"claude","turn_spec":"2","title":"Pick a store"}"#,
        )
        .unwrap();
        if let Some(sidecar) = sidecar {
            std::fs::write(page.with_extension("replies.json"), sidecar).unwrap();
        }
        page
    }

    #[test]
    fn should_read_view_saved_replies_when_the_page_has_a_sidecar() {
        let cache = std::env::temp_dir().join(format!("limpid-side-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        std::fs::create_dir_all(&cache).unwrap();
        let page =
            write_agent_page_set(&cache, "claude-abc", Some(r#"{"replies":{"q1":"SQLite"}}"#));
        assert!(agent_page::page_has_feedback(&page));
        let args = vec![page.clone().into_os_string(), "--json".into()];
        feedback(&args, &Paths::default()).unwrap();
        std::fs::remove_dir_all(&cache).unwrap();
    }

    #[test]
    fn feedback_arguments_are_parsed_and_validated() {
        use std::ffi::OsString;
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            parse_feedback_args(&args(&["a.md"])).unwrap(),
            FeedbackArgs {
                json: false,
                session: None,
                spec: None,
                page: Some(PathBuf::from("a.md")),
            }
        );
        assert_eq!(
            parse_feedback_args(&args(&["--json", "--session", "s", "--spec", "0"])).unwrap(),
            FeedbackArgs {
                json: true,
                session: Some("s".into()),
                spec: Some("0".into()),
                page: None,
            }
        );
        for bad in [
            vec![],
            vec!["--session", "s", "b.md"],
            vec!["a.md", "b.md"],
            vec!["--session"],
            vec!["--nope"],
        ] {
            assert!(parse_feedback_args(&args(&bad)).is_err(), "{bad:?}");
        }
    }

    fn index_scratch(name: &str) -> (PathBuf, Paths) {
        let root =
            std::env::temp_dir().join(format!("limpid-cindex-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths = Paths {
            home: Some(root.join("home")),
            cache: Some(root.join("cache")),
            ..Paths::default()
        };
        (root, paths)
    }

    fn transcript_line(kind: &str, at: &str, text: &str) -> String {
        serde_json::json!({
            "type": kind,
            "timestamp": at,
            "sessionId": "0b5e7d2c-1111-2222-3333-444455556666",
            "message": {"role": kind, "model": "claude-test", "content": [{"type": "text", "text": text}]},
        })
        .to_string()
    }

    fn put_transcript(paths: &Paths, lines: &[String]) -> PathBuf {
        let project = paths
            .home
            .as_ref()
            .unwrap()
            .join(".claude/projects/-work-project");
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("0b5e7d2c-1111-2222-3333-444455556666.jsonl");
        std::fs::write(&path, lines.join("\n")).unwrap();
        path
    }

    fn stdin_value() -> Value {
        serde_json::json!({
            "session_id": "0b5e7d2c-1111-2222-3333-444455556666",
            "model": "opus",
            "feedback_sock": "/run/limpid/claude-x.sock",
            "cwd": "/work/project",
            "messages": [
                {"role": "user", "text": "first"},
                {"role": "assistant", "text": "stdin one"},
                {"role": "user", "text": "second"},
                {"role": "assistant", "text": "stdin two"},
                {"role": "user", "text": "<command-name>/read</command-name><command-args>?</command-args>"},
            ],
        })
    }

    #[test]
    fn should_index_every_turn_newest_first_when_claude_index_runs() {
        let (root, paths) = index_scratch("order");
        let path = write_agent_index("claude", &stdin_value(), &paths).unwrap();
        let index = limpid_core::turn_index::TurnIndex::load(&path).unwrap();
        assert!(path.starts_with(paths.cache_dir().unwrap()));
        assert_eq!(index.agent, "claude");
        assert_eq!(index.model.as_deref(), Some("opus"));
        assert_eq!(
            index.feedback_sock.as_deref(),
            Some("/run/limpid/claude-x.sock")
        );
        assert_eq!(index.cwd.as_deref(), Some("/work/project"));
        assert!(index.created_at.ends_with('Z'), "{}", index.created_at);
        let rows: Vec<_> = index
            .turns
            .iter()
            .map(|row| (row.rel, row.ordinal, row.response.as_str()))
            .collect();
        assert_eq!(rows, vec![(0, 2, "stdin two"), (1, 1, "stdin one")]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn should_take_timestamps_from_the_transcript_when_the_sessions_jsonl_is_found() {
        let (root, paths) = index_scratch("transcript");
        let transcript = put_transcript(
            &paths,
            &[
                transcript_line("user", "2026-11-28T10:00:00.000Z", "first"),
                transcript_line("assistant", "2026-11-28T10:00:07.000Z", "disk one"),
                transcript_line("user", "2026-11-28T10:05:00.000Z", "second"),
                transcript_line("assistant", "2026-11-28T10:05:09.000Z", "disk two"),
                transcript_line("assistant", "2026-11-28T10:06:00.000Z", "disk three"),
            ],
        );
        let path = write_agent_index("claude", &stdin_value(), &paths).unwrap();
        let index = limpid_core::turn_index::TurnIndex::load(&path).unwrap();
        assert_eq!(index.source.as_deref(), Some(transcript.as_path()));
        assert_eq!(index.model.as_deref(), Some("opus"), "stdin model wins");
        let rows: Vec<_> = index
            .turns
            .iter()
            .map(|row| (row.ordinal, row.response.as_str(), row.at.as_deref()))
            .collect();
        assert_eq!(
            rows,
            vec![
                (3, "disk three", Some("2026-11-28T10:06:00.000Z")),
                (2, "disk two", Some("2026-11-28T10:05:09.000Z")),
                (1, "disk one", Some("2026-11-28T10:00:07.000Z")),
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn should_fall_back_to_stdin_messages_without_times_when_no_transcript_is_found() {
        let (root, paths) = index_scratch("fallback");
        let path = write_agent_index("claude", &stdin_value(), &paths).unwrap();
        let index = limpid_core::turn_index::TurnIndex::load(&path).unwrap();
        assert_eq!(index.source, None);
        assert!(index.turns.iter().all(|row| row.at.is_none()));
        assert_eq!(index.turns[0].response, "stdin two");
        // A transcript with no readable turns is no better than none.
        put_transcript(&paths, &["not json".to_owned()]);
        let path = write_agent_index("claude", &stdin_value(), &paths).unwrap();
        let index = limpid_core::turn_index::TurnIndex::load(&path).unwrap();
        assert_eq!(index.turns[0].response, "stdin two");
        let error = write_agent_index("claude", &serde_json::json!({}), &paths).unwrap_err();
        assert!(error.to_string().contains("messages array"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "bench: run with --ignored --nocapture"]
    fn should_index_a_2000_turn_transcript_in_under_a_second() {
        let (root, paths) = index_scratch("bench");
        let body = "Some response text with `code` and **bold**.\n".repeat(60);
        let mut lines = Vec::new();
        for turn in 0..2000 {
            lines.push(transcript_line(
                "user",
                "2026-11-28T10:00:00.000Z",
                &format!("prompt {turn}"),
            ));
            lines.push(transcript_line(
                "assistant",
                "2026-11-28T10:00:01.000Z",
                &body,
            ));
        }
        put_transcript(&paths, &lines);
        let started = std::time::Instant::now();
        let path = write_agent_index("claude", &stdin_value(), &paths).unwrap();
        let elapsed = started.elapsed();
        eprintln!("2000-turn index: {elapsed:?}");
        assert_eq!(
            limpid_core::turn_index::TurnIndex::load(&path)
                .unwrap()
                .turns
                .len(),
            2000
        );
        assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Times the index over a real transcript: `LIMPID_INDEX_BENCH=PATH`.
    #[test]
    #[ignore = "bench: needs LIMPID_INDEX_BENCH=PATH"]
    fn should_report_the_index_time_when_given_a_real_transcript() {
        let Some(source) = std::env::var_os("LIMPID_INDEX_BENCH") else {
            return;
        };
        let (root, paths) = index_scratch("real");
        let lines: Vec<String> = std::fs::read_to_string(&source)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        put_transcript(&paths, &lines);
        let started = std::time::Instant::now();
        let path = write_agent_index("claude", &stdin_value(), &paths).unwrap();
        let elapsed = started.elapsed();
        let turns = limpid_core::turn_index::TurnIndex::load(&path)
            .unwrap()
            .turns
            .len();
        eprintln!("real transcript index: {elapsed:?} for {turns} turns");
        std::fs::remove_dir_all(root).unwrap();
    }
}
