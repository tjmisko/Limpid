use crate::replies::FeedbackPage;
use limpid_platform::ipc;
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

const MAX_FRAME: u64 = 1 << 20;
const READ_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    Dark,
    Light,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Handoff {
    pub path: PathBuf,
    pub theme: Scheme,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
    #[serde(default)]
    pub source_backed: bool,
    /// `limpid a.md b.md c.md`: every file named, for the window's argument
    /// list. Empty for a single file, and then left out of the frame, so
    /// older viewers still read it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<PathBuf>,
    /// The directory `limpid` was run in: the window's working directory,
    /// which `:cd` changes and `:e` and `:open` resolve against. Left out
    /// when unknown, so older viewers still read the frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

/// Where feedback on the page this message opens goes.
impl From<&Handoff> for FeedbackPage {
    fn from(handoff: &Handoff) -> Self {
        Self {
            path: handoff.path.clone(),
            source: handoff.source.clone(),
            source_hash: handoff.source_hash.clone(),
        }
    }
}

impl From<Handoff> for FeedbackPage {
    fn from(handoff: Handoff) -> Self {
        Self::from(&handoff)
    }
}

/// The native viewer's handoff socket, one per colour scheme.
pub fn view_socket_path(runtime: &Path, scheme: Scheme) -> PathBuf {
    runtime.join(format!("limpid-view-{}.sock", scheme.as_str()))
}

fn write_frame(
    mut writer: impl Write,
    handoff: &Handoff,
) -> Result<(), Box<dyn std::error::Error>> {
    serde_json::to_writer(&mut writer, handoff)?;
    writer.write_all(b"\n")?;
    Ok(())
}

pub fn send(socket: &Path, handoff: &Handoff) -> Result<(), Box<dyn std::error::Error>> {
    write_frame(ipc::connect(socket)?, handoff)
}

/// The frame that asks the native viewer for a window showing the picker
/// over an empty page, with nothing said about where to search.
pub const PICK_FRAME: &str = r#"{"pick":true}"#;

/// A request for a window showing the picker over an empty page: `limpid`
/// with no target, or `limpid DIR`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    /// The directory the picker searches and the window starts in; the
    /// viewer's own working directory when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
    /// List only the files under `dir`, without the recent files first
    /// (`limpid DIR`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dir_only: bool,
    /// List only the recent files, without searching `dir`: Limpid was
    /// started from a menu, where the directory means nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recent_only: bool,
    /// A turn index (`limpid-core claude-index`) to pick a response from,
    /// instead of a file (`limpid --turns INDEX`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<PathBuf>,
}

#[derive(Serialize)]
struct PickFrame<'a> {
    pick: bool,
    #[serde(flatten)]
    request: &'a Pick,
}

