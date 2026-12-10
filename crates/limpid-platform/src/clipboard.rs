//! The system clipboard: a configured shell command for each direction, else
//! the tool the platform provides, found on `PATH` when it is a program.

use std::{
    env,
    io::Read,
    process::{Command, Stdio},
    sync::RwLock,
    time::{Duration, Instant},
};

use crate::os::{
    clipboard::{native_copy, native_read, pipe_into},
    files::find_executable,
    launch::shell,
};

/// How long a paste waits for the clipboard owner before giving up, so a
/// stuck `wl-paste` cannot freeze the window.
pub const CLIPBOARD_TIMEOUT: Duration = Duration::from_millis(1500);

/// The `[clipboard]` setting. Each is a shell command, empty to detect: `copy`
/// reads the text on stdin, `paste` prints the clipboard on stdout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commands {
    pub copy: String,
    pub paste: String,
}

static CONFIGURED: RwLock<Commands> = RwLock::new(Commands {
    copy: String::new(),
    paste: String::new(),
});

/// Set the commands every later [`copy`] and [`paste`] in this process uses.
pub fn configure(commands: Commands) {
    *CONFIGURED
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = commands;
}

fn configured() -> Commands {
    CONFIGURED
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    /// Linux and the BSDs: Wayland or X11.
    Unix,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Copy,
    Paste,
}

/// What reaches the clipboard in one direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    /// The operating system's own API (Windows).
    Native,
    /// A program and its arguments.
    Program(&'static [&'static str]),
}

const WL_COPY: &[&str] = &["wl-copy"];
const WL_PASTE: &[&str] = &["wl-paste", "--no-newline"];
const XCLIP_COPY: &[&str] = &["xclip", "-selection", "clipboard"];
const XCLIP_PASTE: &[&str] = &["xclip", "-selection", "clipboard", "-o"];
const XSEL_COPY: &[&str] = &["xsel", "--clipboard", "--input"];
const XSEL_PASTE: &[&str] = &["xsel", "--clipboard", "--output"];
const PBCOPY: &[&str] = &["pbcopy"];
const PBPASTE: &[&str] = &["pbpaste"];

/// The clipboard tool for `direction`. `session` says whether an environment
/// variable is set and non-empty; `on_path` whether a program is installed.
/// Wayland's tools come first, then X11's (which also serve XWayland).
pub fn detect(
    direction: Direction,
    platform: Platform,
    session: impl Fn(&str) -> bool,
    on_path: impl Fn(&str) -> bool,
) -> Result<Tool, String> {
    let pick = |copy: &'static [&'static str], paste: &'static [&'static str]| match direction {
        Direction::Copy => copy,
        Direction::Paste => paste,
    };
    match platform {
        Platform::Windows => return Ok(Tool::Native),
        Platform::MacOs => return Ok(Tool::Program(pick(PBCOPY, PBPASTE))),
        Platform::Unix => {}
    }
    let wayland = session("WAYLAND_DISPLAY");
    let x11 = session("DISPLAY");
    let mut candidates = Vec::new();
    if wayland {
        candidates.push(pick(WL_COPY, WL_PASTE));
    }
    if x11 {
        candidates.push(pick(XCLIP_COPY, XCLIP_PASTE));
        candidates.push(pick(XSEL_COPY, XSEL_PASTE));
    }
    if let Some(found) = candidates.iter().find(|argv| on_path(argv[0])) {
        return Ok(Tool::Program(found));
    }
    let hint = "or set [clipboard] copy and paste in config.toml";
    Err(match (wayland, x11) {
        (false, false) => {
            format!("no display for the clipboard (WAYLAND_DISPLAY and DISPLAY are unset); {hint}")
        }
        _ => {
            let names: Vec<&str> = candidates.iter().map(|argv| argv[0]).collect();
            format!(
                "no clipboard tool found (looked for {}); install one {hint}",
                names.join(", ")
            )
        }
    })
}

fn session(name: &str) -> bool {
    env::var_os(name).is_some_and(|value| !value.is_empty())
}

fn on_path(program: &str) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|dir| find_executable(&dir.join(program)).is_some())
}

fn command(argv: &[&str]) -> Command {
    let mut command = Command::new(argv[0]);
    command.args(&argv[1..]);
    command
}

/// Put `text` on the clipboard with the configured command, else the detected tool.
pub fn copy(text: impl AsRef<str>) -> Result<(), String> {
    copy_with(&configured().copy, text.as_ref())
}

/// The clipboard's text, read with the configured command, else the detected tool.
pub fn paste() -> Result<String, String> {
    paste_with(&configured().paste)
}

/// [`copy`] with `configured` in place of the `[clipboard]` setting.
pub fn copy_with(configured: &str, text: &str) -> Result<(), String> {
    if !configured.trim().is_empty() {
        return pipe_into(shell(configured), text);
    }
    match detect(Direction::Copy, Platform::current(), session, on_path)? {
        Tool::Native => native_copy(text),
        Tool::Program(argv) => pipe_into(command(argv), text),
    }
}

