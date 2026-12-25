//! Test support shared by the workspace: stand-ins for the shell scripts
//! tests used as fake tools, so the same tests run where there is no `sh`.
//!
//! A test binary can run itself as a small scripted program, a *stub*. Put
//! [`stub!`] in a test module; it adds one test that does nothing in a
//! normal run and a `stub(script)` function. The [`Stub`] that returns is the
//! test binary, asked to run only that test and to do what `script` says
//! before it exits:
//!
//! ```ignore
//! limpid_testkit::stub!();
//!
//! #[test]
//! fn should_report_the_exit_code() {
//!     let status = stub("err=bad formula;exit=3").command().status().unwrap();
//!     assert_eq!(status.code(), Some(3));
//! }
//! ```
//!
//! A script is a list of steps separated by `;`, run in order:
//!
//! | step | what it does |
//! |---|---|
//! | `exit=N` | exit with status `N` |
//! | `sleep=S` | sleep `S` seconds (may be a fraction) |
//! | `out=TEXT` / `err=TEXT` | print `TEXT` and a newline to stdout / stderr |
//! | `errhex=HEX` | write the bytes `HEX` names to stderr |
//! | `flood=N` | write `N` bytes of `noise noise noise` lines to stderr |
//! | `drain` | read stdin to its end |
//! | `cat=FILE` / `append=FILE` | copy stdin to `FILE`, replacing or adding to it |
//! | `pid=FILE` | write this process's id to `FILE` |
//! | `child=FILE` | start a child that sleeps 30 s; write its id to `FILE` |
//! | `linger=S` | start a child that holds stdout and stderr open for `S` seconds |
//! | `cwd` | print the working directory to stdout |
//! | `env=FILE\|A\|B` | write the variables `A`, `B`, one value per line, to `FILE` |
//! | `args=FILE` | write the arguments after the script, one per line, to `FILE` |
//!
//! With no `exit` step the stub exits 0. Text and file names must not hold
//! `;` or a double quote, and a file name must not hold `|`.

