//! The handoff socket. It speaks `limpid_core::transport::Handoff` lines, plus
//! `{"close":true}` for tests, which is accepted only when the process was
//! started with `LIMPID_WINDOW_CLASS` set.

use limpid_core::transport::{Handoff, Pick};
use limpid_platform::ipc;
use std::{
    io::{BufRead, BufReader, Read},
    path::Path,
    time::Duration,
};

const MAX_LINE: u64 = 1 << 20;
const READ_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Open(Handoff),
    /// A window with the picker over an empty page.
    Pick(Pick),
    Close,
}

/// Parse one request line. `allow_close` gates the test-only close request.
pub fn parse_request(line: &[u8], allow_close: bool) -> Option<Request> {
    let value: serde_json::Value = serde_json::from_slice(line).ok()?;
    let object = value.as_object()?;
    if object.contains_key("pick") {
        if object["pick"] != serde_json::Value::Bool(true) {
            return None;
        }
        let mut rest = object.clone();
        rest.remove("pick");
        return serde_json::from_value(serde_json::Value::Object(rest))
            .ok()
            .map(Request::Pick);
    }
    if object.contains_key("close") {
        let is_plain_close = object.len() == 1 && object["close"] == serde_json::Value::Bool(true);
        return (allow_close && is_plain_close).then_some(Request::Close);
    }
    serde_json::from_value(value).ok().map(Request::Open)
}

/// Read and parse one request from a connection. Rejects other users, slow
/// writers, unterminated lines and overlong lines.
pub fn receive_request(stream: ipc::Stream, allow_close: bool) -> Option<Request> {
    // macOS refuses a timeout once the peer has closed; its bytes are
    // already buffered then, so the read cannot block.
    let _ = ipc::set_read_timeout(&stream, Some(READ_TIMEOUT));
    let mut bytes = Vec::new();
    BufReader::new(stream)
        .take(MAX_LINE)
        .read_until(b'\n', &mut bytes)
        .ok()?;
    if bytes.last() != Some(&b'\n') {
        return None;
    }
    parse_request(&bytes, allow_close)
}

/// Accept connections until `deliver` returns false (the event loop is gone).
pub fn serve(listener: ipc::Listener, allow_close: bool, deliver: impl Fn(Request) -> bool) {
    for connection in listener.incoming() {
        let Ok(stream) = connection else {
            continue;
        };
        let Some(request) = receive_request(stream, allow_close) else {
            continue;
        };
        if !deliver(request) {
            break;
        }
    }
}

