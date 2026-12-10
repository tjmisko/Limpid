use std::{
    ffi::OsStr,
    io,
    os::windows::process::CommandExt,
    process::{Child, ChildStderr, ChildStdout, Command, ExitStatus},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A command for a child whose stdio is piped or null. On Windows it gets
/// no console window: the viewer is a GUI-subsystem program, so each console
/// child would otherwise flash a window. A child that should write to the
/// caller's console must not come from here.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// A child started detached, with everything it starts. [`Group::spawn`] is
/// the only way to make one.
#[derive(Debug)]
pub struct Group {
    child: Child,
}

impl Group {
    /// Start `command` detached, in a process group of its own (the flags
    /// of [`crate::launch::detached`]). Set its arguments and stdio first.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command.creation_flags(crate::launch::DETACHED_FLAGS);
        command.spawn().map(|child| Self { child })
    }

    /// The child's piped stderr, once.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// The child's piped stdout, once.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Kill the child, then reap it.
    // WINDOWS-TODO(B): put the child in a Job Object with
    // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE and terminate the job, so its
    // descendants die too. Today only the child is killed.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Call `notify` each time the process is asked to stop, until it returns
/// `false`.
// WINDOWS-TODO(B): nothing asks yet. Hook console control events
// (SetConsoleCtrlHandler) and session end (WM_QUERYENDSESSION) so a closing
// session saves pages the way SIGTERM does on Unix.
pub fn on_shutdown(notify: impl FnMut() -> bool + Send + 'static) -> io::Result<()> {
    drop(notify);
    Ok(())
}
