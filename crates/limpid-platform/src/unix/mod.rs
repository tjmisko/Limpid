//! Linux, macOS and the BSDs.

pub(crate) mod clipboard;
pub mod dirs;
pub mod files;
pub mod fonts;
pub mod ipc;
pub mod launch;
pub mod library;
pub mod net;
pub mod process;

/// Tests that change the environment hold this lock, so they do not race
/// each other or a test that reads the variables they change.
#[cfg(test)]
pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
