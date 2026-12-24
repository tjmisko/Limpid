use std::{
    ffi::OsStr,
    io,
    os::unix::process::CommandExt,
    process::{Child, ChildStderr, ChildStdout, Command, ExitStatus},
};

/// A command for a child whose stdio is piped or null. Plain on Unix.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    Command::new(program)
}

/// A child that leads its own process group, with everything it starts.
/// [`Group::spawn`] is the only way to make one, so the child is always in a
/// group of its own.
#[derive(Debug)]
pub struct Group {
    child: Child,
}

impl Group {
    /// Start `command` as the leader of a new process group. Set its
    /// arguments and stdio first.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command.process_group(0);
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

    /// Kill the child and its descendants, then reap the child.
    pub fn kill(&mut self) {
        // SAFETY: the child leads its own process group, so the group id is
        // the child's pid; killing a gone group is harmless.
        unsafe {
            libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Call `notify` on a thread of its own each time the process is asked to
/// stop (SIGINT, SIGTERM), until it returns `false`.
pub fn on_shutdown(mut notify: impl FnMut() -> bool + Send + 'static) -> io::Result<()> {
    use signal_hook::{
        consts::{SIGINT, SIGTERM},
        iterator::Signals,
    };
    let mut signals = Signals::new([SIGINT, SIGTERM])?;
    std::thread::spawn(move || {
        for _ in signals.forever() {
            if !notify() {
                break;
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
        time::{Duration, Instant},
    };

    /// Neither gone nor a zombie, through `ps`, which Linux and macOS both have.
    fn alive(pid: libc::pid_t) -> bool {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&output.stdout);
        let state = state.trim();
        !state.is_empty() && !state.starts_with('Z')
    }

    #[test]
    fn should_kill_the_children_of_a_group_when_it_is_killed() {
        let mut group = Group::spawn(
            Command::new("sh")
                .args(["-c", "sleep 30 & echo $!; wait"])
                .stdout(Stdio::piped()),
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(group.take_stdout().unwrap())
            .read_line(&mut line)
            .unwrap();
        let grandchild: libc::pid_t = line.trim().parse().unwrap();
        assert!(group.try_wait().unwrap().is_none());
        group.kill();
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(grandchild) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(grandchild), "the grandchild outlived its group");
    }
}
