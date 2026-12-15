// Window lifecycle events, one datagram each, to the sockets in `[events]`.
// The wire format is in EVENTS.md. Sending never blocks the window and every
// error is ignored.

use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsStr,
    hash::Hash,
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const MAGIC: [u8; 4] = *b"SBRD";
pub const VERSION: u8 = 1;
pub const MAX_DATAGRAM: usize = 2048;
pub const HEARTBEAT: Duration = Duration::from_secs(60);

const HEADER: usize = 24;
const PAGE_LIMIT: usize = 1024;
const TITLE_LIMIT: usize = 256;
const AGENT_LIMIT: usize = 64;
const SESSION_LIMIT: usize = 256;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Show {
    pub page: String,
    pub title: String,
    pub agent: String,
    pub session: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Open,
    Close,
    Focus,
    Blur,
    Show(Show),
    Exit,
}

impl Kind {
    fn code(&self) -> u8 {
        match self {
            Kind::Open => 1,
            Kind::Close => 2,
            Kind::Focus => 3,
            Kind::Blur => 4,
            Kind::Show(_) => 5,
            Kind::Exit => 6,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub kind: Kind,
    pub pid: u32,
    pub window: u32,
    pub at: i64,
}

pub fn encode(event: &Event) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER);
    bytes.extend_from_slice(&MAGIC);
    bytes.push(VERSION);
    bytes.push(event.kind.code());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&event.pid.to_le_bytes());
    bytes.extend_from_slice(&event.window.to_le_bytes());
    bytes.extend_from_slice(&event.at.to_le_bytes());
    let Kind::Show(show) = &event.kind else {
        return bytes;
    };
    let page = if show.page.len() > PAGE_LIMIT {
        ""
    } else {
        &show.page
    };
    let texts = [
        page,
        clip(&show.title, TITLE_LIMIT),
        clip(&show.agent, AGENT_LIMIT),
        clip(&show.session, SESSION_LIMIT),
    ];
    for text in texts {
        bytes.extend_from_slice(&(text.len() as u16).to_le_bytes());
        bytes.extend_from_slice(text.as_bytes());
    }
    bytes
}

