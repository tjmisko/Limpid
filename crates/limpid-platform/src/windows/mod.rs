//! Windows.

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

/// Saves the named variables, clears them, and restores them when dropped.
#[cfg(test)]
pub(crate) struct Env {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

#[cfg(test)]
impl Env {
    pub(crate) fn new(names: &[&'static str]) -> Self {
        let saved = names
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        for name in names {
            unsafe { std::env::remove_var(name) };
        }
        Self { saved }
    }

    pub(crate) fn set(&self, name: &str, value: &str) {
        unsafe { std::env::set_var(name, value) };
    }
}

#[cfg(test)]
impl Drop for Env {
    fn drop(&mut self) {
        for (name, value) in &self.saved {
            match value {
                Some(value) => unsafe { std::env::set_var(name, value) },
                None => unsafe { std::env::remove_var(name) },
            }
        }
    }
}
