//! Everything limpid does differently per operating system. Each OS has a
//! module (`unix`, `windows`) with the same submodules; the one for the target
//! is `os`, and its public submodules are re-exported here under neutral names,
//! next to the few helpers that are the same everywhere.

#[cfg(unix)]
pub mod bundle;
pub mod clipboard;
pub mod file_url;
pub mod library;
mod verbatim;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as os;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as os;

pub use clipboard::{copy as copy_to_clipboard, paste as read_clipboard};
pub use os::{dirs, files, fonts, ipc, net};
pub use os::{files::create_private, launch::detached, launch::shell};

/// Starting programs that outlive the call: detached viewers, shells, the
/// desktop's opener.
pub mod launch {
    pub use crate::os::launch::*;

    /// The program that opens a file in the desktop's default application on
    /// `os` (as in [`std::env::consts::OS`]). On Windows that is Explorer:
    /// given a file, it opens it the way a double click would.
    pub fn opener(os: &str) -> &'static str {
        match os {
            "macos" => "open",
            "windows" => "explorer",
            _ => "xdg-open",
        }
    }
}

/// Child processes: how they are made, found, and killed, and how this
/// process hears that it should stop.
pub mod process {
    pub use crate::os::process::*;
    use std::path::PathBuf;

    /// `name` next to the running executable, when a file is there: the
    /// install puts limpid's binaries side by side. `name` has no extension;
    /// the platform's (`.exe` on Windows) is added.
    pub fn exe_sibling(name: &str) -> Option<PathBuf> {
        let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        std::env::current_exe()
            .ok()
            .map(|exe| exe.with_file_name(file))
            .filter(|candidate| candidate.is_file())
    }

    /// [`exe_sibling`], else `name` alone for the system to find on `PATH`.
    pub fn exe_sibling_or_path(name: &str) -> PathBuf {
        exe_sibling(name).unwrap_or_else(|| PathBuf::from(name))
    }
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

#[cfg(test)]
mod tests {
    use super::{launch::opener, process::*};

    #[test]
    fn should_name_the_desktop_opener_for_each_os() {
        assert_eq!(opener("linux"), "xdg-open");
        assert_eq!(opener("freebsd"), "xdg-open");
        assert_eq!(opener("macos"), "open");
        assert_eq!(opener("windows"), "explorer");
    }

    #[test]
    fn should_find_a_sibling_of_the_running_executable() {
        let exe = std::env::current_exe().unwrap();
        let file = exe.file_name().unwrap().to_str().unwrap();
        let name = file
            .strip_suffix(std::env::consts::EXE_SUFFIX)
            .unwrap_or(file);
        assert_eq!(exe_sibling(name), Some(exe.clone()));
        assert_eq!(exe_sibling_or_path(name), exe);
    }

    #[test]
    fn should_fall_back_to_the_bare_name_when_there_is_no_sibling() {
        assert_eq!(exe_sibling("limpid-no-such-binary"), None);
        assert_eq!(
            exe_sibling_or_path("limpid-no-such-binary"),
            std::path::PathBuf::from("limpid-no-such-binary")
        );
    }

    #[test]
    fn should_not_take_a_directory_for_a_sibling() {
        assert_eq!(exe_sibling(".."), None);
    }
}
