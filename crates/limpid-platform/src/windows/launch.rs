use std::{
    ffi::{OsStr, OsString},
    os::windows::process::CommandExt,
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

/// `text` as one word of a command line for [`shell`]: in double quotes
/// when `cmd` would otherwise split it or read an operator in it. A file
/// name cannot hold a double quote, so there is none to escape; a `%` is
/// left as it is and `cmd` may expand a variable there.
pub fn shell_word(text: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_@+=:,./\\-".contains(&byte);
    if !text.is_empty() && text.bytes().all(plain) {
        return text.to_owned();
    }
    format!("\"{text}\"")
}

fn cmd_script(command: &mut Command, script: &OsStr) {
    let mut line = OsString::from("/S /C \"");
    line.push(script);
    line.push("\"");
    command.raw_arg(line);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::{Env, serial};

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).trim().to_owned()
    }

    #[test]
    fn should_quote_a_word_only_when_cmd_would_split_it() {
        assert_eq!(
            shell_word(r"C:\Users\me\.local\bin\limpid-core.exe"),
            r"C:\Users\me\.local\bin\limpid-core.exe"
        );
        assert_eq!(
            shell_word(r"C:\my tools\limpid-core.exe"),
            r#""C:\my tools\limpid-core.exe""#
        );
        assert_eq!(shell_word(r"C:\a&b\x.exe"), r#""C:\a&b\x.exe""#);
        assert_eq!(shell_word(r"C:\Zoë\x.exe"), r#""C:\Zoë\x.exe""#);
        assert_eq!(shell_word(""), "\"\"");
    }

    #[test]
    fn should_run_the_script_through_cmd() {
        let output = shell("echo hello").output().unwrap();
        assert!(output.status.success());
        assert_eq!(text(&output.stdout), "hello");
    }

    #[test]
    fn should_keep_quotes_and_operators_as_cmd_reads_them() {
        // The quotes reach `cmd` unescaped, so `&&` inside them is text and
        // the one outside joins two commands.
        let output = shell(r#"echo "a && b" && echo second"#).output().unwrap();
        assert!(output.status.success());
        let printed = text(&output.stdout);
        let lines: Vec<&str> = printed.lines().map(str::trim).collect();
        assert_eq!(lines, [r#""a && b""#, "second"]);
    }

    #[test]
    fn should_report_the_exit_code_of_the_script() {
        let status = shell("exit 7").status().unwrap();
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn should_run_a_program_whose_path_has_spaces_when_it_is_quoted() {
        let dir = std::env::temp_dir().join(format!("limpid launch Zoë {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("say it.cmd");
        std::fs::write(&script, "@echo ran %1\r\n").unwrap();
        let output = shell(format!("\"{}\" twice", script.display()))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            text(&output.stderr)
        );
        assert_eq!(text(&output.stdout), "ran twice");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_run_the_script_through_comspec_else_cmd() {
        let _guard = serial();
        let env = Env::new(&["COMSPEC"]);
        let output = user_shell("echo fallback").output().unwrap();
        assert_eq!(text(&output.stdout), "fallback");
        env.set("COMSPEC", r"C:\no such\shell.exe");
        assert!(user_shell("echo never").output().is_err());
        env.set("COMSPEC", "");
        let output = user_shell("echo empty").output().unwrap();
        assert_eq!(text(&output.stdout), "empty");
    }

    #[test]
    fn should_start_a_detached_program_without_a_console() {
        let mut child = detached("cmd").args(["/C", "exit 0"]).spawn().unwrap();
        assert!(child.wait().unwrap().success());
    }
}
