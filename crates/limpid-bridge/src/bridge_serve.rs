//! `limpid bridge serve`: the local hub that plain `ssh` logins forward to.
//!
//! One long-lived hub serves every login. Each login forwards it with a line
//! in `~/.ssh/config`:
//!
//! ```text
//! RemoteForward /tmp/limpid-%r.sock ${XDG_RUNTIME_DIR}/limpid/hub.sock
//! ```
//!
//! and `limpid` on the remote finds that socket by path. Every connection
//! announces its own route, so logins stay apart on one hub exactly as they
//! did with one hub each.
//!
//! The hub socket may come from systemd socket activation (`LISTEN_FDS`), so
//! nothing runs until the first page arrives; otherwise the hub binds it. The
//! save socket the viewer pushes feedback to is always bound here: it is only
//! used for pages this process opened.
//!
//! On Windows, where `ssh` cannot forward to a Unix socket, the hub listens
//! on loopback TCP instead, at port [`DEFAULT_HUB_PORT`] unless
//! `LIMPID_BRIDGE_PORT` names another, and serves only connections from this
//! user's processes:
//!
//! ```text
//! RemoteForward /tmp/limpid-%r.sock 127.0.0.1:47213
//! ```

use crate::{
    bridge::Hub,
    bridge_import::{Importer, LauncherOpener},
    bridge_push::PushService,
};
use limpid_shared::{paths::Paths, transport::Scheme};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};
#[cfg(unix)]
use std::{
    io::ErrorKind,
    os::{
        fd::{FromRawFd, RawFd},
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
};

/// The hub socket's name in the private runtime directory.
pub const HUB_SOCKET: &str = "hub.sock";
/// The save socket's name in the private runtime directory.
pub const SAVE_SOCKET: &str = "save.sock";
/// The first descriptor systemd passes (`SD_LISTEN_FDS_START`).
#[cfg(unix)]
const FIRST_PASSED_FD: RawFd = 3;
/// The loopback port the hub listens on where it cannot use a Unix socket.
pub const DEFAULT_HUB_PORT: u16 = 47213;
/// Names another port for that hub.
pub const PORT_ENV: &str = "LIMPID_BRIDGE_PORT";

pub fn usage() -> &'static str {
    "usage: limpid bridge serve [--dark|--light]"
}

/// The theme pages open in. Only `serve` is a subcommand.
pub fn parse_args(args: &[OsString]) -> Result<Scheme, String> {
    let mut rest = args.iter().map(|arg| arg.to_string_lossy());
    match rest.next().as_deref() {
        Some("serve") => {}
        Some("--help" | "-h") | None => return Err(usage().into()),
        Some(other) => return Err(format!("unknown bridge command {other:?}; {}", usage())),
    }
    let mut scheme = Scheme::Dark;
    for arg in rest {
        match arg.as_ref() {
            "--dark" => scheme = Scheme::Dark,
            "--light" => scheme = Scheme::Light,
            other => return Err(format!("unknown option {other:?}; {}", usage())),
        }
    }
    Ok(scheme)
}

/// The port a TCP hub listens on: `value` (from [`PORT_ENV`]) when it is a
/// port number other than 0, else [`DEFAULT_HUB_PORT`].
pub fn hub_port(value: Option<&str>) -> Result<u16, String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(DEFAULT_HUB_PORT);
    };
    match value.parse::<u16>() {
        Ok(port) if port != 0 => Ok(port),
        _ => Err(format!(
            "{PORT_ENV}={value:?} is not a port number from 1 to 65535"
        )),
    }
}

/// The hub socket systemd passed to this process, if any. The variables are
/// for this process only when `LISTEN_PID` names it.
#[cfg(unix)]
pub fn activated_fd(listen_pid: Option<&str>, listen_fds: Option<&str>, pid: u32) -> Option<RawFd> {
    let listen_pid: u32 = listen_pid?.trim().parse().ok()?;
    let listen_fds: u32 = listen_fds?.trim().parse().ok()?;
    (listen_pid == pid && listen_fds >= 1).then_some(FIRST_PASSED_FD)
}

/// Bind a private (0600) socket at `path`, replacing a socket nobody listens
/// on. A live listener or a file that is not a socket is an error: this
/// never takes over another hub or deletes something it did not make.
#[cfg(unix)]
pub fn bind_fresh(path: &Path) -> Result<UnixListener, String> {
    let shown = path.display();
    let listener = match UnixListener::bind(path) {
        Ok(listener) => listener,
        Err(error) if error.kind() == ErrorKind::AddrInUse => {
            if UnixStream::connect(path).is_ok() {
                return Err(format!(
                    "{shown}: another Limpid bridge is already serving here"
                ));
            }
            let is_socket = std::fs::symlink_metadata(path)
                .map(|metadata| metadata.file_type().is_socket())
                .unwrap_or(false);
            if !is_socket {
                return Err(format!(
                    "{shown} exists and is not a socket; not replacing it"
                ));
            }
            std::fs::remove_file(path).map_err(|error| format!("{shown}: {error}"))?;
            UnixListener::bind(path).map_err(|error| format!("{shown}: {error}"))?
        }
        Err(error) => return Err(format!("{shown}: {error}")),
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("{shown}: {error}"))?;
    Ok(listener)
}

