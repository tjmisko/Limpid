//! The connections the bridge runs over, behind one type.
//!
//! On Unix the hub and the save socket are Unix sockets, as they always
//! were. Windows has no Unix socket that `ssh` can forward to, so there the
//! hub listens on loopback TCP and accepts only connections whose process
//! runs as this user (`limpid_platform::net`); the save socket, which only
//! the viewer on this machine uses, is a named pipe (`limpid_platform::ipc`).
//! The TCP hub is built and tested on every OS.

use std::{
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

/// Where a listener is, so a client can connect to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// A Unix socket file.
    #[cfg(unix)]
    Unix(PathBuf),
    /// A loopback TCP address.
    Tcp(SocketAddr),
    /// A named pipe, by the path `limpid_platform::ipc` derives its name from.
    #[cfg(windows)]
    Pipe(PathBuf),
}

impl Endpoint {
    /// The local socket at `path`: a Unix socket on Unix, a named pipe on
    /// Windows.
    pub fn local(path: &Path) -> Self {
        #[cfg(unix)]
        return Endpoint::Unix(path.to_path_buf());
        #[cfg(windows)]
        return Endpoint::Pipe(path.to_path_buf());
    }

    pub fn connect(&self) -> io::Result<Stream> {
        match self {
            #[cfg(unix)]
            Endpoint::Unix(path) => UnixStream::connect(path).map(Stream::Unix),
            Endpoint::Tcp(address) => TcpStream::connect(address).map(Stream::Tcp),
            #[cfg(windows)]
            Endpoint::Pipe(path) => limpid_platform::ipc::connect(path).map(Stream::Pipe),
        }
    }

    /// The socket file to remove when the listener is done, if any.
    pub fn file(&self) -> Option<&Path> {
        match self {
            #[cfg(unix)]
            Endpoint::Unix(path) => Some(path),
            _ => None,
        }
    }
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(unix)]
            Endpoint::Unix(path) => write!(formatter, "{}", path.display()),
            Endpoint::Tcp(address) => write!(formatter, "{address}"),
            #[cfg(windows)]
            Endpoint::Pipe(path) => write!(formatter, "{}", path.display()),
        }
    }
}

/// One connection.
#[derive(Debug)]
pub enum Stream {
    #[cfg(unix)]
    Unix(UnixStream),
    Tcp(TcpStream),
    #[cfg(windows)]
    Pipe(limpid_platform::ipc::Stream),
}

impl Stream {
    pub fn try_clone(&self) -> io::Result<Self> {
        match self {
            #[cfg(unix)]
            Stream::Unix(stream) => stream.try_clone().map(Stream::Unix),
            Stream::Tcp(stream) => stream.try_clone().map(Stream::Tcp),
            #[cfg(windows)]
            Stream::Pipe(stream) => stream.try_clone().map(Stream::Pipe),
        }
    }

    /// End both directions. A pipe has no half-close; it ends when every
    /// clone is dropped.
    pub fn shutdown(&self) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Stream::Unix(stream) => stream.shutdown(Shutdown::Both),
            Stream::Tcp(stream) => stream.shutdown(Shutdown::Both),
            #[cfg(windows)]
            Stream::Pipe(_) => Ok(()),
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Stream::Unix(stream) => stream.set_read_timeout(timeout),
            Stream::Tcp(stream) => stream.set_read_timeout(timeout),
            #[cfg(windows)]
            Stream::Pipe(stream) => limpid_platform::ipc::set_read_timeout(stream, timeout),
        }
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Stream::Unix(stream) => stream.set_write_timeout(timeout),
            Stream::Tcp(stream) => stream.set_write_timeout(timeout),
            #[cfg(windows)]
            Stream::Pipe(stream) => limpid_platform::ipc::set_write_timeout(stream, timeout),
        }
    }

    /// Whether the process at the other end runs as this user. A Unix
    /// socket or a pipe is private already (its mode or its access list);
    /// a TCP connection is checked through the system's connection table.
    pub fn peer_is_this_user(&self) -> bool {
        match self {
            Stream::Tcp(stream) => {
                limpid_platform::net::tcp_peer_is_this_user(stream).unwrap_or(false)
            }
            #[allow(unreachable_patterns)]
            _ => true,
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buffer)
    }
}

impl Read for &Stream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match *self {
            #[cfg(unix)]
            Stream::Unix(stream) => (&*stream).read(buffer),
            Stream::Tcp(stream) => (&*stream).read(buffer),
            #[cfg(windows)]
            Stream::Pipe(stream) => (&*stream).read(buffer),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        (&*self).write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self).flush()
    }
}

