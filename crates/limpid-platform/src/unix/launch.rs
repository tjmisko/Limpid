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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn should_run_the_script_through_sh() {
        let output = shell("printf 'hello'").output().unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "hello");
    }
}
