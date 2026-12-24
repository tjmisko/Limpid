//! The `PATH` a terminal would have. macOS starts an app with only the system
//! folders on it, and the viewer runs reply commands, editors and typesetters
//! by name, for pages opened later from a terminal too.

use limpid_platform::process::Group;
use std::{
    ffi::OsStr,
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

/// Startup files may print; only the line that starts with this is the answer.
const MARK: &str = "limpid-path:";

/// Ask `shell`, started as a terminal starts it, for its `PATH`. `None` when
/// it does not answer within `timeout`.
pub fn from_shell(shell: impl AsRef<OsStr>, timeout: Duration) -> Option<String> {
    let mut command = Command::new(shell);
    command
        .args(["-l", "-i", "-c"])
        .arg(format!("printf '\\n%s%s\\n' {MARK} \"$PATH\""))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut group = Group::spawn(&mut command).ok()?;
    let stdout = group.take_stdout()?;
    let (answer, answered) = mpsc::channel();
    std::thread::spawn(move || {
        let found = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.strip_prefix(MARK).map(str::to_owned));
        let _ = answer.send(found);
    });
    let path = answered.recv_timeout(timeout).ok().flatten();
    group.kill();
    path.filter(|path| !path.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::PermissionsExt, path::PathBuf, time::Instant};

    fn shell(name: &str, body: &str) -> PathBuf {
        let file =
            std::env::temp_dir().join(format!("limpid-login-path-{name}-{}", std::process::id()));
        std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    #[test]
    fn should_find_the_path_when_startup_files_print_too() {
        // As a login shell would: startup output, then the command in $4.
        let shell = shell("chatty", "echo welcome\nPATH=/opt/tools:$PATH\neval \"$4\"");
        let path = from_shell(&shell, Duration::from_secs(20)).unwrap();
        assert!(path.starts_with("/opt/tools:"), "{path}");
        let _ = std::fs::remove_file(shell);
    }

    #[test]
    fn should_give_up_when_the_shell_hangs() {
        let shell = shell("hangs", "sleep 60");
        let started = Instant::now();
        assert_eq!(from_shell(&shell, Duration::from_millis(200)), None);
        assert!(started.elapsed() < Duration::from_secs(20));
        let _ = std::fs::remove_file(shell);
    }

    #[test]
    fn should_find_nothing_when_the_shell_fails_or_is_missing() {
        let shell = shell("fails", "exit 1");
        assert_eq!(from_shell(&shell, Duration::from_secs(20)), None);
        let _ = std::fs::remove_file(&shell);
        assert_eq!(from_shell(&shell, Duration::from_secs(20)), None);
    }
}
