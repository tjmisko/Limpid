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

pub fn create_private(path: impl AsRef<Path>) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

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
