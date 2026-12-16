//! `:!cmd`: run a command in the user's shell and collect its output.

use std::{
    path::Path,
    process::{Command, Stdio},
    sync::mpsc::{Receiver, TryRecvError, channel},
    thread,
};

/// One finished command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub command: String,
    pub output: String,
    pub success: bool,
}

/// Commands started by `:!`, with the output of those that have finished.
#[derive(Default)]
pub struct Shell {
    runs: Vec<Receiver<Run>>,
}

impl Shell {
    /// Run `command` in `dir`, the window's working directory.
    pub fn start(&mut self, command: &str, dir: &Path) {
        self.start_with(limpid_platform::launch::user_shell(command), command, dir);
    }

    /// Run `shell`, a command that runs `command`, in `dir`.
    fn start_with(&mut self, shell: Command, command: &str, dir: &Path) {
        let (sender, receiver) = channel();
        let command = command.to_owned();
        let dir = dir.to_path_buf();
        thread::spawn(move || {
            let _ = sender.send(run(shell, &command, &dir));
        });
        self.runs.push(receiver);
    }

    pub fn busy(&self) -> bool {
        !self.runs.is_empty()
    }

    /// The commands that finished since the last call.
    pub fn poll(&mut self) -> Vec<Run> {
        let mut done = Vec::new();
        self.runs.retain(|receiver| match receiver.try_recv() {
            Ok(run) => {
                done.push(run);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        done
    }
}

fn run(mut shell: Command, command: &str, dir: &Path) -> Run {
    let program = shell.get_program().to_string_lossy().into_owned();
    match shell
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            let errors = String::from_utf8_lossy(&output.stderr);
            if !errors.is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&errors);
            }
            Run {
                command: command.to_owned(),
                output: text,
                success: output.status.success(),
            }
        }
        Err(error) => Run {
            command: command.to_owned(),
            output: format!("{program}: {error}"),
            success: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    limpid_testkit::stub!();
    use std::time::{Duration, Instant};

    fn finish(shell: &mut Shell) -> Run {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(run) = shell.poll().into_iter().next() {
                return run;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("the command did not finish");
    }

    /// A command that runs `script` as a stub (see `limpid_testkit`). Its
    /// stdout also carries the test harness's own lines.
    fn sh(script: &str) -> Command {
        stub(script).command()
    }

    #[test]
    fn should_capture_stdout_and_stderr_when_the_command_writes_both() {
        let mut shell = Shell::default();
        shell.start_with(
            sh("out=out;err=err"),
            "echo out; echo err >&2",
            Path::new("/"),
        );
        assert!(shell.busy());
        let run = finish(&mut shell);
        assert!(run.success);
        assert!(run.output.contains("out"));
        assert!(run.output.contains("err"));
        assert!(!shell.busy());
    }

    #[test]
    fn should_run_in_the_directory_it_is_given() {
        let dir = limpid_platform::files::canonical(std::env::temp_dir()).unwrap();
        let mut shell = Shell::default();
        shell.start_with(sh("cwd"), "pwd -P", &dir);
        let run = finish(&mut shell);
        assert!(run.output.contains(dir.to_str().unwrap()), "{}", run.output);
    }

    #[test]
    fn should_report_failure_when_the_command_exits_non_zero() {
        let mut shell = Shell::default();
        shell.start_with(
            sh("err=bad;exit=3"),
            "echo bad >&2; exit 3",
            Path::new("/"),
        );
        let run = finish(&mut shell);
        assert!(!run.success);
        assert!(run.output.contains("bad"));
    }
}
