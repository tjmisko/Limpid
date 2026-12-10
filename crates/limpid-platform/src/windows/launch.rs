use std::{ffi::OsStr, os::windows::process::CommandExt, process::Command};

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

pub fn detached(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    command
}

pub fn shell(script: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new("cmd");
    command.arg("/C").arg(script);
    command
}
