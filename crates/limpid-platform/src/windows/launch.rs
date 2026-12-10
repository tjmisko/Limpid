use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::process::CommandExt,
    path::Path,
    process::Command,
};

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
/// The creation flags of a detached child: no console, a process group of its own.
pub(crate) const DETACHED_FLAGS: u32 = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;

pub fn detached(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(DETACHED_FLAGS);
    command
}

/// `script` through `cmd /S /C "<script>"`. `arg` would quote the script for
/// the MSVC runtime (backslash-escaping each `"`), which `cmd` does not
/// parse, so the line goes through `raw_arg`: with `/S`, `cmd` strips the
/// outer pair of quotes and runs the rest as written.
pub fn shell(script: impl AsRef<OsStr>) -> Command {
    let mut command = crate::process::command("cmd");
    cmd_script(&mut command, script.as_ref());
    command
}

/// `script` in the user's shell: `%COMSPEC% /S /C`, else `cmd /S /C`.
pub fn user_shell(script: impl AsRef<OsStr>) -> Command {
    let shell = std::env::var_os("COMSPEC")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "cmd".into());
    let mut command = crate::process::command(shell);
    cmd_script(&mut command, script.as_ref());
    command
}

fn cmd_script(command: &mut Command, script: &OsStr) {
    let mut line = OsString::from("/S /C \"");
    line.push(script);
    line.push("\"");
    command.raw_arg(line);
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
