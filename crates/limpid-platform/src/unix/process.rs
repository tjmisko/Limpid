use std::{
    ffi::OsStr,
    io,
    process::{Child, Command, ExitStatus},
};

/// A command for a child whose stdio is piped or null. Plain on Unix.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    Command::new(program)
}

/// A child that leads its own process group (spawn it from
/// [`crate::launch::detached`]), with everything it starts.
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
        let mut child = crate::launch::detached("sh")
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let grandchild: libc::pid_t = line.trim().parse().unwrap();
        let mut group = Group::new(child);
        assert!(group.try_wait().unwrap().is_none());
        group.kill();
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(grandchild) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(grandchild), "the grandchild outlived its group");
    }
}