/// The private directory that holds local bridge sockets.
#[cfg(unix)]
pub fn private_directory(runtime: Option<OsString>) -> Result<PathBuf, String> {
    let directory = match runtime.filter(|value| !value.is_empty()) {
        Some(runtime) => PathBuf::from(runtime).join("limpid"),
        None => return limpid_platform::dirs::private_dir_in(Path::new("/tmp")),
    };
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("{}: {error}", directory.display()))?;
    let metadata = std::fs::metadata(&directory)
        .map_err(|error| format!("{}: {error}", directory.display()))?;
    if metadata.uid() != unsafe { libc::getuid() } {
        return Err(format!(
            "{} is owned by another user; refusing to place a bridge socket there",
            directory.display()
        ));
    }
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("{}: {error}", directory.display()))?;
    Ok(directory)
}

/// The folder that names the save pipe, under the runtime directory
/// (`%TEMP%`): a pipe's access list, not a folder's, keeps it private.
#[cfg(windows)]
pub fn private_directory(runtime: Option<OsString>) -> Result<PathBuf, String> {
    let base = match runtime.filter(|value| !value.is_empty()) {
        Some(runtime) => PathBuf::from(runtime),
        None => limpid_platform::dirs::runtime_dir()?,
    };
    let directory = base.join("limpid");
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("{}: {error}", directory.display()))?;
    Ok(directory)
}

/// Where this machine keeps the pages it imported from remote logins.
pub fn cache_dir(base: &Path) -> Result<PathBuf, String> {
    Ok(base.join("limpid/remote"))
}

