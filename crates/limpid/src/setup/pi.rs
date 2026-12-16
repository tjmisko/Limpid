//! `limpid setup pi`: connect Limpid to pi.
//!
//! pi loads every `*.ts` file in the `extensions` folder of its agent
//! directory (`$PI_CODING_AGENT_DIR`, else `~/.pi/agent`). The extension is
//! one file with no imports of its own beyond Node's, so it is compiled in
//! here and written there. pi's settings are not touched.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::Value;

use super::{absolute, file_is, write_atomically};

/// The extension, as the repository holds it.
const EXTENSION: &str = include_str!("../../../../integrations/pi/read.ts");

/// Its name in pi's extensions folder.
const EXTENSION_NAME: &str = "limpid-read.ts";

/// Where a checkout of limpid, installed as a pi package, keeps the same
/// extension.
const PACKAGE_EXTENSION: &str = "integrations/pi/read.ts";

/// The last sentence of every message that leaves limpid connected.
const NEXT_STEP: &str = "Restart pi, or type /reload in it, then type /read or press Ctrl-R.";

/// Runs `limpid setup pi`. `Ok(false)` is `--check` finding limpid not
/// connected.
pub(super) fn run(check: bool) -> Result<bool, String> {
    let agent = agent_dir()?;
    let extension = agent.join("extensions").join(EXTENSION_NAME);
    let package = limpid_package(&agent);
    if check {
        let (connected, message) = check_message(&extension, package.as_deref());
        println!("{message}");
        return Ok(connected);
    }
    println!("{}", connect(&extension, package.as_deref())?);
    Ok(true)
}

/// pi's agent directory.
fn agent_dir() -> Result<PathBuf, String> {
    match std::env::var_os("PI_CODING_AGENT_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => absolute(Path::new(&dir)),
        None => Ok(limpid_platform::dirs::home()
            .ok_or("HOME is not set, so pi's folder cannot be found")?
            .join(".pi/agent")),
    }
}

fn check_message(extension: &Path, package: Option<&Path>) -> (bool, String) {
    const HOW: &str = "Run `limpid setup pi` to connect it.";
    if let Some(package) = package {
        return (
            true,
            format!("Limpid is connected to pi, from {}.", package.display()),
        );
    }
    if file_is(extension, EXTENSION) {
        return (true, "Limpid is connected to pi.".to_owned());
    }
    if extension.exists() {
        return (
            false,
            format!(
                "Limpid is not connected to pi: its extension {} is out of date. {HOW}",
                extension.display()
            ),
        );
    }
    (false, format!("Limpid is not connected to pi. {HOW}"))
}

fn connect(extension: &Path, package: Option<&Path>) -> Result<String, String> {
    // A second copy would register /read twice.
    if let Some(package) = package {
        return Ok(format!(
            "Limpid is already connected to pi from {}, so nothing was changed. {NEXT_STEP}",
            package.display()
        ));
    }
    if file_is(extension, EXTENSION) {
        return Ok(format!(
            "Limpid is already connected to pi, so nothing was changed. {NEXT_STEP}"
        ));
    }
    let updating = extension.exists();
    let shown = extension.display();
    let parent = extension.parent().ok_or(format!("{shown} has no folder"))?;
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    write_atomically(extension, EXTENSION.as_bytes(), 0o644)
        .map_err(|error| format!("could not write {shown}: {error}"))?;
    Ok(if updating {
        format!("Limpid's extension for pi was updated. {NEXT_STEP}")
    } else {
        format!("Limpid is now connected to pi. {NEXT_STEP}")
    })
}

/// A checkout of limpid that pi's settings already load as a package: a
/// local path under `packages` that holds the extension. Settings that are
/// missing or cannot be read name no package.
fn limpid_package(agent: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(agent.join("settings.json")).ok()?;
    let settings: Value = serde_json::from_str(&text).ok()?;
    settings
        .get("packages")?
        .as_array()?
        .iter()
        .filter_map(package_source)
        // `npm:x` and `git:x` name no folder; `C:\x` on Windows does.
        .filter(|source| !source.contains(':') || Path::new(source).is_absolute())
        // A relative path is read from the folder of the settings file.
        .map(|source| agent.join(expand_home(source)))
        .find(|package| package.join(PACKAGE_EXTENSION).is_file())
}

/// A package entry is its source, or an object that names it.
fn package_source(entry: &Value) -> Option<&str> {
    match entry {
        Value::String(source) => Some(source),
        Value::Object(entry) => entry.get("source")?.as_str(),
        _ => None,
    }
}

fn expand_home(source: &str) -> PathBuf {
    match (source.strip_prefix("~/"), limpid_platform::dirs::home()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(source),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("limpid-setup-pi-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn checkout(root: &Path) -> PathBuf {
        let package = root.join("checkout");
        fs::create_dir_all(package.join("integrations/pi")).unwrap();
        fs::write(package.join(PACKAGE_EXTENSION), "").unwrap();
        package
    }

    #[test]
    fn should_find_the_package_when_the_settings_name_a_checkout_by_a_relative_path() {
        let root = scratch("relative");
        let agent = root.join("agent");
        fs::create_dir_all(&agent).unwrap();
        checkout(&root);
        fs::write(
            agent.join("settings.json"),
            r#"{"packages": ["npm:other", {"source": "git:github.com/a/b"}, "../checkout"]}"#,
        )
        .unwrap();
        assert_eq!(limpid_package(&agent), Some(agent.join("../checkout")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn should_find_the_package_when_the_settings_name_a_checkout_in_an_object() {
        let root = scratch("object");
        let agent = root.join("agent");
        fs::create_dir_all(&agent).unwrap();
        let package = checkout(&root);
        let settings = serde_json::json!({"packages": [{"source": package}]});
        fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
        assert_eq!(limpid_package(&agent), Some(package));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn should_find_no_package_when_the_settings_are_missing_broken_or_name_none() {
        let root = scratch("none");
        let agent = root.join("agent");
        fs::create_dir_all(&agent).unwrap();
        assert_eq!(limpid_package(&agent), None);
        for text in [
            "{not json",
            "[]",
            "{}",
            r#"{"packages": "x"}"#,
            r#"{"packages": [1, null, "npm:limpid", "../missing", "."]}"#,
        ] {
            fs::write(agent.join("settings.json"), text).unwrap();
            assert_eq!(limpid_package(&agent), None, "{text}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
