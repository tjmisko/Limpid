use std::{ffi::OsStr, io, os::windows::process::CommandExt, path::Path, process::Command};

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

pub fn detached(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    command
}

// WINDOWS-TODO(B): cmd does not parse its command line the way `arg` quotes
// it; a script with quotes may need `raw_arg`.
pub fn shell(script: impl AsRef<OsStr>) -> Command {
    let mut command = crate::process::command("cmd");
    command.arg("/C").arg(script);
    command
}

/// `script` in the user's shell: `%COMSPEC% /C`, else `cmd /C`.
pub fn user_shell(script: impl AsRef<OsStr>) -> Command {
    let shell = std::env::var_os("COMSPEC")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "cmd".into());
    let mut command = crate::process::command(shell);
    command.arg("/C").arg(script);
    command
}

/// Open `path` in the program the desktop associates with it.
// WINDOWS-TODO(B): ShellExecuteW with the "open" verb.
pub fn open_default(path: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "cannot open {} yet on Windows; set view.open_command",
            path.display()
        ),
    ))
}