/// Mark a passed descriptor close-on-exec so the viewers this hub starts do
/// not inherit the listening socket.
#[cfg(unix)]
fn close_on_exec(fd: RawFd) -> Result<(), String> {
    // SAFETY: fcntl on a descriptor number has no memory-safety requirements.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(format!(
            "the socket systemd passed (fd {fd}) is not usable: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// The hub and save socket paths under the private runtime directory.
pub fn socket_paths(runtime: Option<OsString>) -> Result<(PathBuf, PathBuf), String> {
    let directory = private_directory(runtime)?;
    Ok((directory.join(HUB_SOCKET), directory.join(SAVE_SOCKET)))
}

/// Serve until killed. `limpid` is the program the importer launches to open
/// each page.
#[cfg(unix)]
pub fn run(
    args: &[OsString],
    limpid: &Path,
    paths: &Paths,
    runtime: Option<OsString>,
) -> Result<(), String> {
    let scheme = parse_args(args)?;
    let activated = activated_fd(
        std::env::var("LISTEN_PID").ok().as_deref(),
        std::env::var("LISTEN_FDS").ok().as_deref(),
        std::process::id(),
    );
    // SAFETY: called before this process starts any thread. The variables
    // describe descriptors meant for this process, not for its children.
    unsafe {
        std::env::remove_var("LISTEN_PID");
        std::env::remove_var("LISTEN_FDS");
        std::env::remove_var("LISTEN_FDNAMES");
    }
    let (hub_path, save_path) = socket_paths(runtime)?;
    let listener = match activated {
        Some(fd) => {
            close_on_exec(fd)?;
            // SAFETY: systemd passed this listening socket to this process
            // (LISTEN_PID matched) and nothing else in it owns the descriptor.
            unsafe { UnixListener::from_raw_fd(fd) }
        }
        None => bind_fresh(&hub_path)?,
    };
    let cache = paths
        .cache
        .as_deref()
        .ok_or("a cache directory is required")?;
    let importer = Arc::new(
        Importer::new(
            cache_dir(cache)?,
            scheme,
            Arc::new(LauncherOpener::new(limpid.to_path_buf())),
        )
        .with_save_socket(save_path.clone()),
    );
    let hub = Hub::from_listener(listener, &hub_path, importer.clone())
        .map_err(|error| format!("{}: {error}", hub_path.display()))?;
    let hub = Arc::new(hub);
    let _pushes = PushService::from_listener(bind_fresh(&save_path)?, &save_path, importer, hub);
    eprintln!("limpid: bridge hub serving {}", hub_path.display());
    loop {
        std::thread::park();
    }
}

/// Serve until killed: the hub on loopback TCP, the save socket as a named
/// pipe. `limpid` is the program the importer launches to open each page.
#[cfg(windows)]
pub fn run(
    args: &[OsString],
    limpid: &Path,
    paths: &Paths,
    runtime: Option<OsString>,
) -> Result<(), String> {
    let scheme = parse_args(args)?;
    let port = hub_port(std::env::var(PORT_ENV).ok().as_deref())?;
    let (_, save_path) = socket_paths(runtime)?;
    let cache = paths
        .cache
        .as_deref()
        .ok_or("a cache directory is required")?;
    let importer = Arc::new(
        Importer::new(
            cache_dir(cache)?,
            scheme,
            Arc::new(LauncherOpener::new(limpid.to_path_buf())),
        )
        .with_save_socket(save_path.clone()),
    );
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let hub = Hub::bind_loopback(address, importer.clone()).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AddrInUse {
            format!("{address}: another Limpid bridge, or another program, is already listening here; set {PORT_ENV} to use another port")
        } else {
            format!("{address}: {error}")
        }
    })?;
    let hub = Arc::new(hub);
    let _pushes = PushService::bind(&save_path, importer, hub.clone())
        .map_err(|error| format!("{}: {error}", save_path.display()))?;
    eprintln!("limpid: bridge hub serving {}", hub.endpoint());
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[cfg(unix)]
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("limpid-serve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn should_take_the_theme_when_serve_is_given_a_scheme_flag() {
        assert_eq!(parse_args(&args(&["serve"])), Ok(Scheme::Dark));
        assert_eq!(parse_args(&args(&["serve", "--light"])), Ok(Scheme::Light));
    }

    #[test]
    fn should_refuse_when_the_subcommand_or_an_option_is_unknown() {
        assert!(parse_args(&args(&[])).unwrap_err().contains("usage"));
        assert!(parse_args(&args(&["start"])).unwrap_err().contains("start"));
        assert!(
            parse_args(&args(&["serve", "--port"]))
                .unwrap_err()
                .contains("--port")
        );
    }

    #[test]
    fn should_use_the_default_port_unless_a_valid_one_is_given() {
        assert_eq!(hub_port(None), Ok(DEFAULT_HUB_PORT));
        assert_eq!(hub_port(Some("")), Ok(DEFAULT_HUB_PORT));
        assert_eq!(hub_port(Some("  ")), Ok(DEFAULT_HUB_PORT));
        assert_eq!(hub_port(Some("5000")), Ok(5000));
        assert_eq!(hub_port(Some(" 65535 ")), Ok(65535));
        for bad in ["0", "65536", "-1", "port", "50 00", "٣"] {
            let error = hub_port(Some(bad)).unwrap_err();
            assert!(error.contains(PORT_ENV), "{bad}: {error}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn should_make_the_folder_for_the_save_pipe_when_the_runtime_directory_has_spaces() {
        let runtime = std::env::temp_dir().join(format!("limpid rt Zoë {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&runtime);
        let directory = private_directory(Some(runtime.clone().into_os_string())).unwrap();
        assert!(directory.is_dir());
        assert!(directory.starts_with(&runtime));
        let (hub, save) = socket_paths(Some(runtime.clone().into_os_string())).unwrap();
        assert_eq!(save.parent(), Some(directory.as_path()));
        assert_ne!(hub, save);
        std::fs::remove_dir_all(runtime).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn should_use_the_first_passed_fd_when_systemd_names_this_process() {
        assert_eq!(activated_fd(Some("42"), Some("1"), 42), Some(3));
        assert_eq!(activated_fd(Some("42"), Some("2"), 42), Some(3));
    }

    #[cfg(unix)]
    #[test]
    fn should_ignore_activation_when_the_variables_are_absent_malformed_or_for_another_process() {
        assert_eq!(activated_fd(None, None, 42), None);
        assert_eq!(activated_fd(Some("42"), None, 42), None);
        assert_eq!(activated_fd(Some("41"), Some("1"), 42), None);
        assert_eq!(activated_fd(Some("42"), Some("0"), 42), None);
        assert_eq!(activated_fd(Some("x"), Some("1"), 42), None);
        assert_eq!(activated_fd(Some("42"), Some("-1"), 42), None);
    }

    #[cfg(unix)]
    #[test]
    fn should_bind_a_private_socket_when_nothing_is_there() {
        let dir = scratch("fresh");
        let path = dir.join("hub.sock");
        let _listener = bind_fresh(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn should_replace_a_socket_when_nobody_listens_on_it() {
        let dir = scratch("stale");
        let path = dir.join("hub.sock");
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists(), "a dropped listener leaves its file behind");
        let listener = bind_fresh(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let _client = UnixStream::connect(&path).unwrap();
        assert!(
            listener.accept().is_ok(),
            "the new socket is the one listening"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn should_refuse_to_take_over_when_another_hub_is_listening() {
        let dir = scratch("live");
        let path = dir.join("hub.sock");
        let _first = bind_fresh(&path).unwrap();
        let error = bind_fresh(&path).unwrap_err();
        assert!(error.contains("already serving"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn should_leave_a_file_alone_when_it_is_not_a_socket() {
        let dir = scratch("file");
        let path = dir.join("hub.sock");
        std::fs::write(&path, "keep me").unwrap();
        let error = bind_fresh(&path).unwrap_err();
        assert!(error.contains("not a socket"), "{error}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep me");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn should_create_a_private_directory_when_the_runtime_directory_is_given() {
        let runtime = std::env::temp_dir().join(format!("limpid-ssh-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&runtime);
        std::fs::create_dir_all(&runtime).unwrap();
        let directory = private_directory(Some(runtime.clone().into_os_string())).unwrap();
        let mode = std::fs::metadata(&directory).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        std::fs::remove_dir_all(runtime).unwrap();
    }
}