/// [`paste`] with `configured` in place of the `[clipboard]` setting.
pub fn paste_with(configured: &str) -> Result<String, String> {
    if !configured.trim().is_empty() {
        return read_from(shell(configured));
    }
    match detect(Direction::Paste, Platform::current(), session, on_path)? {
        Tool::Native => native_read(),
        Tool::Program(argv) => read_from(command(argv)),
    }
}

/// Run `command` and return its stdout, killing it after [`CLIPBOARD_TIMEOUT`].
fn read_from(mut command: Command) -> Result<String, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            break status;
        }
        if started.elapsed() > CLIPBOARD_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{program}: timed out"));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let bytes = reader
        .join()
        .map_err(|_| format!("{program}: reader panicked"))?
        .map_err(|error| format!("{program}: {error}"))?;
    if !status.success() {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let reason = stderr.trim();
        return Err(if reason.is_empty() {
            format!("{program}: {status}")
        } else {
            format!("{program}: {reason}")
        });
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(direction: Direction, vars: &[&str], installed: &[&str]) -> Result<Tool, String> {
        detect(
            direction,
            Platform::Unix,
            |name| vars.contains(&name),
            |program| installed.contains(&program),
        )
    }

    #[test]
    fn should_pick_wl_clipboard_when_running_under_wayland() {
        let vars = ["WAYLAND_DISPLAY", "DISPLAY"];
        let all = ["wl-copy", "wl-paste", "xclip", "xsel"];
        assert_eq!(
            unix(Direction::Copy, &vars, &all),
            Ok(Tool::Program(WL_COPY))
        );
        assert_eq!(
            unix(Direction::Paste, &vars, &all),
            Ok(Tool::Program(WL_PASTE))
        );
    }

    #[test]
    fn should_fall_back_to_xclip_then_xsel_when_wl_clipboard_is_missing_under_xwayland() {
        let vars = ["WAYLAND_DISPLAY", "DISPLAY"];
        assert_eq!(
            unix(Direction::Copy, &vars, &["xclip", "xsel"]),
            Ok(Tool::Program(XCLIP_COPY))
        );
        assert_eq!(
            unix(Direction::Paste, &vars, &["xsel"]),
            Ok(Tool::Program(XSEL_PASTE))
        );
    }

    #[test]
    fn should_not_offer_x11_tools_when_only_wayland_is_running() {
        let error = unix(Direction::Copy, &["WAYLAND_DISPLAY"], &["xclip"]).unwrap_err();
        assert!(error.contains("looked for wl-copy)"), "{error}");
        assert!(error.contains("[clipboard]"), "{error}");
    }

    #[test]
    fn should_ignore_wl_clipboard_when_only_x11_is_running() {
        assert_eq!(
            unix(Direction::Copy, &["DISPLAY"], &["wl-copy", "xsel"]),
            Ok(Tool::Program(XSEL_COPY))
        );
    }

    #[test]
    fn should_name_every_tool_it_looked_for_when_none_is_installed() {
        let error = unix(Direction::Paste, &["WAYLAND_DISPLAY", "DISPLAY"], &[]).unwrap_err();
        assert!(
            error.contains("looked for wl-paste, xclip, xsel"),
            "{error}"
        );
    }

    #[test]
    fn should_say_there_is_no_display_when_neither_session_variable_is_set() {
        let error = unix(Direction::Copy, &[], &["wl-copy", "xclip"]).unwrap_err();
        assert!(error.contains("no display"), "{error}");
    }

    #[test]
    fn should_use_pbcopy_and_pbpaste_on_macos_without_a_display_variable() {
        let none = |_: &str| false;
        assert_eq!(
            detect(Direction::Copy, Platform::MacOs, none, none),
            Ok(Tool::Program(PBCOPY))
        );
        assert_eq!(
            detect(Direction::Paste, Platform::MacOs, none, none),
            Ok(Tool::Program(PBPASTE))
        );
    }

    #[test]
    fn should_use_the_native_api_on_windows() {
        let none = |_: &str| false;
        assert_eq!(
            detect(Direction::Copy, Platform::Windows, none, none),
            Ok(Tool::Native)
        );
    }

    #[cfg(unix)]
    #[test]
    fn should_run_the_configured_commands_instead_of_detecting() {
        let dir = env::temp_dir().join(format!(
            "limpid-clipboard-configured-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("clipboard");
        let copy = format!("cat > '{}'", file.display());
        let paste = format!("cat '{}'", file.display());
        copy_with(&copy, "héllo\nworld\n").unwrap();
        assert_eq!(paste_with(&paste).unwrap(), "héllo\nworld\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn should_report_a_failing_configured_command_with_its_stderr() {
        let error = copy_with("echo nope >&2; exit 3", "x").unwrap_err();
        assert!(error.contains("nope"), "{error}");
        let error = paste_with("echo gone >&2; exit 4").unwrap_err();
        assert!(error.contains("gone"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn should_time_out_a_paste_command_that_never_finishes() {
        let started = Instant::now();
        let error = paste_with("sleep 5").unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(4));
    }
}