pub fn send_pick(socket: &Path, request: &Pick) -> Result<(), Box<dyn std::error::Error>> {
    let mut stream = ipc::connect(socket)?;
    serde_json::to_writer(
        &mut stream,
        &PickFrame {
            pick: true,
            request,
        },
    )?;
    stream.write_all(b"\n")?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FeedbackSignal {
    pub page: PathBuf,
    pub message: String,
}

pub const FEEDBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

pub fn send_feedback(
    socket: &Path,
    signal: &FeedbackSignal,
) -> Result<bool, Box<dyn std::error::Error>> {
    let stream = ipc::connect(socket)?;
    let _ = ipc::set_write_timeout(&stream, Some(FEEDBACK_TIMEOUT));
    let _ = ipc::set_read_timeout(&stream, Some(FEEDBACK_TIMEOUT));
    let mut writer = &stream;
    serde_json::to_writer(&mut writer, signal)?;
    writer.write_all(b"\n")?;
    let mut bytes = Vec::new();
    BufReader::new(&stream)
        .take(MAX_FRAME)
        .read_until(b'\n', &mut bytes)?;
    if bytes.last() != Some(&b'\n') {
        return Err("feedback listener closed without a reply".into());
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    Ok(value.get("ok").and_then(serde_json::Value::as_bool) == Some(true))
}

/// What happened to a frame sent to an agent's feedback listener. Only
/// [`FeedbackOutcome::Accepted`] means the integration took the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackOutcome {
    /// The listener answered `{"ok":true}`: the prompt was accepted.
    Accepted,
    /// The frame never reached a listener: nothing can have been submitted.
    NotDelivered(String),
    /// The listener answered `{"ok":false}`: it refused the prompt.
    Refused(String),
    /// The frame was written but no answer arrived, so the prompt may have
    /// been submitted. Callers must not retry on their own.
    Uncertain(String),
}

/// Like [`send_feedback`], but tells a listener that was never reached apart
/// from one that refused and one whose answer was lost.
pub fn send_feedback_checked(
    socket: &Path,
    signal: &FeedbackSignal,
    wait: std::time::Duration,
) -> FeedbackOutcome {
    let stream = match ipc::connect(socket) {
        Ok(stream) => stream,
        Err(error) => {
            return FeedbackOutcome::NotDelivered(format!(
                "no agent is listening at {} ({error})",
                socket.display()
            ));
        }
    };
    let _ = ipc::set_write_timeout(&stream, Some(wait));
    let _ = ipc::set_read_timeout(&stream, Some(wait));
    let mut writer = &stream;
    let written = serde_json::to_vec(signal)
        .map_err(|error| error.to_string())
        .and_then(|bytes| {
            writer
                .write_all(&bytes)
                .and_then(|()| writer.write_all(b"\n"))
                .map_err(|error| error.to_string())
        });
    if let Err(error) = written {
        return FeedbackOutcome::Uncertain(format!("could not finish writing the prompt: {error}"));
    }
    let mut bytes = Vec::new();
    let read = BufReader::new(&stream)
        .take(MAX_FRAME)
        .read_until(b'\n', &mut bytes);
    if read.is_err() || bytes.last() != Some(&b'\n') {
        return FeedbackOutcome::Uncertain("the agent did not confirm the prompt".into());
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return FeedbackOutcome::Uncertain("the agent's confirmation was unreadable".into());
    };
    match value.get("ok").and_then(serde_json::Value::as_bool) {
        Some(true) => FeedbackOutcome::Accepted,
        Some(false) => FeedbackOutcome::Refused(
            value
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("the agent refused the prompt")
                .to_owned(),
        ),
        None => FeedbackOutcome::Uncertain("the agent's confirmation was unreadable".into()),
    }
}

pub fn receive(mut reader: impl Read) -> Option<Handoff> {
    let mut bytes = Vec::new();
    BufReader::new(&mut reader)
        .take(MAX_FRAME)
        .read_until(b'\n', &mut bytes)
        .ok()?;
    if bytes.last() != Some(&b'\n') {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

pub fn serve(listener: ipc::Listener, sender: mpsc::Sender<Handoff>) {
    for connection in listener.incoming() {
        let Ok(stream) = connection else {
            continue;
        };
        // macOS refuses a timeout once the peer has closed; its bytes are
        // already buffered then, so the read cannot block.
        let _ = ipc::set_read_timeout(&stream, Some(READ_TIMEOUT));
        let Some(request) = receive(stream) else {
            continue;
        };
        if sender.send(request).is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_keep_the_window_message_and_its_feedback_page_in_step_when_converted() {
        let handoff = Handoff {
            path: "/c/page.md".into(),
            theme: Scheme::Light,
            source: Some("/d/notes.md".into()),
            source_hash: Some("h".into()),
            source_backed: true,
            args: Vec::new(),
            cwd: Some("/d".into()),
        };
        assert_eq!(
            serde_json::to_string(&handoff).unwrap(),
            r#"{"path":"/c/page.md","theme":"light","source":"/d/notes.md","source_hash":"h","source_backed":true,"cwd":"/d"}"#
        );
        assert_eq!(
            FeedbackPage::from(handoff),
            FeedbackPage {
                path: "/c/page.md".into(),
                source: Some("/d/notes.md".into()),
                source_hash: Some("h".into()),
            }
        );
    }
    #[test]
    fn should_receive_the_handoff_when_the_sender_closed_before_it_was_read() {
        let dir = limpid_platform::files::canonical(std::env::temp_dir())
            .unwrap()
            .join(format!("limpid-closed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("view.sock");
        let listener = ipc::bind(&socket).unwrap();
        let request = Handoff {
            path: "/tmp/closed.md".into(),
            theme: Scheme::Dark,
            source: None,
            source_hash: None,
            source_backed: false,
            args: Vec::new(),
            cwd: None,
        };
        let mut sender = ipc::connect(&socket).unwrap();
        write_frame(&mut sender, &request).unwrap();
        drop(sender);
        let (handoffs, received) = mpsc::channel();
        std::thread::spawn(move || serve(listener, handoffs));
        assert_eq!(
            received.recv_timeout(Duration::from_secs(5)).ok(),
            Some(request)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_round_trip_and_socket_names() {
        let request = Handoff {
            path: "/tmp/agent.html".into(),
            theme: Scheme::Dark,
            source: None,
            source_hash: None,
            source_backed: false,
            args: Vec::new(),
            cwd: None,
        };
        assert_eq!(
            serde_json::from_slice::<Handoff>(&serde_json::to_vec(&request).unwrap()).unwrap(),
            request
        );
    }

    #[test]
    fn should_read_an_old_handoff_without_args_and_leave_args_out_when_empty() {
        let old = r#"{"path":"/tmp/a.md","theme":"dark","source_backed":true}"#;
        let request: Handoff = serde_json::from_str(old).unwrap();
        assert!(request.args.is_empty());
        let written = serde_json::to_string(&request).unwrap();
        assert!(
            !written.contains("args"),
            "older viewers reject unknown keys"
        );
    }

    #[test]
    fn should_round_trip_the_argument_list_when_there_is_one() {
        let request = Handoff {
            path: "/tmp/a.md".into(),
            theme: Scheme::Dark,
            source: None,
            source_hash: None,
            source_backed: false,
            args: vec!["/tmp/a.md".into(), "/tmp/b.md".into()],
            cwd: None,
        };
        let written = serde_json::to_string(&request).unwrap();
        assert_eq!(serde_json::from_str::<Handoff>(&written).unwrap(), request);
    }

    #[test]
    fn should_name_one_view_socket_per_scheme_when_both_use_one_runtime_directory() {
        let runtime = Path::new("/run/user/1000");
        assert_eq!(
            view_socket_path(runtime, Scheme::Dark),
            PathBuf::from("/run/user/1000/limpid-view-dark.sock")
        );
        assert_eq!(
            view_socket_path(runtime, Scheme::Light),
            PathBuf::from("/run/user/1000/limpid-view-light.sock")
        );
    }

    #[test]
    fn handoff_round_trip_over_in_memory_streams() {
        let request = Handoff {
            path: "/tmp/agent.html".into(),
            theme: Scheme::Dark,
            source: None,
            source_hash: None,
            source_backed: false,
            args: Vec::new(),
            cwd: None,
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &request).unwrap();
        assert_eq!(receive(&bytes[..]), Some(request));
    }

    #[test]
    fn receives_one_line_and_rejects_unknown_fields() {
        let handoff = Handoff {
            path: "/tmp/a.html".into(),
            theme: Scheme::Light,
            source: None,
            source_hash: None,
            source_backed: false,
            args: Vec::new(),
            cwd: None,
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &handoff).unwrap();
        assert_eq!(receive(&bytes[..]), Some(handoff));

        let payload = b"{\"path\":\"/tmp/a.html\",\"theme\":\"dark\",\"bad\":1}\n";
        assert!(receive(&payload[..]).is_none());
    }

    #[test]
    fn handoff_rejects_malformed_enums_and_missing_required_fields() {
        for payload in [
            r#"{"path":"/tmp/a.html","theme":"sepia"}"#,
            r#"{"path":"/tmp/a.html","theme":"dark","origin":"hook"}"#,
            r#"{"path":"/tmp/a.html"}"#,
            r#"{"theme":"dark"}"#,
            "garbage",
        ] {
            let payload = format!("{payload}\n");
            assert!(receive(payload.as_bytes()).is_none(), "accepted {payload}");
        }
    }

    #[test]
    fn handoff_limits_payload_size_and_preserves_optional_fields() {
        let request = receive(&b"{\"path\":\"/tmp/a.html\",\"theme\":\"dark\"}\n"[..]).unwrap();
        assert!(request.source.is_none());

        let oversized = "x".repeat(1 << 20);
        let payload = format!("{{\"path\":\"{oversized}\",\"theme\":\"dark\"}}\n");
        assert!(receive(payload.as_bytes()).is_none());
    }

    #[test]
    fn rejects_incomplete_and_overlong_lines() {
        for payload in [
            b"{\"path\":\"/tmp/a.html\",\"theme\":\"dark\"}".to_vec(),
            format!(
                "{{\"path\":\"/tmp/{}\",\"theme\":\"dark\"}}\n",
                "a".repeat(1 << 20)
            )
            .into_bytes(),
        ] {
            assert!(receive(&payload[..]).is_none());
        }
    }

    #[test]
    fn feedback_round_trips_and_reports_ok() {
        let directory = std::env::temp_dir().join(format!(
            "limpid-feedback-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let socket = directory.join("feedback.sock");
        let listener = ipc::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            for reply in [
                b"{\"ok\":true}\n".as_slice(),
                b"{\"ok\":false}\n".as_slice(),
            ] {
                let mut stream = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let signal: FeedbackSignal = serde_json::from_str(&line).unwrap();
                assert_eq!(signal.page.file_name().unwrap(), "page.html");
                stream.write_all(reply).unwrap();
            }
        });
        let signal = FeedbackSignal {
            page: PathBuf::from("/tmp/page.html"),
            message: "q1: yes".into(),
        };
        assert!(send_feedback(&socket, &signal).unwrap());
        assert!(!send_feedback(&socket, &signal).unwrap());
        server.join().unwrap();
        // A Unix socket is a file; a Windows pipe leaves nothing behind.
        let _ = std::fs::remove_file(socket);
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn feedback_refused_and_timeout_are_errors() {
        let directory = std::env::temp_dir().join(format!(
            "limpid-feedback-errors-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let signal = FeedbackSignal {
            page: PathBuf::from("/tmp/page.html"),
            message: "q1: yes".into(),
        };
        assert!(send_feedback(&directory.join("missing.sock"), &signal).is_err());

        let socket = directory.join("silent.sock");
        let listener = ipc::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let stream = listener.accept().unwrap();
            std::thread::sleep(FEEDBACK_TIMEOUT + std::time::Duration::from_millis(500));
            drop(stream);
        });
        assert!(send_feedback(&socket, &signal).is_err());
        server.join().unwrap();
        // A Unix socket is a file; a Windows pipe leaves nothing behind.
        let _ = std::fs::remove_file(socket);
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn server_skips_bad_handoffs_and_delivers_the_next_valid_one() {
        let directory = std::env::temp_dir().join(format!(
            "limpid-transport-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let socket = directory.join("handoff.sock");
        let listener = ipc::bind(&socket).unwrap();
        let (sender, receiver) = mpsc::channel();
        let server = std::thread::spawn(move || serve(listener, sender));

        let mut invalid = ipc::connect(&socket).unwrap();
        invalid.write_all(b"not json\n").unwrap();
        drop(invalid);

        let request = Handoff {
            path: "/tmp/valid.html".into(),
            theme: Scheme::Light,
            source: None,
            source_hash: None,
            source_backed: false,
            args: Vec::new(),
            cwd: None,
        };
        send(&socket, &request).unwrap();
        assert_eq!(
            receiver
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
            request
        );
        drop(receiver);
        send(&socket, &request).unwrap();
        server.join().unwrap();
        // A Unix socket is a file; a Windows pipe leaves nothing behind.
        let _ = std::fs::remove_file(socket);
        std::fs::remove_dir(directory).unwrap();
    }
}
