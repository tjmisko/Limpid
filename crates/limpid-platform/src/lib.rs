pub mod clipboard;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

pub use clipboard::{copy as copy_to_clipboard, paste as read_clipboard};
#[cfg(unix)]
pub use unix::{create_private, detached, shell};
#[cfg(windows)]
pub use windows::{create_private, detached, shell};

#[cfg(unix)]
pub mod dirs {
    pub use super::unix::*;
}

#[cfg(windows)]
pub mod dirs {
    pub use super::windows::*;
}

#[cfg(unix)]
pub mod launch {
    pub use super::unix::{detached, shell};
}

#[cfg(windows)]
pub mod launch {
    pub use super::windows::{detached, shell};
}

#[cfg(unix)]
pub mod files {
    pub use super::unix::{create_private, find_executable, is_executable};
}

#[cfg(windows)]
pub mod files {
    pub use super::windows::{create_private, find_executable, is_executable};
}

#[cfg(unix)]
pub mod ipc {
    pub use super::unix::{
        Incoming, Listener, Stream, address, bind, connect, set_read_timeout, set_write_timeout,
    };
}

#[cfg(windows)]
pub mod ipc {
    pub use super::windows::{
        Incoming, Listener, Stream, address, bind, connect, set_read_timeout, set_write_timeout,
    };
}

/// An `OsString` from raw bytes, such as one name in `git ls-files -z`
/// output. Exact on Unix, where names are bytes; on Windows, where names are
/// UTF-16, bytes that are not UTF-8 are replaced.
#[cfg(unix)]
pub fn os_string_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(bytes).to_os_string()
}

#[cfg(windows)]
pub fn os_string_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    String::from_utf8_lossy(bytes).into_owned().into()
}