fn clip(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub fn decode(bytes: &[u8]) -> Option<Event> {
    let header = bytes.get(..HEADER)?;
    if header[..4] != MAGIC || header[4] != VERSION {
        return None;
    }
    let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
    let at = i64::from_le_bytes(header[16..24].try_into().unwrap());
    let mut body = &bytes[HEADER..];
    let kind = match header[5] {
        1 => Kind::Open,
        2 => Kind::Close,
        3 => Kind::Focus,
        4 => Kind::Blur,
        5 => Kind::Show(Show {
            page: take_text(&mut body)?,
            title: take_text(&mut body)?,
            agent: take_text(&mut body)?,
            session: take_text(&mut body)?,
        }),
        6 => Kind::Exit,
        _ => return None,
    };
    if !body.is_empty() {
        return None;
    }
    Some(Event {
        kind,
        pid: word(8),
        window: word(12),
        at,
    })
}

fn take_text(body: &mut &[u8]) -> Option<String> {
    let length = u16::from_le_bytes(body.get(..2)?.try_into().ok()?) as usize;
    let text = std::str::from_utf8(body.get(2..2 + length)?)
        .ok()?
        .to_owned();
    *body = &body[2 + length..];
    Some(text)
}

pub fn socket_path(typed: &str, home: Option<&Path>, runtime: Option<&OsStr>) -> PathBuf {
    let runtime = runtime.filter(|runtime| !runtime.is_empty());
    if let Some(runtime) = runtime {
        if typed == "$XDG_RUNTIME_DIR" {
            return PathBuf::from(runtime);
        }
        if let Some(rest) = typed.strip_prefix("$XDG_RUNTIME_DIR/") {
            return Path::new(runtime).join(rest);
        }
    }
    crate::paths::expand_home(typed, home)
}

/// The agent and session a page was written by, from its `.meta.json`.
pub fn page_identity(page: &Path) -> (String, String) {
    let Ok(bytes) = std::fs::read(page.with_extension("meta.json")) else {
        return Default::default();
    };
    let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
        return Default::default();
    };
    let text = |key: &str| meta[key].as_str().unwrap_or_default().to_owned();
    (text("agent"), text("session_id"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Shown {
    page: Option<PathBuf>,
    title: String,
}

impl Shown {
    fn show(&self) -> Show {
        let page = self.page.as_deref();
        let (agent, session) = page.map(page_identity).unwrap_or_default();
        Show {
            page: page.and_then(Path::to_str).unwrap_or_default().to_owned(),
            title: self.title.clone(),
            agent,
            session,
        }
    }
}

enum Command {
    Open(u32),
    Close(u32),
    Focus(u32),
    Blur(u32),
    Show(u32, Shown),
}

pub struct Emitter {
    commands: Sender<Command>,
    worker: Option<JoinHandle<()>>,
}

impl Emitter {
    pub fn from_settings(settings: &limpid_core::settings::Events) -> Option<Self> {
        let home = limpid_platform::dirs::home();
        let runtime = std::env::var_os("XDG_RUNTIME_DIR");
        let sockets = settings
            .sockets
            .iter()
            .map(|typed| socket_path(typed, home.as_deref(), runtime.as_deref()))
            .collect();
        Self::start(sockets, HEARTBEAT)
    }

    pub fn start(sockets: Vec<PathBuf>, heartbeat: Duration) -> Option<Self> {
        if sockets.is_empty() {
            return None;
        }
        let (commands, inbox) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let sender = UnixDatagram::unbound().ok();
            if let Some(sender) = &sender {
                let _ = sender.set_nonblocking(true);
            }
            let pid = std::process::id();
            let send = |window: u32, kind: Kind| {
                let Some(sender) = &sender else { return };
                let bytes = encode(&Event {
                    kind,
                    pid,
                    window,
                    at: unix_ms(),
                });
                for socket in &sockets {
                    let _ = sender.send_to(&bytes, socket);
                }
            };
            let mut windows: BTreeMap<u32, Shown> = BTreeMap::new();
            let mut focused: Option<u32> = None;
            let mut beat = Instant::now() + heartbeat;
            loop {
                let wait = beat.saturating_duration_since(Instant::now());
                match inbox.recv_timeout(wait) {
                    Ok(Command::Open(window)) => {
                        windows.insert(window, Shown::default());
                        send(window, Kind::Open);
                    }
                    Ok(Command::Close(window)) => {
                        windows.remove(&window);
                        if focused == Some(window) {
                            focused = None;
                        }
                        send(window, Kind::Close);
                    }
                    Ok(Command::Focus(window)) => {
                        focused = Some(window);
                        send(window, Kind::Focus);
                    }
                    Ok(Command::Blur(window)) => {
                        if focused == Some(window) {
                            focused = None;
                        }
                        send(window, Kind::Blur);
                    }
                    Ok(Command::Show(window, shown)) => {
                        send(window, Kind::Show(shown.show()));
                        windows.insert(window, shown);
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        for (window, shown) in &windows {
                            send(*window, Kind::Show(shown.show()));
                        }
                        if let Some(window) = focused {
                            send(window, Kind::Focus);
                        }
                        beat = Instant::now() + heartbeat;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        send(0, Kind::Exit);
                        return;
                    }
                }
            }
        });
        Some(Self {
            commands,
            worker: Some(worker),
        })
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

impl Drop for Emitter {
    fn drop(&mut self) {
        let (closed, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.commands, closed));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

struct Tracked {
    window: u32,
    shown: Option<(usize, Option<PathBuf>)>,
}

pub struct Lifecycle<K> {
    emitter: Emitter,
    next_window: u32,
    windows: HashMap<K, Tracked>,
}

impl<K: Eq + Hash + Copy> Lifecycle<K> {
    pub fn new(emitter: Emitter) -> Self {
        Self {
            emitter,
            next_window: 1,
            windows: HashMap::new(),
        }
    }

    fn tracked(&mut self, key: K) -> &mut Tracked {
        let next_window = &mut self.next_window;
        let emitter = &self.emitter;
        self.windows.entry(key).or_insert_with(|| {
            let window = *next_window;
            *next_window += 1;
            emitter.send(Command::Open(window));
            Tracked {
                window,
                shown: None,
            }
        })
    }

    pub fn show(
        &mut self,
        key: K,
        buffer: usize,
        page: Option<PathBuf>,
        title: impl FnOnce() -> String,
    ) {
        let tracked = self.tracked(key);
        let current = Some((buffer, page));
        if tracked.shown == current {
            return;
        }
        let window = tracked.window;
        tracked.shown = current;
        let page = tracked.shown.as_ref().and_then(|(_, page)| page.clone());
        let title = title();
        self.emitter
            .send(Command::Show(window, Shown { page, title }));
    }

    pub fn focus(&mut self, key: K, focused: bool) {
        let window = self.tracked(key).window;
        let command = if focused {
            Command::Focus(window)
        } else {
            Command::Blur(window)
        };
        self.emitter.send(command);
    }

    pub fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        let mut closed = Vec::new();
        self.windows.retain(|key, tracked| {
            let kept = keep(key);
            if !kept {
                closed.push(tracked.window);
            }
            kept
        });
        closed.sort_unstable();
        for window in closed {
            self.emitter.send(Command::Close(window));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("limpid-ev-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn receiver(dir: &Scratch, name: &str) -> (UnixDatagram, PathBuf) {
        let path = dir.0.join(name);
        let socket = UnixDatagram::bind(&path).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        (socket, path)
    }

    fn receive(socket: &UnixDatagram) -> Event {
        let mut buffer = [0u8; MAX_DATAGRAM];
        let length = socket.recv(&mut buffer).unwrap();
        decode(&buffer[..length]).expect("a valid event")
    }

    fn assert_quiet(socket: &UnixDatagram) {
        socket
            .set_read_timeout(Some(Duration::from_millis(150)))
            .unwrap();
        let mut buffer = [0u8; MAX_DATAGRAM];
        assert!(socket.recv(&mut buffer).is_err(), "an unexpected datagram");
    }

    fn show_of(event: &Event) -> &Show {
        match &event.kind {
            Kind::Show(show) => show,
            other => panic!("expected show, got {other:?}"),
        }
    }

    fn event(kind: Kind) -> Event {
        Event {
            kind,
            pid: 4242,
            window: 7,
            at: 1_764_000_000_123,
        }
    }

    fn sample_show() -> Show {
        Show {
            page: "/home/me/pages/claude-1.md".into(),
            title: "Plan".into(),
            agent: "claude".into(),
            session: "abc-123".into(),
        }
    }

    #[test]
    fn should_round_trip_every_kind_when_encoded_then_decoded() {
        let kinds = [
            Kind::Open,
            Kind::Close,
            Kind::Focus,
            Kind::Blur,
            Kind::Show(sample_show()),
            Kind::Show(Show::default()),
            Kind::Exit,
        ];
        for kind in kinds {
            let sent = event(kind);
            assert_eq!(decode(&encode(&sent)), Some(sent));
        }
    }

    #[test]
    fn should_lay_out_the_header_as_documented_when_encoding() {
        let bytes = encode(&event(Kind::Focus));
        assert_eq!(bytes.len(), 24);
        assert_eq!(&bytes[..4], b"SBRD");
        assert_eq!(bytes[4], 1);
        assert_eq!(bytes[5], 3);
        assert_eq!(&bytes[6..8], &[0, 0]);
        assert_eq!(&bytes[8..12], &4242u32.to_le_bytes());
        assert_eq!(&bytes[12..16], &7u32.to_le_bytes());
        assert_eq!(&bytes[16..24], &1_764_000_000_123i64.to_le_bytes());
    }

    #[test]
    fn should_ignore_flags_when_decoding() {
        let mut bytes = encode(&event(Kind::Open));
        bytes[6] = 0xff;
        bytes[7] = 0x80;
        assert_eq!(decode(&bytes), Some(event(Kind::Open)));
    }

    #[test]
    fn should_drop_the_datagram_when_the_header_is_truncated() {
        let bytes = encode(&event(Kind::Open));
        for length in 0..bytes.len() {
            assert_eq!(decode(&bytes[..length]), None, "length {length}");
        }
    }

    #[test]
    fn should_drop_the_datagram_when_the_show_body_is_truncated() {
        let bytes = encode(&event(Kind::Show(sample_show())));
        for length in 24..bytes.len() {
            assert_eq!(decode(&bytes[..length]), None, "length {length}");
        }
    }

    #[test]
    fn should_drop_the_datagram_when_a_string_length_runs_past_the_end() {
        let mut bytes = encode(&event(Kind::Show(Show::default())));
        let last = bytes.len() - 2;
        bytes[last..].copy_from_slice(&5u16.to_le_bytes());
        bytes.extend_from_slice(b"abcd");
        assert_eq!(decode(&bytes), None);
        let mut bytes = encode(&event(Kind::Show(sample_show())));
        bytes[24..26].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(decode(&bytes), None);
    }

    #[test]
    fn should_drop_the_datagram_when_the_magic_is_wrong() {
        let mut bytes = encode(&event(Kind::Open));
        bytes[0] = b'X';
        assert_eq!(decode(&bytes), None);
    }

    #[test]
    fn should_drop_the_datagram_when_the_version_is_unknown() {
        for version in [0, 2, 255] {
            let mut bytes = encode(&event(Kind::Open));
            bytes[4] = version;
            assert_eq!(decode(&bytes), None, "version {version}");
        }
    }

    #[test]
    fn should_drop_the_datagram_when_the_kind_is_unknown() {
        for kind in [0, 7, 255] {
            let mut bytes = encode(&event(Kind::Open));
            bytes[5] = kind;
            assert_eq!(decode(&bytes), None, "kind {kind}");
        }
    }

    #[test]
    fn should_drop_the_datagram_when_a_string_is_not_utf8() {
        let show = Show {
            title: "ab".into(),
            ..Show::default()
        };
        let mut bytes = encode(&event(Kind::Show(show)));
        // page is empty, so the title's bytes follow at 24 + 2 + 2.
        bytes[28] = 0xff;
        assert_eq!(decode(&bytes), None);
    }

    #[test]
    fn should_drop_the_datagram_when_bytes_trail_the_body() {
        for kind in [Kind::Open, Kind::Exit, Kind::Show(sample_show())] {
            let mut bytes = encode(&event(kind));
            bytes.push(0);
            assert_eq!(decode(&bytes), None);
        }
    }

    #[test]
    fn should_truncate_at_a_char_boundary_when_title_agent_or_session_is_too_long() {
        let show = Show {
            page: String::new(),
            title: "\u{20ac}".repeat(100),
            agent: "\u{fc}".repeat(40),
            session: format!("a{}", "\u{1d11e}".repeat(70)),
        };
        let decoded = decode(&encode(&event(Kind::Show(show)))).unwrap();
        let show = show_of(&decoded);
        assert_eq!(show.title, "\u{20ac}".repeat(85));
        assert_eq!(show.title.len(), 255);
        assert_eq!(show.agent, "\u{fc}".repeat(32));
        assert_eq!(show.session, format!("a{}", "\u{1d11e}".repeat(63)));
        assert_eq!(show.session.len(), 253);
    }

    #[test]
    fn should_keep_a_string_whole_when_it_is_exactly_at_the_limit() {
        let show = Show {
            page: "p".repeat(1024),
            title: "t".repeat(256),
            agent: "a".repeat(64),
            session: "s".repeat(256),
        };
        let sent = event(Kind::Show(show));
        let bytes = encode(&sent);
        assert!(bytes.len() <= MAX_DATAGRAM, "{} bytes", bytes.len());
        assert_eq!(decode(&bytes), Some(sent));
    }

    #[test]
    fn should_send_the_page_empty_when_it_is_longer_than_the_limit() {
        let show = Show {
            page: format!("/{}", "\u{e9}".repeat(512)),
            ..sample_show()
        };
        let decoded = decode(&encode(&event(Kind::Show(show)))).unwrap();
        assert_eq!(show_of(&decoded).page, "");
        assert_eq!(show_of(&decoded).title, "Plan");
    }

    #[test]
    fn should_expand_tilde_and_the_runtime_dir_when_reading_socket_paths() {
        let home = Some(Path::new("/home/me"));
        let runtime = Some(OsStr::new("/run/user/1"));
        let path = |typed| socket_path(typed, home, runtime);
        assert_eq!(path("~/a.sock"), Path::new("/home/me/a.sock"));
        assert_eq!(
            path("$XDG_RUNTIME_DIR/x/e.sock"),
            Path::new("/run/user/1/x/e.sock")
        );
        assert_eq!(path("/abs.sock"), Path::new("/abs.sock"));
        assert_eq!(path("$XDG_RUNTIME_DIRx"), Path::new("$XDG_RUNTIME_DIRx"));
        assert_eq!(
            socket_path("$XDG_RUNTIME_DIR/e.sock", home, Some(OsStr::new(""))),
            Path::new("$XDG_RUNTIME_DIR/e.sock")
        );
    }

    #[test]
    fn should_read_agent_and_session_when_the_page_has_meta() {
        let dir = Scratch::new("meta");
        fs::write(
            dir.0.join("claude-1.meta.json"),
            r#"{"agent":"claude","session_id":"abc-123","title":"T"}"#,
        )
        .unwrap();
        let identity = page_identity(&dir.0.join("claude-1.md"));
        assert_eq!(identity, ("claude".into(), "abc-123".into()));
    }

    #[test]
    fn should_leave_agent_and_session_empty_when_the_meta_is_missing_or_malformed() {
        let dir = Scratch::new("badmeta");
        fs::write(dir.0.join("x.meta.json"), "{nope").unwrap();
        assert_eq!(page_identity(&dir.0.join("x.md")), Default::default());
        assert_eq!(page_identity(&dir.0.join("y.md")), Default::default());
    }

    #[test]
    fn should_start_nothing_when_the_sockets_list_is_empty() {
        let settings = limpid_core::settings::Events::default();
        assert!(Emitter::from_settings(&settings).is_none());
        assert!(Emitter::start(Vec::new(), HEARTBEAT).is_none());
    }

    #[test]
    fn should_give_two_windows_distinct_ids_and_their_own_show_when_both_open() {
        let dir = Scratch::new("two");
        let (socket, path) = receiver(&dir, "e.sock");
        let page = dir.0.join("claude-1.md");
        fs::write(
            dir.0.join("claude-1.meta.json"),
            r#"{"agent":"claude","session_id":"s-1"}"#,
        )
        .unwrap();
        let notes = dir.0.join("notes.md");
        let mut lifecycle = Lifecycle::new(Emitter::start(vec![path], HEARTBEAT).unwrap());
        lifecycle.show('a', 0, Some(page.clone()), || "Agent page".into());
        lifecycle.show('b', 0, Some(notes.clone()), || "Notes".into());
        let events: Vec<Event> = (0..4).map(|_| receive(&socket)).collect();
        let pid = std::process::id();
        assert!(events.iter().all(|event| event.pid == pid));
        assert_eq!(events[0].kind, Kind::Open);
        assert_eq!(events[0].window, 1);
        assert_eq!(events[2].kind, Kind::Open);
        assert_eq!(events[2].window, 2);
        assert_eq!(events[1].window, 1);
        assert_eq!(
            show_of(&events[1]),
            &Show {
                page: page.to_str().unwrap().into(),
                title: "Agent page".into(),
                agent: "claude".into(),
                session: "s-1".into(),
            }
        );
        assert_eq!(events[3].window, 2);
        assert_eq!(
            show_of(&events[3]),
            &Show {
                page: notes.to_str().unwrap().into(),
                title: "Notes".into(),
                ..Show::default()
            }
        );
        drop(lifecycle);
        let exit = receive(&socket);
        assert_eq!((exit.kind, exit.window), (Kind::Exit, 0));
    }

    #[test]
    fn should_send_show_for_that_window_only_when_one_window_switches_buffer() {
        let dir = Scratch::new("switch");
        let (socket, path) = receiver(&dir, "e.sock");
        let mut lifecycle = Lifecycle::new(Emitter::start(vec![path], HEARTBEAT).unwrap());
        let a = dir.0.join("a.md");
        let b = dir.0.join("b.md");
        let c = dir.0.join("c.md");
        lifecycle.show(1u8, 0, Some(a.clone()), || "A".into());
        lifecycle.show(2u8, 0, Some(b.clone()), || "B".into());
        for _ in 0..4 {
            receive(&socket);
        }
        lifecycle.show(1u8, 0, Some(a.clone()), || panic!("unchanged"));
        lifecycle.show(2u8, 0, Some(b.clone()), || panic!("unchanged"));
        lifecycle.show(1u8, 1, Some(c.clone()), || "C".into());
        lifecycle.show(2u8, 0, Some(b), || panic!("unchanged"));
        let switched = receive(&socket);
        assert_eq!(switched.window, 1);
        assert_eq!(show_of(&switched).page, c.to_str().unwrap());
        assert_eq!(show_of(&switched).title, "C");
        assert_quiet(&socket);
    }

    #[test]
    fn should_send_open_focus_blur_and_close_with_the_window_id_when_a_window_lives() {
        let dir = Scratch::new("life");
        let (socket, path) = receiver(&dir, "e.sock");
        let mut lifecycle = Lifecycle::new(Emitter::start(vec![path], HEARTBEAT).unwrap());
        lifecycle.focus(9u8, true);
        lifecycle.focus(9u8, false);
        lifecycle.retain(|_| false);
        let seen: Vec<(Kind, u32)> = (0..4)
            .map(|_| receive(&socket))
            .map(|event| (event.kind, event.window))
            .collect();
        assert_eq!(
            seen,
            [
                (Kind::Open, 1),
                (Kind::Focus, 1),
                (Kind::Blur, 1),
                (Kind::Close, 1)
            ]
        );
        lifecycle.show(9u8, 0, None, String::new);
        assert_eq!(receive(&socket).window, 2, "an id is never reused");
    }

    #[test]
    fn should_resend_show_per_window_then_focus_when_the_heartbeat_elapses() {
        let dir = Scratch::new("beat");
        let (socket, path) = receiver(&dir, "e.sock");
        let emitter = Emitter::start(vec![path], Duration::from_millis(400)).unwrap();
        let mut lifecycle = Lifecycle::new(emitter);
        let a = dir.0.join("a.md");
        let b = dir.0.join("b.md");
        lifecycle.show(1u8, 0, Some(a.clone()), || "A".into());
        lifecycle.show(2u8, 0, Some(b.clone()), || "B".into());
        lifecycle.focus(2u8, true);
        for _ in 0..5 {
            receive(&socket);
        }
        let beat: Vec<Event> = (0..3).map(|_| receive(&socket)).collect();
        assert_eq!(beat[0].window, 1);
        assert_eq!(show_of(&beat[0]).page, a.to_str().unwrap());
        assert_eq!(beat[1].window, 2);
        assert_eq!(show_of(&beat[1]).page, b.to_str().unwrap());
        assert_eq!((&beat[2].kind, beat[2].window), (&Kind::Focus, 2));
    }

    #[test]
    fn should_send_no_focus_in_the_heartbeat_when_limpid_has_no_focus() {
        let dir = Scratch::new("blurbeat");
        let (socket, path) = receiver(&dir, "e.sock");
        let emitter = Emitter::start(vec![path], Duration::from_millis(400)).unwrap();
        let mut lifecycle = Lifecycle::new(emitter);
        lifecycle.show(1u8, 0, None, String::new);
        lifecycle.focus(1u8, true);
        lifecycle.focus(1u8, false);
        for _ in 0..4 {
            receive(&socket);
        }
        let beat = receive(&socket);
        assert_eq!((show_of(&beat), beat.window), (&Show::default(), 1));
        let next = receive(&socket);
        assert!(matches!(next.kind, Kind::Show(_)), "got {:?}", next.kind);
    }

    #[test]
    fn should_send_to_every_socket_when_several_are_listed() {
        let dir = Scratch::new("many");
        let (first, first_path) = receiver(&dir, "1.sock");
        let (second, second_path) = receiver(&dir, "2.sock");
        let missing = dir.0.join("missing.sock");
        let sockets = vec![missing, first_path, dir.0.clone(), second_path];
        let mut lifecycle = Lifecycle::new(Emitter::start(sockets, HEARTBEAT).unwrap());
        lifecycle.focus(1u8, true);
        assert_eq!(receive(&first).kind, Kind::Open);
        assert_eq!(receive(&second).kind, Kind::Open);
        assert_eq!(receive(&first).kind, Kind::Focus);
        assert_eq!(receive(&second).kind, Kind::Focus);
    }
}
