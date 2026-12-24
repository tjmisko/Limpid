//! `install.ps1 -DryRun` shows what the Windows install would do without
//! doing it.
#![cfg(windows)]

use std::{path::PathBuf, process::Command};

fn install_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(r"..\..\install.ps1")
}

fn run(arguments: &[&str]) -> (bool, String, String) {
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(install_script())
        .args(arguments)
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
    let (ok, stdout, stderr) = run(&["-DryRun", "-Prefix", r"Z:\no such\prefix"]);
    assert!(ok, "{stderr}");
    assert_eq!(stdout.matches("+ cargo install").count(), 3, "{stdout}");
    for krate in ["limpid-core", "limpid-view", "limpid"] {
        assert!(
            stdout.contains(&format!(r"crates\{krate} --root")),
            "{stdout}"
        );
    }
    // A prefix with a space stays one argument.
    assert!(stdout.contains(r#"--root "Z:\no such\prefix""#), "{stdout}");
    assert!(
        stdout.contains(r"Z:\no such\prefix\bin\limpid-core.exe grammars sync")
            || stdout.contains(r#"limpid-core.exe" grammars sync"#),
        "{stdout}"
    );
    assert!(
        stdout.contains("Dry run: nothing was installed"),
        "{stdout}"
    );
    assert!(!stdout.contains("Installed Limpid"), "{stdout}");
}

#[test]
fn should_only_announce_the_path_change_when_dry_running() {
    let (ok, stdout, stderr) = run(&["-DryRun", "-Prefix", r"Z:\no such\prefix"]);
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains(r"+ add Z:\no such\prefix\bin to your user PATH"),
        "{stdout}"
    );
}

#[test]
fn should_only_announce_the_start_menu_entry_when_dry_running() {
    let (ok, stdout, stderr) = run(&["-DryRun", "-Prefix", r"Z:\no such\prefix"]);
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains(r"Limpid.lnk for Z:\no such\prefix\bin\limpid-view.exe"),
        "{stdout}"
    );
}

#[test]
fn should_leave_the_start_menu_alone_when_asked() {
    let (ok, stdout, stderr) = run(&["-DryRun", "-NoStartMenu", "-Prefix", r"Z:\no such\prefix"]);
    assert!(ok, "{stderr}");
    assert!(!stdout.contains("Limpid.lnk"), "{stdout}");
}

#[test]
fn should_leave_path_alone_when_asked() {
    let (ok, stdout, stderr) = run(&["-DryRun", "-NoPath", "-Prefix", r"Z:\no such\prefix"]);
    assert!(ok, "{stderr}");
    assert!(!stdout.contains("PATH"), "{stdout}");
}

#[test]
fn should_refuse_unknown_options() {
    let (ok, _, stderr) = run(&["-Wat"]);
    assert!(!ok);
    assert!(stderr.contains("Wat"), "{stderr}");
}
