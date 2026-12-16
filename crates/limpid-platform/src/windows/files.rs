use super::dirs::nonempty;
use std::{
    env,
    ffi::OsStr,
    fs::File,
    io,
    path::{Path, PathBuf},
};

/// The absolute path to `path` with every link resolved: `canonicalize`,
/// without the `\\?\` prefix when the result is a plain drive path, so it
/// reads, displays and compares like any other path the user types.
pub fn canonical(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let resolved = std::fs::canonicalize(path)?;
    let plain = resolved
        .to_str()
        .and_then(crate::verbatim::strip)
        .map(PathBuf::from);
    Ok(plain.unwrap_or(resolved))
}

/// A new file. Fails if `path` exists. On Windows the folder's access list
/// decides who can read it: under the user's profile that is the user.
pub fn create_private(path: impl AsRef<Path>) -> io::Result<File> {
    create_new_with_mode(path, 0)
}

/// A new file. Fails if `path` exists. Windows has no permission bits, so
/// `mode` is not used: the file gets the access list of its folder.
pub fn create_new_with_mode(path: impl AsRef<Path>, _mode: u32) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// The permission bits of a file, to give to its replacement: none on
/// Windows (see [`create_new_with_mode`]).
pub fn mode(_metadata: &std::fs::Metadata) -> u32 {
    0
}

/// What separates the entries of a list of paths, as in `PATH`.
pub const PATH_LIST_SEPARATOR: char = ';';

pub fn is_executable(path: &Path) -> bool {
    path.is_file() && has_executable_extension(path)
}

pub fn find_executable(path: &Path) -> Option<PathBuf> {
    if is_executable(path) {
        return Some(path.to_path_buf());
    }
    if path.extension().is_some() {
        return None;
    }
    pathext().split(';').find_map(|extension| {
        let candidate = path.with_extension(extension.trim_start_matches('.'));
        is_executable(&candidate).then_some(candidate)
    })
}

fn has_executable_extension(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(OsStr::to_str) else {
        return false;
    };
    pathext().split(';').any(|candidate| {
        candidate
            .trim_start_matches('.')
            .eq_ignore_ascii_case(extension)
    })
}

fn pathext() -> String {
    nonempty(env::var_os("PATHEXT"))
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os::{Env, serial};

    #[test]
    fn should_create_a_file_once_and_refuse_to_replace_it() {
        let dir = env::temp_dir().join(format!("limpid private Zoë {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("private file.txt");
        drop(create_private(&path).unwrap());
        assert_eq!(
            create_new_with_mode(&path, 0o600).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(mode(&std::fs::metadata(&path).unwrap()), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_drop_the_verbatim_prefix_when_resolving_a_plain_path() {
        let dir = env::temp_dir().join(format!("limpid canonical Zoë {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.md");
        std::fs::write(&file, "x").unwrap();
        let resolved = canonical(&file).unwrap();
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"), "{resolved:?}");
        assert!(resolved.is_absolute());
        assert_eq!(resolved.file_name(), file.file_name());
        assert_eq!(
            canonical(dir.join("missing.md")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_try_pathext_when_finding_a_binary() {
        let _guard = serial();
        let env = Env::new(&["PATHEXT"]);
        env.set("PATHEXT", ".COM;.EXE");
        let dir = env::temp_dir().join(format!("limpid-pathext-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("tool.EXE");
        std::fs::write(&binary, b"").unwrap();
        assert_eq!(find_executable(&dir.join("tool")), Some(binary));
        assert_eq!(
            find_executable(&dir.join("tool.EXE")),
            Some(dir.join("tool.EXE"))
        );
        assert_eq!(find_executable(&dir.join("missing")), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
