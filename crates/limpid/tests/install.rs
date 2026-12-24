//! `install.sh --dry-run` shows what each mode would do without doing it.
//! Unix only: Windows installs with `install.ps1`, which `install_ps1.rs` tests.
#![cfg(unix)]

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
fn should_refuse_unknown_options() {
    let output = Command::new("bash")
        .arg(install_script())
        .arg("--wat")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown option"));
}