impl Write for &Stream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match *self {
            #[cfg(unix)]
            Stream::Unix(stream) => (&*stream).write(buffer),
            Stream::Tcp(stream) => (&*stream).write(buffer),
            #[cfg(windows)]
            Stream::Pipe(stream) => (&*stream).write(buffer),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match *self {
            #[cfg(unix)]
            Stream::Unix(stream) => (&*stream).flush(),
            Stream::Tcp(stream) => (&*stream).flush(),
            #[cfg(windows)]
            Stream::Pipe(stream) => (&*stream).flush(),
        }
    }
}

/// A listening socket.
#[derive(Debug)]
pub enum Listener {
    #[cfg(unix)]
    Unix(UnixListener),
    Tcp(TcpListener),
    #[cfg(windows)]
    Pipe(limpid_platform::ipc::Listener),
}

impl Listener {
    /// Listen on loopback TCP at `address`, which must be a loopback one.
    pub fn bind_loopback(address: SocketAddr) -> io::Result<Self> {
        if !address.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{address} is not a loopback address"),
            ));
        }
        TcpListener::bind(address).map(Listener::Tcp)
    }

    /// Listen on the local socket at `path` (see [`Endpoint::local`]). On
    /// Unix the socket file gets mode 0600.
    pub fn bind_local(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let listener = UnixListener::bind(path)?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            Ok(Listener::Unix(listener))
        }
        #[cfg(windows)]
        limpid_platform::ipc::bind(path).map(Listener::Pipe)
    }

    /// Where a client connects to reach this listener.
    pub fn endpoint(&self, path: &Path) -> io::Result<Endpoint> {
        Ok(match self {
            #[cfg(unix)]
            Listener::Unix(_) => Endpoint::Unix(path.to_path_buf()),
            Listener::Tcp(listener) => Endpoint::Tcp(listener.local_addr()?),
            #[cfg(windows)]
            Listener::Pipe(_) => Endpoint::Pipe(path.to_path_buf()),
        })
    }

    pub fn accept(&self) -> io::Result<Stream> {
        match self {
            #[cfg(unix)]
            Listener::Unix(listener) => listener.accept().map(|(stream, _)| Stream::Unix(stream)),
            Listener::Tcp(listener) => listener.accept().map(|(stream, _)| Stream::Tcp(stream)),
            #[cfg(windows)]
            Listener::Pipe(listener) => listener.accept().map(Stream::Pipe),
        }
    }
}

#[cfg(unix)]
impl From<UnixListener> for Listener {
    fn from(listener: UnixListener) -> Self {
        Listener::Unix(listener)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_carry_bytes_both_ways_when_the_hub_is_loopback_tcp() {
        let listener = Listener::bind_loopback("127.0.0.1:0".parse().unwrap()).unwrap();
        let endpoint = listener.endpoint(Path::new("unused")).unwrap();
        let mut client = endpoint.connect().unwrap();
        let mut server = listener.accept().unwrap();
        client.write_all(b"ping").unwrap();
        let mut got = [0u8; 4];
        server.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"ping");
        server.write_all(b"pong").unwrap();
        client.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"pong");
    }

    #[test]
    fn should_refuse_to_listen_on_tcp_when_the_address_is_not_loopback() {
        let error = Listener::bind_loopback("0.0.0.0:0".parse().unwrap()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn should_trust_a_tcp_peer_only_when_the_system_says_it_is_this_user() {
        let listener = Listener::bind_loopback("127.0.0.1:0".parse().unwrap()).unwrap();
        let _client = listener
            .endpoint(Path::new("unused"))
            .unwrap()
            .connect()
            .unwrap();
        let server = listener.accept().unwrap();
        // This process is the peer: Linux and Windows can tell; macOS cannot
        // and so trusts nothing.
        assert_eq!(
            server.peer_is_this_user(),
            cfg!(any(target_os = "linux", windows))
        );
    }

    #[test]
    fn should_reach_a_local_socket_whose_path_has_spaces_and_unicode() {
        let dir =
            limpid_testkit::socket_root().join(format!("limpid conn Zoë {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("save sock");
        let listener = Listener::bind_local(&path).unwrap();
        let endpoint = Endpoint::local(&path);
        let writer = std::thread::spawn(move || {
            let mut client = endpoint.connect().unwrap();
            client.write_all(b"hello\n").unwrap();
        });
        let mut server = listener.accept().unwrap();
        let mut got = [0u8; 6];
        server.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"hello\n");
        writer.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