/// Bind the socket, replacing a stale file and refusing a live one.
pub fn bind_socket(path: &Path) -> Result<ipc::Listener, String> {
    ipc::bind(path).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::mpsc;

    fn pair(name: &str) -> (ipc::Stream, ipc::Stream, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("limpid-view-pair-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("socket");
        let listener = ipc::bind(&socket).unwrap();
        let client = ipc::connect(&socket).unwrap();
        let server = listener.accept().unwrap();
        drop(listener);
        let _ = std::fs::remove_file(&socket);
        (client, server, dir)
    }

    #[test]
    fn should_parse_a_handoff_when_the_line_is_valid() {
        let request = parse_request(br#"{"path":"/tmp/a.md","theme":"light"}"#, false).unwrap();
        let Request::Open(handoff) = request else {
            panic!("expected an open request");
        };
        assert_eq!(handoff.path, Path::new("/tmp/a.md"));
        assert!(
            handoff.args.is_empty(),
            "an old sender has no argument list"
        );
    }

    #[test]
    fn should_parse_the_pick_frame_and_nothing_like_it() {
        assert_eq!(
            parse_request(limpid_core::transport::PICK_FRAME.as_bytes(), false),
            Some(Request::Pick(Pick::default()))
        );
        assert_eq!(parse_request(br#"{"pick":false}"#, false), None);
        assert_eq!(parse_request(br#"{"pick":true,"path":"/x"}"#, false), None);
        assert_eq!(parse_request(br#"{"pick":"yes","dir":"/x"}"#, false), None);
        assert_eq!(parse_request(br#"{"dir":"/x"}"#, false), None);
    }

    #[test]
    fn should_parse_the_directory_when_the_pick_frame_names_one() {
        assert_eq!(
            parse_request(br#"{"pick":true,"dir":"/notes","dir_only":true}"#, false),
            Some(Request::Pick(Pick {
                dir: Some("/notes".into()),
                dir_only: true,
                recent_only: false,
                turns: None,
            }))
        );
        assert_eq!(
            parse_request(br#"{"pick":true,"dir":"/notes"}"#, false),
            Some(Request::Pick(Pick {
                dir: Some("/notes".into()),
                dir_only: false,
                recent_only: false,
                turns: None,
            }))
        );
    }

    #[test]
    fn should_parse_a_pick_frame_that_names_a_turns_index() {
        assert_eq!(
            parse_request(
                br#"{"pick":true,"turns":"/cache/claude-ab-index.json"}"#,
                false
            ),
            Some(Request::Pick(Pick {
                dir: None,
                dir_only: false,
                recent_only: false,
                turns: Some("/cache/claude-ab-index.json".into()),
            }))
        );
        assert_eq!(
            parse_request(
                br#"{"pick":true,"dir":"/work","turns":"/cache/claude-ab-index.json"}"#,
                false
            ),
            Some(Request::Pick(Pick {
                dir: Some("/work".into()),
                dir_only: false,
                recent_only: false,
                turns: Some("/cache/claude-ab-index.json".into()),
            })),
            "a working directory may come with the index"
        );
        assert_eq!(
            parse_request(br#"{"turns":"/cache/claude-ab-index.json"}"#, false),
            None,
            "turns without pick is not a pick frame"
        );
    }

    #[test]
    fn should_reject_a_turns_value_that_is_not_a_string() {
        for payload in [
            &br#"{"pick":true,"turns":1}"#[..],
            br#"{"pick":true,"turns":true}"#,
            br#"{"pick":true,"turns":["/a.json"]}"#,
            br#"{"pick":true,"turns":{"path":"/a.json"}}"#,
        ] {
            assert_eq!(
                parse_request(payload, false),
                None,
                "{:?}",
                String::from_utf8_lossy(payload)
            );
        }
    }

    #[test]
    fn should_parse_the_argument_list_when_the_launcher_sends_one() {
        let line = br#"{"path":"/tmp/a.md","theme":"dark","args":["/tmp/a.md","/tmp/b.md"]}"#;
        let Some(Request::Open(handoff)) = parse_request(line, false) else {
            panic!("expected an open request");
        };
        assert_eq!(
            handoff.args,
            vec![Path::new("/tmp/a.md"), Path::new("/tmp/b.md")]
        );
    }

    #[test]
    fn should_reject_a_close_request_when_it_is_not_allowed() {
        assert_eq!(parse_request(br#"{"close":true}"#, false), None);
        assert_eq!(
            parse_request(br#"{"close":true}"#, true),
            Some(Request::Close)
        );
    }

    #[test]
    fn should_reject_malformed_requests_when_parsing() {
        for payload in [
            &br#"{"close":false}"#[..],
            br#"{"close":true,"path":"/x"}"#,
            br#"{"close":"yes"}"#,
            br#"{"path":"/tmp/a.md"}"#,
            br#"{"path":"/tmp/a.md","theme":"sepia"}"#,
            br#"{"path":"/tmp/a.md","theme":"dark","extra":1}"#,
            b"[1,2]",
            b"null",
            b"garbage",
            b"",
        ] {
            assert_eq!(
                parse_request(payload, true),
                None,
                "{:?}",
                String::from_utf8_lossy(payload)
            );
        }
    }

    #[test]
    fn should_require_a_terminated_line_when_receiving() {
        let (mut client, server, dir) = pair("terminated");
        client
            .write_all(br#"{"path":"/tmp/a.md","theme":"dark"}"#)
            .unwrap();
        drop(client);
        assert_eq!(receive_request(server, true), None);
        std::fs::remove_dir_all(dir).unwrap();

        let (mut client, server, dir) = pair("valid");
        client
            .write_all(b"{\"path\":\"/tmp/a.md\",\"theme\":\"dark\"}\n")
            .unwrap();
        assert!(matches!(
            receive_request(server, true),
            Some(Request::Open(_))
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_reject_overlong_lines_when_receiving() {
        let (mut client, server, dir) = pair("overlong");
        let payload = format!(
            "{{\"path\":\"/{}\",\"theme\":\"dark\"}}\n",
            "a".repeat(1 << 20)
        );
        let writer = std::thread::spawn(move || {
            let _ = client.write_all(payload.as_bytes());
        });
        assert_eq!(receive_request(server, true), None);
        writer.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_skip_bad_connections_and_deliver_the_next_valid_one_when_serving() {
        let dir = std::env::temp_dir().join(format!("limpid-view-serve-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("view.sock");
        let listener = bind_socket(&socket).unwrap();
        let (sender, receiver) = mpsc::channel();
        let server = std::thread::spawn(move || {
            serve(listener, true, move |request| sender.send(request).is_ok());
        });

        let mut bad = ipc::connect(&socket).unwrap();
        bad.write_all(b"not json\n").unwrap();
        drop(bad);
        let mut close = ipc::connect(&socket).unwrap();
        close.write_all(b"{\"close\":true}\n").unwrap();
        drop(close);

        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(3)).unwrap(),
            Request::Close
        );
        drop(receiver);
        // The next delivery fails and ends the loop.
        let mut last = ipc::connect(&socket).unwrap();
        last.write_all(b"{\"close\":true}\n").unwrap();
        drop(last);
        server.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_replace_a_stale_socket_and_refuse_a_live_one_when_binding() {
        let dir = std::env::temp_dir().join(format!("limpid-view-bind-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("view.sock");
        let first = bind_socket(&socket).unwrap();
        assert!(
            bind_socket(&socket)
                .unwrap_err()
                .contains("already running")
        );
        drop(first);
        // On Unix the file remains but nothing listens: stale. A Windows
        // pipe leaves nothing behind.
        #[cfg(unix)]
        assert!(socket.exists());
        let second = bind_socket(&socket).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        drop(second);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
