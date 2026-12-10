use std::{env, ffi::OsString, path::PathBuf};

pub const CONFIG_HOME: &str = "APPDATA";
pub const CACHE_HOME: &str = "LOCALAPPDATA";
pub const DATA_HOME: &str = "LOCALAPPDATA";
pub const STATE_HOME: &str = "LOCALAPPDATA";
pub const RUNTIME_DIR: &str = "TEMP";
pub const HOME: &str = "USERPROFILE";

pub fn config() -> Option<PathBuf> {
    resolve(CONFIG_HOME, "AppData/Roaming")
}

pub fn config_dir() -> Option<PathBuf> {
    config().map(|base| base.join("limpid"))
}

pub fn cache() -> Option<PathBuf> {
    resolve(CACHE_HOME, "AppData/Local")
}

pub fn math() -> Option<PathBuf> {
    Some(cache()?.join("limpid").join("math"))
}

pub fn data() -> Option<PathBuf> {
    resolve(DATA_HOME, "AppData/Local")
}

pub fn runtime() -> Option<PathBuf> {
    nonempty(env::var_os(RUNTIME_DIR)).map(PathBuf::from)
}

/// Where sockets live: the runtime directory, which Windows always sets.
pub fn runtime_dir() -> Result<PathBuf, String> {
    runtime().ok_or_else(|| format!("{RUNTIME_DIR} is required"))
}

pub fn home() -> Option<PathBuf> {
    nonempty(env::var_os(HOME)).map(PathBuf::from)
}

fn resolve(variable: &str, fallback: &str) -> Option<PathBuf> {
    nonempty(env::var_os(variable))
        .map(PathBuf::from)
        .or_else(|| home().map(|home| home.join(fallback)))
}

pub(crate) fn nonempty(value: Option<OsString>) -> Option<OsString> {
    value.filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::{Env, serial};

    const NAMES: [&str; 6] = [
        CONFIG_HOME,
        CACHE_HOME,
        DATA_HOME,
        STATE_HOME,
        RUNTIME_DIR,
        HOME,
    ];

    #[test]
    fn should_prefer_the_windows_known_folders() {
        let _guard = serial();
        let env = Env::new(&NAMES);
        env.set(HOME, r"C:\Users\test");
        env.set(CONFIG_HOME, r"C:\Users\test\AppData\Roaming");
        env.set(CACHE_HOME, r"C:\Users\test\AppData\Local");
        env.set(DATA_HOME, r"C:\Users\test\AppData\Local");
        env.set(RUNTIME_DIR, r"C:\Temp");
        assert_eq!(
            config(),
            Some(PathBuf::from(r"C:\Users\test\AppData\Roaming"))
        );
        assert_eq!(cache(), Some(PathBuf::from(r"C:\Users\test\AppData\Local")));
        assert_eq!(data(), Some(PathBuf::from(r"C:\Users\test\AppData\Local")));
        assert_eq!(runtime(), Some(PathBuf::from(r"C:\Temp")));
    }

    #[test]
    fn should_fall_back_to_the_profile_when_a_known_folder_is_unset() {
        let _guard = serial();
        let env = Env::new(&NAMES);
        env.set(HOME, r"C:\Users\test");
        assert_eq!(
            config(),
            Some(PathBuf::from(r"C:\Users\test\AppData\Roaming"))
        );
        assert_eq!(cache(), Some(PathBuf::from(r"C:\Users\test\AppData\Local")));
        assert_eq!(data(), Some(PathBuf::from(r"C:\Users\test\AppData\Local")));
    }
}