use std::{
    ffi::OsString,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

/// The prefix of the argument that carries the script.
const MARK: &str = "stub:";

/// Adds the stub test and a `stub(script)` function to the module it is
/// used in. See the crate documentation.
#[macro_export]
macro_rules! stub {
    () => {
        /// Does nothing in a normal run; runs a script when this test binary
        /// is started as a stub (see `limpid_testkit`).
        #[test]
        fn limpid_stub() {
            $crate::run_if_asked();
        }

        #[allow(dead_code)]
        fn stub(script: &str) -> $crate::Stub {
            $crate::Stub::new(module_path!(), script)
        }

        /// Settings whose reply command is the stub running `script`.
        #[allow(dead_code)]
        fn stub_reply_settings(script: &str) -> String {
            format!(
                "[reply]\ncommand = {}\n",
                $crate::toml_string(&stub(script).shell_line())
            )
        }
    };
}

/// This test binary as a scripted program.
#[derive(Debug, Clone)]
pub struct Stub {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl Stub {
    /// `module` is `module_path!()` where [`stub!`] was used.
    pub fn new(module: &str, script: &str) -> Self {
        assert!(
            !script.contains('"'),
            "a stub script cannot hold a double quote"
        );
        // The test harness names a test without the crate: `a::b::limpid_stub`.
        let test = match module.split_once("::") {
            Some((_, rest)) => format!("{rest}::limpid_stub"),
            None => "limpid_stub".to_owned(),
        };
        Self {
            program: std::env::current_exe().expect("the test binary has a path"),
            args: vec![
                "--exact".into(),
                test,
                "--nocapture".into(),
                format!("{MARK}{script}"),
            ],
        }
    }

    /// A command that runs the stub.
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command
    }

    /// The program and its arguments as one list.
    pub fn argv(&self) -> Vec<String> {
        let mut argv = vec![self.program.to_string_lossy().into_owned()];
        argv.extend(self.args.iter().cloned());
        argv
    }

    /// One line that runs the stub in the platform's shell: `sh` on Unix,
    /// `cmd` on Windows.
    pub fn shell_line(&self) -> String {
        self.argv()
            .iter()
            .map(|word| shell_quote(word))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// `word` quoted for `sh`.
#[cfg(unix)]
pub fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// `word` quoted for `cmd`. A `%` would start a variable, and a quote
/// cannot be escaped, so neither is allowed.
#[cfg(windows)]
pub fn shell_quote(word: &str) -> String {
    assert!(!word.contains(['"', '%']), "cannot quote {word:?} for cmd");
    format!("\"{word}\"")
}

/// `text` as a TOML string, for settings a test writes out. A Windows path
/// has backslashes, which a bare `"..."` would read as escapes.
pub fn toml_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for character in text.chars() {
        match character {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// Whether process `pid` is running: neither gone nor a zombie.
#[cfg(unix)]
pub fn process_alive(pid: u32) -> bool {
    // Through `ps`, which Linux and macOS both have.
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    let state = String::from_utf8_lossy(&output.stdout);
    let state = state.trim();
    !state.is_empty() && !state.starts_with('Z')
}

/// Whether process `pid` is running.
#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .expect("tasklist runs");
    String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
}

/// Wait up to ten seconds for process `pid` to end. Returns whether it did.
pub fn wait_until_gone(pid: u32) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if !process_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    !process_alive(pid)
}

/// Read a process id another process is writing to `file`, waiting up to
/// ten seconds for it.
pub fn read_pid(file: &Path) -> u32 {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = std::fs::read_to_string(file)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no process id appeared in {}",
            file.display()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Read one line, with its newline, a byte at a time, so nothing after it
/// is taken from `reader`. A fake listener reads a request this way before
/// it writes the answer to the same stream.
pub fn read_line(reader: &mut impl std::io::Read) -> String {
    let mut line = Vec::new();
    let mut byte = [0];
    while reader.read(&mut byte).is_ok_and(|read| read == 1) {
        line.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    String::from_utf8_lossy(&line).into_owned()
}

/// A directory to make short-lived sockets under. `/tmp` on Unix, not
/// `temp_dir()`: a socket path must stay shorter than `SUN_LEN`, and the
/// macOS temporary directory uses half of it. A Commodore job on macOS may not
/// write in `/tmp`; its own temporary directory leaves about 30 characters
/// for the name of a folder here, so keep those short.
pub fn socket_root() -> PathBuf {
    let shared = PathBuf::from("/tmp");
    if cfg!(unix) && writable(&shared) {
        return shared;
    }
    std::env::temp_dir()
}

fn writable(dir: &std::path::Path) -> bool {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!("limpid-probe-{}-{next}", std::process::id()));
    let made = std::fs::create_dir(&probe).is_ok();
    let _ = std::fs::remove_dir(&probe);
    made
}

/// Run the script and exit, when this process was started as a stub.
/// Otherwise return at once.
pub fn run_if_asked() {
    let mut args = std::env::args_os();
    let Some(script) = args.by_ref().find_map(|arg| {
        arg.to_str()
            .and_then(|arg| arg.strip_prefix(MARK))
            .map(str::to_owned)
    }) else {
        return;
    };
    let rest: Vec<OsString> = args.collect();
    let code = run(&script, &rest);
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    std::process::exit(code);
}

fn run(script: &str, rest: &[OsString]) -> i32 {
    for step in script.split(';').filter(|step| !step.is_empty()) {
        let (name, value) = step.split_once('=').unwrap_or((step, ""));
        match name {
            "exit" => return value.parse().expect("exit takes a number"),
            "sleep" => sleep(value),
            "out" => println!("{value}"),
            "err" => eprintln!("{value}"),
            "errhex" => {
                let bytes: Vec<u8> = (0..value.len())
                    .step_by(2)
                    .map(|at| u8::from_str_radix(&value[at..at + 2], 16).expect("hex bytes"))
                    .collect();
                std::io::stderr().write_all(&bytes).unwrap();
            }
            "flood" => {
                let wanted: usize = value.parse().expect("flood takes a byte count");
                let line = b"noise noise noise\n";
                let mut noise = Vec::with_capacity(wanted + line.len());
                while noise.len() < wanted {
                    noise.extend_from_slice(line);
                }
                noise.truncate(wanted);
                // The reader may stop listening; that is the test's point.
                let _ = std::io::stderr().write_all(&noise);
            }
            "drain" => {
                let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            }
            "cat" | "append" => {
                let mut input = Vec::new();
                std::io::stdin().read_to_end(&mut input).unwrap();
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(name == "append")
                    .truncate(name == "cat")
                    .open(value)
                    .unwrap_or_else(|error| panic!("{value}: {error}"));
                file.write_all(&input).unwrap();
            }
            "pid" => std::fs::write(value, std::process::id().to_string()).unwrap(),
            // Both leave their child running on purpose: the test is about
            // what happens to a process that outlives the stub.
            #[allow(clippy::zombie_processes)]
            "child" => {
                let child = again("sleep=30")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                std::fs::write(value, child.id().to_string()).unwrap();
            }
            #[allow(clippy::zombie_processes)]
            "linger" => {
                // Inherits stdout and stderr, as `sleep 5 &` does in a shell.
                again(&format!("sleep={value}"))
                    .stdin(Stdio::null())
                    .spawn()
                    .unwrap();
            }
            "cwd" => println!("{}", std::env::current_dir().unwrap().display()),
            "env" => {
                let mut names = value.split('|');
                let file = names.next().expect("env takes a file");
                let values: Vec<String> = names
                    .map(|name| std::env::var(name).unwrap_or_default())
                    .collect();
                std::fs::write(file, values.join("\n")).unwrap();
            }
            "args" => {
                let lines: Vec<String> = rest
                    .iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect();
                std::fs::write(value, lines.join("\n")).unwrap();
            }
            other => panic!("unknown stub step: {other}"),
        }
    }
    0
}

fn sleep(seconds: &str) {
    let seconds: f64 = seconds.parse().expect("sleep takes seconds");
    std::thread::sleep(Duration::from_secs_f64(seconds));
}

/// This stub again, with another script.
fn again(script: &str) -> Command {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    let program = std::env::current_exe().unwrap();
    args.remove(0);
    for arg in &mut args {
        if arg.to_str().is_some_and(|arg| arg.starts_with(MARK)) {
            *arg = format!("{MARK}{script}").into();
        }
    }
    let mut command = Command::new(program);
    command.args(args);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    stub!();

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("limpid testkit {name} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn should_exit_with_the_status_the_script_names() {
        assert_eq!(stub("exit=3").command().status().unwrap().code(), Some(3));
        assert_eq!(stub("").command().status().unwrap().code(), Some(0));
    }

    #[test]
    fn should_keep_stderr_to_what_the_script_writes() {
        let output = stub("err=;err=  ;err=latex: bad formula;out=fine;exit=1")
            .command()
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).replace('\r', ""),
            "\n  \nlatex: bad formula\n"
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("fine"));
    }

    #[test]
    fn should_write_raw_bytes_when_given_hex() {
        let output = stub("errhex=626164ff").command().output().unwrap();
        assert_eq!(output.stderr, b"bad\xff");
    }

    #[test]
    fn should_copy_stdin_to_a_file_whose_name_has_spaces_and_unicode() {
        let dir = scratch("cat Zoë");
        let file = dir.join("delivered message.txt");
        for (step, expected) in [("cat", "two"), ("append", "twothree")] {
            let text = if step == "cat" { "two" } else { "three" };
            let mut child = stub(&format!("{step}={}", file.display()))
                .command()
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
            assert!(child.wait().unwrap().success());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), expected);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_run_through_the_platform_shell_when_quoted_as_one_line() {
        let dir = scratch("shell line");
        let file = dir.join("seen env.txt");
        let line = stub(&format!(
            "env={}|LIMPID_TESTKIT_A|LIMPID_TESTKIT_MISSING",
            file.display()
        ))
        .shell_line();
        #[cfg(unix)]
        let mut shell = {
            let mut shell = Command::new("sh");
            shell.arg("-c").arg(&line);
            shell
        };
        #[cfg(windows)]
        let mut shell = {
            use std::os::windows::process::CommandExt as _;
            let mut shell = Command::new("cmd");
            shell.raw_arg(format!("/S /C \"{line}\""));
            shell
        };
        let status = shell.env("LIMPID_TESTKIT_A", "a value").status().unwrap();
        assert!(status.success());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a value\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_start_a_child_that_outlives_nothing_it_is_not_told_to() {
        let dir = scratch("child");
        let file = dir.join("child.pid");
        let status = stub(&format!("child={}", file.display()))
            .command()
            .status()
            .unwrap();
        assert!(status.success());
        let child = read_pid(&file);
        assert!(process_alive(child));
        // Nothing reaps it: end it by hand.
        #[cfg(unix)]
        let _ = Command::new("kill").arg(child.to_string()).status();
        #[cfg(windows)]
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", &child.to_string()])
            .stdout(Stdio::null())
            .status();
        assert!(wait_until_gone(child));
        assert!(!process_alive(u32::MAX - 7));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_report_the_working_directory_and_trailing_arguments() {
        let dir = scratch("cwd");
        let file = dir.join("args.txt");
        let output = stub(&format!("cwd;args={}", file.display()))
            .command()
            .args(["one", "two words"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(output.status.success());
        let printed = String::from_utf8_lossy(&output.stdout);
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert!(printed.contains(name), "{printed}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\ntwo words");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_stop_at_the_newline_when_reading_a_line() {
        let mut input: &[u8] = b"first\nsecond";
        assert_eq!(read_line(&mut input), "first\n");
        assert_eq!(input, b"second");
        assert_eq!(read_line(&mut input), "second");
        assert_eq!(read_line(&mut input), "");
    }

    #[test]
    fn should_escape_backslashes_and_quotes_when_writing_a_toml_string() {
        assert_eq!(toml_string(r"C:\Users\me"), r#""C:\\Users\\me""#);
        assert_eq!(toml_string("say \"hi\"\n"), r#""say \"hi\"\n""#);
        assert_eq!(toml_string(""), "\"\"");
    }
}
