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

pub fn address(path: &Path) -> io::Result<Name<'static>> {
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
