//! `limpid-view` with no arguments is what the Dock, the Start menu and a
//! double click run.
#![cfg(unix)]

use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

#[test]
fn should_ask_the_running_viewer_for_the_recent_files_when_started_from_a_menu() {
    let root = std::env::temp_dir().join(format!("limpid-menu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("limpid-view-dark.sock");
    let listener = limpid_platform::ipc::bind(&socket).unwrap();
    let (sender, frames) = mpsc::channel();
    std::thread::spawn(move || {
        // The first connection only asks whether a viewer is there.
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            let _ = BufReader::new(stream).read_line(&mut line);
            if !line.is_empty() {
                let _ = sender.send(line);
                return;
            }
        }
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_limpid-view"))
        .env("XDG_RUNTIME_DIR", &root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("HOME", &root)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let frame = frames.recv_timeout(Duration::from_secs(20));
    let _ = child.kill();
    let _ = child.wait();
    let value: serde_json::Value = serde_json::from_str(&frame.unwrap()).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"pick": true, "dir": root, "recent_only": true})
    );
    let _ = std::fs::remove_dir_all(root);
}
