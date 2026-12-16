use std::{ffi::OsStr, os::unix::process::CommandExt, process::Command};

pub fn detached(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command.process_group(0);
    command
}

pub fn shell(script: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(script);
    command
}

/// `script` in the user's shell: `$SHELL -c`, else `sh -c`.
pub fn user_shell(script: impl AsRef<OsStr>) -> Command {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "sh".into());
    let mut command = Command::new(shell);
    command.arg("-c").arg(script);
    command
}

/// `text` as one word of a command line for [`shell`]: quoted only when
/// `sh` would otherwise split or expand it.
pub fn shell_word(text: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte);
    if !text.is_empty() && text.bytes().all(plain) {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_quote_a_word_only_when_a_shell_would_split_it() {
        assert_eq!(
            shell_word("/usr/local/bin/limpid-core"),
            "/usr/local/bin/limpid-core"
        );
        assert_eq!(
            shell_word("/my tools/limpid-core"),
            "'/my tools/limpid-core'"
        );
        assert_eq!(shell_word("/it's/$HOME/a\"b"), "'/it'\\''s/$HOME/a\"b'");
        assert_eq!(shell_word("/café/limpid-core"), "'/café/limpid-core'");
        assert_eq!(shell_word(""), "''");
    }

    #[test]
    fn should_reach_the_program_as_one_argument_when_the_word_is_quoted() {
        for word in ["plain", "two words", "it's", "$HOME \"x\" `y`", ""] {
            let output = shell(format!("printf '%s' {}", shell_word(word)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&output.stdout), word);
        }
    }

    /// Through `ps`, which Linux and macOS both have; there is no /proc on macOS.
    fn process_group_of(pid: u32) -> u32 {
        let output = Command::new("ps")
            .args(["-o", "pgid=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    #[test]
    fn should_lead_its_own_process_group_when_detached() {
        let mut child = detached("sleep").arg("5").spawn().unwrap();
        let child_group = process_group_of(child.id());
        let own_group = process_group_of(std::process::id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(child_group, child.id());
        assert_ne!(child_group, own_group);
    }

    #[test]
    fn should_run_the_script_through_the_users_shell_else_sh() {
        let _guard = crate::os::serial();
        let saved = std::env::var_os("SHELL");
        unsafe { std::env::set_var("SHELL", "/bin/sh") };
        let output = user_shell("printf \"$0\"").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "/bin/sh");
        unsafe { std::env::remove_var("SHELL") };
        let output = user_shell("printf \"$0\"").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "sh");
        match saved {
            Some(shell) => unsafe { std::env::set_var("SHELL", shell) },
            None => unsafe { std::env::remove_var("SHELL") },
        }
    }

    #[test]
    fn should_run_the_script_through_sh() {
        let output = shell("printf 'hello'").output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "hello");
    }
}
