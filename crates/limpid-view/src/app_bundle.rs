//! `limpid-view --install-app DIR`: write `Limpid.app`, which gives Limpid
//! its name and icon in the Dock, Spotlight, Finder and the app switcher.
//!
//! macOS takes a program's identity from the path it was started by, so the
//! viewer inside the bundle is a hard link to the installed one, and `limpid`
//! starts that link (`limpid_platform::bundle`).

use crate::app_icon;
use limpid_platform::bundle::{APP_NAME, PROGRAM_DIR};
use std::{
    io,
    path::{Path, PathBuf},
};

const IDENTIFIER: &str = "io.github.tjmisko.limpid";
const PROGRAM: &str = "limpid-view";
/// The programs the viewer looks for beside itself.
const HELPERS: [&str; 2] = ["limpid", "limpid-core"];

fn info_plist() -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>{IDENTIFIER}</string>
  <key>CFBundleName</key><string>Limpid</string>
  <key>CFBundleDisplayName</key><string>Limpid</string>
  <key>CFBundleExecutable</key><string>{PROGRAM}</string>
  <key>CFBundleIconFile</key><string>limpid</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>{version}</string>
  <key>CFBundleVersion</key><string>{version}</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
"#
    )
}

/// Write `Limpid.app` in `applications` for the installed `viewer`, or bring
/// an earlier one up to date. An app of that name that is not ours is kept.
pub fn install(applications: &Path, viewer: &Path) -> Result<PathBuf, String> {
    let app = applications.join(APP_NAME);
    if app.exists() && !is_ours(&app) {
        return Err(format!(
            "{} is not one Limpid wrote; left it alone",
            app.display()
        ));
    }
    write(&app, viewer).map_err(|error| format!("could not write {}: {error}", app.display()))?;
    Ok(app)
}

fn is_ours(app: &Path) -> bool {
    std::fs::read_to_string(app.join("Contents/Info.plist"))
        .is_ok_and(|plist| plist.contains(&format!("<string>{IDENTIFIER}</string>")))
}

fn write(app: &Path, viewer: &Path) -> io::Result<()> {
    let programs = app.join(PROGRAM_DIR);
    let resources = app.join("Contents/Resources");
    std::fs::create_dir_all(&programs)?;
    // First, so that a bundle cut short here is still known as ours.
    replace(&app.join("Contents/Info.plist"), |file| {
        std::fs::write(file, info_plist())
    })?;
    std::fs::create_dir_all(&resources)?;
    replace(&resources.join("limpid.icns"), |file| {
        std::fs::write(file, app_icon::icns())
    })?;
    let program = programs.join(PROGRAM);
    let source = viewer.canonicalize()?;
    // Run from inside the bundle, the viewer is already in place.
    if program.canonicalize().ok().as_ref() == Some(&source) {
        return Ok(());
    }
    replace(&program, |file| {
        // A link cannot cross volumes. A copy still opens from the Dock.
        std::fs::hard_link(&source, file).or_else(|_| std::fs::copy(&source, file).map(|_| ()))
    })?;
    for name in HELPERS {
        let helper = std::path::absolute(viewer.with_file_name(name))?;
        if helper.is_file() {
            replace(&programs.join(name), |file| {
                std::os::unix::fs::symlink(&helper, file)
            })?;
        }
    }
    Ok(())
}

/// Make `path` by way of a file beside it, so a running app never sees half
/// of one.
fn replace(path: &Path, make: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".limpid-new");
    let staged = path.with_file_name(name);
    let _ = std::fs::remove_file(&staged);
    make(&staged)?;
    std::fs::rename(&staged, path)?;
    // Renaming one link to a file over another does nothing, by POSIX.
    let _ = std::fs::remove_file(&staged);
    Ok(())
}

/// Tell macOS about a new or changed bundle now, not when it next looks.
/// It finds the app by itself if this fails.
#[cfg(target_os = "macos")]
pub fn register(app: &Path) {
    let _ = std::process::Command::new(
        "/System/Library/Frameworks/CoreServices.framework/Frameworks/\
         LaunchServices.framework/Support/lsregister",
    )
    .arg("-f")
    .arg(app)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .status();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    struct Installed {
        root: PathBuf,
        viewer: PathBuf,
        applications: PathBuf,
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn installed(name: &str) -> Installed {
        let root =
            std::env::temp_dir().join(format!("limpid app bundle {name} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for program in ["limpid", "limpid-core", "limpid-view"] {
            std::fs::write(bin.join(program), program).unwrap();
        }
        Installed {
            viewer: bin.join("limpid-view"),
            applications: root.join("Applications"),
            root,
        }
    }

    fn inode(path: &Path) -> u64 {
        std::fs::metadata(path).unwrap().ino()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn should_link_the_viewer_and_its_helpers_when_the_app_is_new() {
        let it = installed("new");
        let app = install(&it.applications, &it.viewer).unwrap();
        let programs = app.join(PROGRAM_DIR);
        assert_eq!(inode(&programs.join("limpid-view")), inode(&it.viewer));
        assert_eq!(names(&programs), ["limpid", "limpid-core", "limpid-view"]);
        for helper in HELPERS {
            assert_eq!(
                std::fs::read_link(programs.join(helper)).unwrap(),
                it.viewer.with_file_name(helper)
            );
        }
        assert_eq!(names(&app.join("Contents/Resources")), ["limpid.icns"]);
        assert!(is_ours(&app));
    }

    #[test]
    fn should_link_the_new_viewer_when_it_was_replaced_and_installed_again() {
        let it = installed("again");
        let app = install(&it.applications, &it.viewer).unwrap();
        let program = app.join(PROGRAM_DIR).join("limpid-view");
        // Unchanged: a second install leaves nothing behind.
        install(&it.applications, &it.viewer).unwrap();
        assert_eq!(names(program.parent().unwrap()).len(), 3);
        let update = it.root.join("update");
        std::fs::write(&update, "newer").unwrap();
        std::fs::rename(&update, &it.viewer).unwrap();
        assert_ne!(inode(&program), inode(&it.viewer));
        install(&it.applications, &it.viewer).unwrap();
        assert_eq!(std::fs::read_to_string(&program).unwrap(), "newer");
        assert_eq!(inode(&program), inode(&it.viewer));
    }

    #[test]
    fn should_keep_the_links_when_the_viewer_in_the_app_installs_itself() {
        let it = installed("self");
        let app = install(&it.applications, &it.viewer).unwrap();
        let programs = app.join(PROGRAM_DIR);
        install(&it.applications, &programs.join("limpid-view")).unwrap();
        assert_eq!(
            std::fs::read_link(programs.join("limpid-core")).unwrap(),
            it.viewer.with_file_name("limpid-core")
        );
    }

    #[test]
    fn should_leave_an_app_alone_when_limpid_did_not_write_it() {
        let it = installed("other");
        let contents = it.applications.join(APP_NAME).join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        std::fs::write(contents.join("Info.plist"), "someone else's").unwrap();
        let error = install(&it.applications, &it.viewer).unwrap_err();
        assert!(error.contains("left it alone"), "{error}");
        assert_eq!(names(&contents), ["Info.plist"]);
    }
}
