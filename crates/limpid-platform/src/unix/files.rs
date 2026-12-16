use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// The absolute path to `path` with every link resolved: `canonicalize`.
pub fn canonical(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    fs::canonicalize(path)
}

pub fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

pub fn find_executable(path: &Path) -> Option<PathBuf> {
    is_executable(path).then(|| path.to_path_buf())
}

/// A new file only its owner can read or write. Fails if `path` exists.
pub fn create_private(path: impl AsRef<Path>) -> io::Result<File> {
    create_new_with_mode(path, 0o600)
}

/// A new file with exactly the permission bits `mode`, whatever the umask
/// says. Fails if `path` exists.
pub fn create_new_with_mode(path: impl AsRef<Path>, mode: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    // `mode` above is cut down by the umask; this is not.
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(file)
}

/// The permission bits of a file, to give to its replacement.
pub fn mode(metadata: &fs::Metadata) -> u32 {
    metadata.permissions().mode() & 0o7777
}

/// What separates the entries of a list of paths, as in `PATH`.
pub const PATH_LIST_SEPARATOR: char = ':';

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_create_a_private_file() {
        let dir = std::env::temp_dir().join(format!("limpid-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("private");
        let _file = create_private(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(create_private(&path).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_give_a_new_file_the_mode_asked_for_and_read_it_back() {
        let dir = std::env::temp_dir().join(format!("limpid-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for wanted in [0o644, 0o600, 0o666, 0o400] {
            let path = dir.join(format!("file-{wanted:o}"));
            drop(create_new_with_mode(&path, wanted).unwrap());
            assert_eq!(mode(&std::fs::metadata(&path).unwrap()), wanted);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
