use interprocess::local_socket::{
    ConnectOptions, GenericFilePath, ListenerOptions, Name, ToFsName as _,
    traits::{Listener as _, Stream as _, StreamCommon as _},
};
use std::{fs, io, os::unix::fs::PermissionsExt, path::Path, time::Duration};

pub type Stream = interprocess::local_socket::Stream;

pub struct Listener {
    listener: interprocess::local_socket::Listener,
}

pub struct Incoming<'a> {
    listener: &'a Listener,
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.listener.fmt(formatter)
    }
}

impl Listener {
    pub fn accept(&self) -> io::Result<Stream> {
        loop {
            let stream = self.listener.accept()?;
            if same_user(&stream) {
                return Ok(stream);
            }
        }
    }

    pub fn incoming(&self) -> Incoming<'_> {
        Incoming { listener: self }
    }
}

impl Iterator for Incoming<'_> {
    type Item = io::Result<Stream>;

    fn next(&mut self) -> Option<Self::Item> {
        Some(self.listener.accept())
    }
}

fn address(path: &Path) -> io::Result<Name<'static>> {
    path.to_path_buf().to_fs_name::<GenericFilePath>()
}

pub fn connect(path: &Path) -> io::Result<Stream> {
    ConnectOptions::new().name(address(path)?).connect_sync()
}

pub fn bind(path: &Path) -> io::Result<Listener> {
    if path.exists() {
        if connect(path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("already running at {}", path.display()),
            ));
        }
        fs::remove_file(path)?;
    }
    let listener = ListenerOptions::new()
        .name(address(path)?)
        .reclaim_name(false)
        .create_sync()?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(Listener { listener })
}

pub fn set_read_timeout(stream: &Stream, timeout: Option<Duration>) -> io::Result<()> {
    stream.set_recv_timeout(timeout)
}

pub fn set_write_timeout(stream: &Stream, timeout: Option<Duration>) -> io::Result<()> {
    stream.set_send_timeout(timeout)
}

fn same_user(stream: &Stream) -> bool {
    stream
        .peer_creds()
        .map(|credentials| credentials.euid() == Some(unsafe { libc::geteuid() }))
        .unwrap_or(false)
}

/// The largest message a [`DatagramReceiver`] takes.
const DATAGRAM_LIMIT: usize = 64 * 1024;

/// Sends small messages, each whole or not at all, to listeners that may
/// not be there. Sending never waits. On Unix these are Unix datagrams.
#[derive(Debug)]
pub struct DatagramSender {
    socket: std::os::unix::net::UnixDatagram,
}

impl DatagramSender {
    pub fn new() -> io::Result<Self> {
        let socket = std::os::unix::net::UnixDatagram::unbound()?;
        let _ = socket.set_nonblocking(true);
        Ok(Self { socket })
    }

    /// Send `bytes` as one message to the listener at `path`. Fails when
    /// nothing listens there or the listener's queue is full.
    pub fn send_to(&self, bytes: &[u8], path: &Path) -> io::Result<()> {
        self.socket.send_to(bytes, path).map(drop)
    }
}

/// The listening end of a [`DatagramSender`].
#[derive(Debug)]
pub struct DatagramReceiver {
    socket: std::os::unix::net::UnixDatagram,
}

impl DatagramReceiver {
    pub fn bind(path: &Path) -> io::Result<Self> {
        std::os::unix::net::UnixDatagram::bind(path).map(|socket| Self { socket })
    }

    /// The next message, waiting at most `timeout` for it
    /// ([`io::ErrorKind::TimedOut`] when none comes).
    pub fn recv_timeout(&self, timeout: Duration) -> io::Result<Vec<u8>> {
        self.socket.set_read_timeout(Some(timeout))?;
        let mut buffer = vec![0; DATAGRAM_LIMIT];
        let length = self.socket.recv(&mut buffer).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                return io::ErrorKind::TimedOut.into();
            }
            error
        })?;
        buffer.truncate(length);
        Ok(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = limpid_testkit::socket_root()
            .join(format!("lp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn should_deliver_each_message_whole_when_a_receiver_listens() {
        let dir = scratch("datagram");
        let path = dir.join("events.sock");
        let receiver = DatagramReceiver::bind(&path).unwrap();
        let sender = DatagramSender::new().unwrap();
        sender.send_to(b"one", &path).unwrap();
        sender.send_to(b"", &path).unwrap();
        sender.send_to(&[7; 2048], &path).unwrap();
        let wait = Duration::from_secs(5);
        assert_eq!(receiver.recv_timeout(wait).unwrap(), b"one");
        assert_eq!(receiver.recv_timeout(wait).unwrap(), b"");
        assert_eq!(receiver.recv_timeout(wait).unwrap(), vec![7; 2048]);
        let error = receiver.recv_timeout(Duration::from_millis(50)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_fail_without_waiting_when_nothing_listens() {
        let dir = scratch("datagram-missing");
        let sender = DatagramSender::new().unwrap();
        assert!(sender.send_to(b"x", &dir.join("missing.sock")).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
