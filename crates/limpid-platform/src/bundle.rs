//! Where `Limpid.app` keeps its programs, and how `limpid` finds the viewer
//! in it. macOS shows a program under an app's name and icon only when it was
//! started by its path inside the app. Used on macOS; built and tested on
//! every Unix.

use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub const APP_NAME: &str = "Limpid.app";
pub const PROGRAM_DIR: &str = "Contents/MacOS";

/// The path inside an installed `Limpid.app` of this same `program`: another
/// link to the very file, so a build tree or a second install never starts
/// some other version. The installers put the app in `Applications` beside
/// the program's `bin`, or in the home directory.
pub fn twin(program: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let file = std::fs::metadata(program).ok()?;
    let name = program.file_name()?;
    let prefix = program.parent().and_then(Path::parent);
    [prefix, home].into_iter().flatten().find_map(|base| {
        let candidate = base
            .join("Applications")
            .join(APP_NAME)
            .join(PROGRAM_DIR)
            .join(name);
        let other = std::fs::metadata(&candidate).ok()?;
        (other.dev() == file.dev() && other.ino() == file.ino()).then_some(candidate)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("limpid-twin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("prefix/bin")).unwrap();
        std::fs::write(dir.join("prefix/bin/limpid-view"), "viewer").unwrap();
        dir
    }

    fn app_program(base: &Path) -> PathBuf {
        let programs = base.join("Applications").join(APP_NAME).join(PROGRAM_DIR);
        std::fs::create_dir_all(&programs).unwrap();
        programs.join("limpid-view")
    }

    #[test]
    fn should_find_the_link_when_the_app_is_in_the_home_or_beside_bin() {
        let dir = scratch("found");
        let program = dir.join("prefix/bin/limpid-view");
        let home = dir.join("home");
        assert_eq!(twin(&program, Some(&home)), None);
        let at_home = app_program(&home);
        std::fs::hard_link(&program, &at_home).unwrap();
        assert_eq!(twin(&program, Some(&home)), Some(at_home));
        assert_eq!(twin(&program, None), None);
        let beside = app_program(&dir.join("prefix"));
        std::fs::hard_link(&program, &beside).unwrap();
        assert_eq!(twin(&program, Some(&home)), Some(beside));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_find_nothing_when_the_app_holds_another_build() {
        let dir = scratch("stale");
        let home = dir.join("home");
        std::fs::write(app_program(&home), "viewer").unwrap();
        assert_eq!(twin(&dir.join("prefix/bin/limpid-view"), Some(&home)), None);
        assert_eq!(twin(Path::new("limpid-view"), Some(&home)), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
