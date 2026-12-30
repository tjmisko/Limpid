//! `install.sh --dry-run` shows what each mode would do without doing it.
//! Unix only: Windows installs with `install.ps1`, which `install_ps1.rs` tests.
#![cfg(unix)]

#[cfg(target_os = "linux")]
use std::{
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Output, Stdio},
};
use std::{path::PathBuf, process::Command};

fn install_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../install.sh")
}

fn dry_run() -> (bool, String, String) {
    let output = Command::new("bash")
        .arg(install_script())
        .arg("--dry-run")
        .env("PREFIX", "/nonexistent/prefix")
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn should_install_the_three_binaries_and_sync_grammars_when_dry_running() {
    let (ok, stdout, stderr) = dry_run();
    assert!(ok, "{stderr}");
    assert!(stdout.contains("crates/limpid-core"), "{stdout}");
    assert!(stdout.contains("crates/limpid-view"), "{stdout}");
    assert!(stdout.contains("/crates/limpid --root"), "{stdout}");
    assert!(stdout.contains("grammars sync"), "{stdout}");
    assert_eq!(stdout.matches("cargo install").count(), 3, "{stdout}");
}

#[test]
fn should_say_nothing_was_installed_when_dry_running() {
    let (ok, stdout, _) = dry_run();
    assert!(ok);
    assert!(
        stdout.contains("Dry run: nothing was installed"),
        "{stdout}"
    );
    assert!(!stdout.contains("Installed Limpid"), "{stdout}");
    assert!(!PathBuf::from("/nonexistent/prefix").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn should_list_the_launcher_entry_and_icon_when_dry_running_on_linux() {
    let (ok, stdout, stderr) = dry_run();
    assert!(ok, "{stderr}");
    assert!(
        stdout
            .contains("write_launcher_entry /nonexistent/prefix/share/applications/limpid.desktop"),
        "{stdout}"
    );
    assert!(
        stdout.contains("/nonexistent/prefix/share/icons/hicolor/scalable/apps/limpid.svg"),
        "{stdout}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn should_list_the_app_when_dry_running_on_macos() {
    let (ok, stdout, stderr) = dry_run();
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains(
            "/nonexistent/prefix/bin/limpid-view --install-app /nonexistent/prefix/Applications"
        ),
        "{stdout}"
    );
}

#[test]
fn should_list_stopping_the_viewer_last_when_dry_running() {
    let (ok, stdout, stderr) = dry_run();
    assert!(ok, "{stderr}");
    let sync = stdout.find("grammars sync").expect("grammars are synced");
    let stop = stdout
        .find("+ stop_viewers")
        .expect("the viewer is stopped");
    assert!(sync < stop, "{stdout}");
}

/// A prefix whose `limpid-view` is a copy of bash, and a `cargo` that builds
/// nothing, so the script runs for real without a build.
#[cfg(target_os = "linux")]
struct FakeInstall {
    root: PathBuf,
}

#[cfg(target_os = "linux")]
impl FakeInstall {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("limpid-install-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("tools")).unwrap();
        let install = Self { root };
        write_program(&install.root.join("tools/cargo"));
        install.add_prefix("prefix");
        install.add_prefix("other");
        install
    }

    fn add_prefix(&self, name: &str) {
        let bin = self.root.join(name).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        write_program(&bin.join("limpid-core"));
        std::fs::copy("/bin/bash", bin.join("limpid-view")).unwrap();
    }

    /// Start `prefix`'s viewer, which runs `on_term` when asked to stop.
    fn start_viewer(&self, prefix: &str, on_term: &str) -> Viewer {
        let script = format!("trap '{on_term}' TERM; echo ready; while :; do sleep 0.05; done");
        let mut child = Command::new(self.root.join(prefix).join("bin/limpid-view"))
            .args(["-c", &script])
            .current_dir(&self.root)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "ready\n");
        Viewer(child)
    }

    fn run(&self) -> Output {
        let path = format!(
            "{}:{}",
            self.root.join("tools").display(),
            std::env::var("PATH").unwrap()
        );
        Command::new("bash")
            .arg(install_script())
            .env("PREFIX", self.root.join("prefix"))
            .env("PATH", path)
            .env("LIMPID_STOP_TIMEOUT", "1")
            .output()
            .unwrap()
    }
}

#[cfg(target_os = "linux")]
impl Drop for FakeInstall {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Killed when dropped, so a failed test leaves nothing running.
#[cfg(target_os = "linux")]
struct Viewer(Child);

#[cfg(target_os = "linux")]
impl Viewer {
    fn running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

#[cfg(target_os = "linux")]
impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A program that does nothing and succeeds.
#[cfg(target_os = "linux")]
fn write_program(path: &Path) {
    std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn should_let_the_running_viewer_save_and_exit_when_its_program_was_replaced() {
    let install = FakeInstall::new("save");
    let mut viewer = install.start_viewer("prefix", "echo page > saved; exit 0");
    // Cargo replaces the program under a running viewer.
    let program = install.root.join("prefix/bin/limpid-view");
    std::fs::remove_file(&program).unwrap();
    std::fs::copy("/bin/bash", &program).unwrap();

    let output = install.run();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout.contains("Saved and closed the running viewer"),
        "{output:?}"
    );
    assert!(!viewer.running());
    assert!(install.root.join("saved").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn should_leave_the_viewer_running_and_say_so_when_it_does_not_exit() {
    let install = FakeInstall::new("refuse");
    let mut viewer = install.start_viewer("prefix", ":");
    let output = install.run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{output:?}");
    assert!(stderr.contains("did not close"), "{output:?}");
    assert!(viewer.running(), "never killed: it may hold unsaved work");
}

#[cfg(target_os = "linux")]
#[test]
fn should_leave_a_viewer_alone_when_it_runs_from_another_prefix() {
    let install = FakeInstall::new("other");
    let mut viewer = install.start_viewer("other", "exit 0");
    let output = install.run();
    assert!(output.status.success(), "{output:?}");
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("running viewer"),
        "{output:?}"
    );
    assert!(viewer.running());
}

#[test]
fn should_refuse_unknown_options() {
    let output = Command::new("bash")
        .arg(install_script())
        .arg("--wat")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown option"));
}
