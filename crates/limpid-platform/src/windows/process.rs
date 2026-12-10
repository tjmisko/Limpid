use std::{
    ffi::OsStr,
    io,
    os::windows::process::CommandExt,
    process::{Child, Command, ExitStatus},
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

/// A child started from [`crate::launch::detached`], with everything it starts.
#[derive(Debug)]
pub struct Group {
    child: Child,
}

impl Group {
    pub fn new(child: Child) -> Self {
        Self { child }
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
