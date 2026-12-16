use std::{
    env,
    ffi::OsString,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub const CONFIG_HOME: &str = "XDG_CONFIG_HOME";
pub const CACHE_HOME: &str = "XDG_CACHE_HOME";
pub const DATA_HOME: &str = "XDG_DATA_HOME";
pub const STATE_HOME: &str = "XDG_STATE_HOME";
pub const RUNTIME_DIR: &str = "XDG_RUNTIME_DIR";
pub const HOME: &str = "HOME";

pub fn config() -> Option<PathBuf> {
    resolve(CONFIG_HOME, ".config")
}

/// The directory holding `config.toml`, or `None` when no config root is set.
pub fn config_dir() -> Option<PathBuf> {
    config().map(|base| base.join("limpid"))
}

pub fn cache() -> Option<PathBuf> {
    resolve(CACHE_HOME, ".cache")
}

/// `$XDG_CACHE_HOME/limpid/math`, else `~/.cache/limpid/math`.
pub fn math() -> Option<PathBuf> {
    Some(cache()?.join("limpid").join("math"))
}

pub fn data() -> Option<PathBuf> {
    resolve(DATA_HOME, ".local/share")
}

pub fn runtime() -> Option<PathBuf> {
    nonempty(env::var_os(RUNTIME_DIR)).map(PathBuf::from)
}

/// Where sockets live: the runtime directory when the system sets one (Linux
/// desktops), else a private directory under /tmp (macOS sets none).
pub fn runtime_dir() -> Result<PathBuf, String> {
    match runtime() {
        Some(directory) => Ok(directory),
        None => private_dir_in(Path::new("/tmp")),
    }
}

/// `<base>/limpid-<uid>`, created mode 0700. Anything else already there is
/// refused, not used: anyone can create a name under /tmp, and a directory
/// or link someone else planted would receive this user's sockets.
pub fn private_dir_in(base: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    // SAFETY: getuid cannot fail and touches no memory.
    let uid = unsafe { libc::getuid() };
    let directory = base.join(format!("limpid-{uid}"));
    let shown = directory.display();
    match fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("{shown}: {error}")),
    }
    let metadata = fs::symlink_metadata(&directory).map_err(|error| format!("{shown}: {error}"))?;
    if !metadata.is_dir() {
        return Err(format!(
            "{shown} is not a directory; refusing to place sockets there"
        ));
    }
    if metadata.uid() != uid {
        return Err(format!(
            "{shown} is owned by another user; refusing to place sockets there"
        ));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("{shown}: {error}"))?;
    }
    Ok(directory)
}

pub fn home() -> Option<PathBuf> {
    nonempty(env::var_os(HOME)).map(PathBuf::from)
}

fn resolve(variable: &str, fallback: &str) -> Option<PathBuf> {
    nonempty(env::var_os(variable))
        .map(PathBuf::from)
        .or_else(|| home().map(|home| home.join(fallback)))
}

fn nonempty(value: Option<OsString>) -> Option<OsString> {
    value.filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::serial;

    const NAMES: [&str; 6] = [
        CONFIG_HOME,
        CACHE_HOME,
        DATA_HOME,
        STATE_HOME,
        RUNTIME_DIR,
        HOME,
    ];

    struct Env {
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl Env {
        fn new() -> Self {
            let saved = NAMES
                .into_iter()
                .map(|name| (name, env::var_os(name)))
                .collect();
            for name in NAMES {
                unsafe { env::remove_var(name) };
            }
            Self { saved }
        }

        fn set(&self, name: &str, value: &str) {
            unsafe { env::set_var(name, value) };
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            for (name, value) in &self.saved {
                match value {
                    Some(value) => unsafe { env::set_var(name, value) },
                    None => unsafe { env::remove_var(name) },
                }
            }
        }
    }

    #[test]
    fn should_prefer_the_xdg_variable_when_it_is_set() {
        let _guard = serial();
        let env = Env::new();
        env.set(HOME, "/tmp/home");
        env.set(CONFIG_HOME, "/tmp/config");
        env.set(CACHE_HOME, "/tmp/cache");
        env.set(DATA_HOME, "/tmp/data");
        env.set(RUNTIME_DIR, "/tmp/runtime");
        assert_eq!(config(), Some(PathBuf::from("/tmp/config")));
        assert_eq!(cache(), Some(PathBuf::from("/tmp/cache")));
        assert_eq!(data(), Some(PathBuf::from("/tmp/data")));
        assert_eq!(runtime(), Some(PathBuf::from("/tmp/runtime")));
    }

    #[test]
    fn should_fall_back_to_home_when_the_xdg_variable_is_unset_or_empty() {
        let _guard = serial();
        let env = Env::new();
        env.set(HOME, "/tmp/home");
        assert_eq!(config(), Some(PathBuf::from("/tmp/home/.config")));
        assert_eq!(cache(), Some(PathBuf::from("/tmp/home/.cache")));
        assert_eq!(data(), Some(PathBuf::from("/tmp/home/.local/share")));
        env.set(CONFIG_HOME, "");
        env.set(CACHE_HOME, "");
        env.set(DATA_HOME, "");
        assert_eq!(config(), Some(PathBuf::from("/tmp/home/.config")));
        assert_eq!(cache(), Some(PathBuf::from("/tmp/home/.cache")));
        assert_eq!(data(), Some(PathBuf::from("/tmp/home/.local/share")));
    }

    #[test]
    fn should_return_none_when_neither_variable_is_set() {
        let _guard = serial();
        let _env = Env::new();
        assert_eq!(config(), None);
        assert_eq!(cache(), None);
        assert_eq!(data(), None);
        assert_eq!(runtime(), None);
        assert_eq!(home(), None);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("limpid-rt-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn should_use_the_runtime_directory_when_it_is_set() {
        let _guard = serial();
        let env = Env::new();
        env.set(RUNTIME_DIR, "/run/user/7");
        assert_eq!(runtime_dir().unwrap(), PathBuf::from("/run/user/7"));
    }

    #[test]
    fn should_create_a_private_directory_when_no_runtime_directory_is_set() {
        let base = scratch("create");
        let directory = private_dir_in(&base).unwrap();
        let uid = unsafe { libc::getuid() };
        assert_eq!(directory, base.join(format!("limpid-{uid}")));
        let mode = fs::metadata(&directory).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        assert_eq!(
            private_dir_in(&base).unwrap(),
            directory,
            "reused when it is ours"
        );
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn should_tighten_the_private_directory_when_others_can_enter_it() {
        let base = scratch("loose");
        let uid = unsafe { libc::getuid() };
        let directory = base.join(format!("limpid-{uid}"));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
        private_dir_in(&base).unwrap();
        let mode = fs::metadata(&directory).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn should_refuse_the_private_directory_when_it_is_a_link_or_a_file() {
        let uid = unsafe { libc::getuid() };
        let base = scratch("link");
        let elsewhere = base.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, base.join(format!("limpid-{uid}"))).unwrap();
        let error = private_dir_in(&base).unwrap_err();
        assert!(error.contains("not a directory"), "{error}");
        fs::remove_dir_all(&base).unwrap();
        let base = scratch("file");
        fs::write(base.join(format!("limpid-{uid}")), "").unwrap();
        assert!(private_dir_in(&base).is_err());
        fs::remove_dir_all(base).unwrap();
    }
}
