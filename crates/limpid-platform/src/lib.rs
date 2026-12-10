//! Everything limpid does differently per operating system. Each OS has a
//! module (`unix`, `windows`) with the same submodules; the one for the target
//! is `os`, and its public submodules are re-exported here under neutral names.

pub mod clipboard;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as os;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as os;

pub use clipboard::{copy as copy_to_clipboard, paste as read_clipboard};
pub use os::{dirs, files, ipc, launch};
pub use os::{files::create_private, launch::detached, launch::shell};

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
