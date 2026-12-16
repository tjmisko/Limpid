//! `limpid setup claude` against a made-up home directory. Every run gets its
//! own HOME, CLAUDE_CONFIG_DIR and XDG_DATA_HOME, so the settings of whoever
//! runs the tests are never read or written.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU32, Ordering},
};

use serde_json::Value;

const PLUGIN_DIRS: &str = "CLAUDE_CODE_PLUGIN_DIRS";
const NEXT_STEP: &str = "Restart Claude Code, then type /read.";
/// What separates the folders in `CLAUDE_CODE_PLUGIN_DIRS` on this OS.
const SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

/// `text` as a JSON string, quotes included: a Windows path's `\` doubles.
fn json(text: &str) -> String {
    serde_json::to_string(text).unwrap()
}
const PLUGIN_FILES: [&str; 4] = [
    ".claude-plugin/plugin.json",
    "hooks/hooks.json",
    "hooks/register.ts",
    "CLAUDE.md",
];

/// A home directory that exists for one test.
struct Home {
    root: PathBuf,
    /// Set to make `CLAUDE_CONFIG_DIR` name a directory outside `~/.claude`.
    config: Option<PathBuf>,
    data: Option<PathBuf>,
}

impl Home {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "limpid-setup-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self {
            root,
            config: None,
            data: None,
        }
    }

    fn config_dir(&self) -> PathBuf {
        self.config
            .clone()
            .unwrap_or_else(|| self.root.join(".claude"))
    }

    fn settings(&self) -> PathBuf {
        self.config_dir().join("settings.json")
    }

    fn backup(&self) -> PathBuf {
        self.config_dir().join("settings.json.limpid-backup")
    }

    fn plugin(&self) -> PathBuf {
        match &self.data {
            Some(data) => data.join("limpid").join("integrations").join("claude-code"),
            // Where the data directory falls back to under the home.
            None if cfg!(windows) => self
                .root
                .join("AppData")
                .join("Local")
                .join("limpid")
                .join("integrations")
                .join("claude-code"),
            None => self
                .root
                .join(".local/share/limpid/integrations/claude-code"),
        }
    }

    fn plugin_text(&self) -> String {
        self.plugin().to_str().unwrap().to_owned()
    }

    fn write_settings(&self, text: &str) {
        fs::create_dir_all(self.config_dir()).unwrap();
        fs::write(self.settings(), text).unwrap();
    }

    fn read_settings(&self) -> String {
        fs::read_to_string(self.settings()).unwrap()
    }

    fn plugin_dirs(&self) -> String {
        let settings: Value = serde_json::from_str(&self.read_settings()).unwrap();
        settings["env"][PLUGIN_DIRS].as_str().unwrap().to_owned()
    }

    fn run(&self, args: &[&str]) -> Run {
        let mut command = Command::new(env!("CARGO_BIN_EXE_limpid"));
        command
            .arg("setup")
            .args(args)
            .env(limpid_platform::dirs::HOME, &self.root)
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove(limpid_platform::dirs::DATA_HOME)
            .env_remove(PLUGIN_DIRS);
        if let Some(config) = &self.config {
            command.env("CLAUDE_CONFIG_DIR", config);
        }
        if let Some(data) = &self.data {
            command.env(limpid_platform::dirs::DATA_HOME, data);
        }
        Run::from(command.output().unwrap())
    }

    /// Every file under the home with its content, to show a run wrote nothing.
    fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(directory: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) {
            let Ok(entries) = fs::read_dir(directory) else {
                return;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() && !path.is_symlink() {
                    found.push((path.clone(), Vec::new()));
                    walk(&path, found);
                } else {
                    let content = fs::read(&path).unwrap_or_default();
                    found.push((path, content));
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.root, &mut found);
        found.sort();
        found
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // A test may have left a file or directory read-only.
        let _ = Command::new("chmod")
            .arg("-R")
            .arg("u+w")
            .arg(&self.root)
            .status();
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Run {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl From<Output> for Run {
    fn from(output: Output) -> Self {
        Self {
            ok: output.status.success(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

impl Run {
    fn succeeded(self) -> Self {
        assert!(self.ok, "stdout: {}\nstderr: {}", self.stdout, self.stderr);
        assert!(
            self.stdout.trim_end().ends_with(NEXT_STEP),
            "{}",
            self.stdout
        );
        self
    }

    fn failed(self) -> Self {
        assert_eq!(self.code, Some(1), "stdout: {}", self.stdout);
        self
    }
}

fn repository_plugin_file(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../integrations/claude-code")
        .join(name);
    fs::read_to_string(path).unwrap()
}

fn assert_plugin_matches_the_repository(plugin: &Path) {
    for name in PLUGIN_FILES {
        assert_eq!(
            fs::read_to_string(plugin.join(name)).unwrap(),
            repository_plugin_file(name),
            "{name}"
        );
    }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn should_create_settings_with_only_the_env_key_when_there_is_no_claude_directory() {
    let home = Home::new("fresh");
    let run = home.run(&["claude"]).succeeded();
    assert!(run.stdout.contains("now connected"), "{}", run.stdout);
    assert_eq!(
        home.read_settings(),
        format!(
            "{{\n  \"env\": {{\n    \"{PLUGIN_DIRS}\": {}\n  }}\n}}\n",
            json(&home.plugin_text())
        )
    );
    assert!(Path::new(&home.plugin_dirs()).is_absolute());
    assert_plugin_matches_the_repository(&home.plugin());
    assert!(!home.backup().exists(), "nothing existed to back up");
    #[cfg(unix)]
    assert_eq!(mode(&home.settings()), 0o600);
}

#[test]
fn should_keep_every_other_key_in_its_order_when_settings_already_have_an_env_object() {
    let home = Home::new("existing");
    let before = "{\n  \"zebra\": [3, 2, 1],\n  \"env\": {\n    \"ZED\": \"1\",\n    \"ALPHA\": \"two words\"\n  },\n  \"permissions\": {\"allow\": [\"Bash(ls:*)\"],   \"deny\": []},\n  \"apple\": null\n}\n";
    home.write_settings(before);
    home.run(&["claude"]).succeeded();
    let after = home.read_settings();
    let added = format!(",\n    \"{PLUGIN_DIRS}\": {}", json(&home.plugin_text()));
    assert_eq!(
        after,
        before.replace(
            "\"ALPHA\": \"two words\"",
            &format!("\"ALPHA\": \"two words\"{added}")
        ),
        "only the new line differs"
    );
    assert_eq!(fs::read_to_string(home.backup()).unwrap(), before);
}

#[test]
fn should_change_nothing_and_say_so_when_run_a_second_time() {
    let home = Home::new("twice");
    let before = "{\n  \"model\": \"opus\"\n}\n";
    home.write_settings(before);
    let first = home.run(&["claude"]).succeeded();
    assert!(first.stdout.contains("settings.json.limpid-backup"));
    let after_first = home.snapshot();

    let second = home.run(&["claude"]).succeeded();
    assert!(
        second.stdout.contains("nothing was changed"),
        "{}",
        second.stdout
    );
    assert_eq!(home.snapshot(), after_first, "no file changed or appeared");
    assert_eq!(
        fs::read_to_string(home.backup()).unwrap(),
        before,
        "the backup is still the file from before the first run"
    );
}

#[test]
fn should_keep_the_first_backup_when_the_settings_are_edited_again_later() {
    let home = Home::new("backup-once");
    let original = "{\"model\": \"opus\"}";
    home.write_settings(original);
    home.run(&["claude"]).succeeded();
    // The user removes limpid by hand and sets it up again.
    home.write_settings("{\"model\": \"sonnet\"}");
    let again = home.run(&["claude"]).succeeded();
    assert!(!again.stdout.contains("limpid-backup"), "{}", again.stdout);
    assert_eq!(fs::read_to_string(home.backup()).unwrap(), original);
    assert_eq!(home.plugin_dirs(), home.plugin_text());
}

#[test]
fn should_report_not_connected_and_write_nothing_when_checking_a_fresh_machine() {
    let home = Home::new("check-fresh");
    let before = home.snapshot();
    let run = home.run(&["claude", "--check"]).failed();
    assert!(run.stdout.contains("not connected"), "{}", run.stdout);
    assert!(run.stdout.contains("limpid setup claude"), "{}", run.stdout);
    assert_eq!(home.snapshot(), before);
    assert!(!home.config_dir().exists());
    assert!(!home.plugin().exists());
}

#[test]
fn should_report_not_connected_and_write_nothing_when_checking_settings_without_the_key() {
    let home = Home::new("check-absent");
    home.write_settings("{\"env\": {\"A\": \"1\"}}\n");
    let before = home.snapshot();
    let run = home.run(&["--check", "claude"]).failed();
    assert!(run.stdout.contains("not connected"), "{}", run.stdout);
    assert_eq!(home.snapshot(), before);
}

#[test]
fn should_report_connected_and_write_nothing_when_checking_after_setup() {
    let home = Home::new("check-connected");
    home.run(&["claude"]).succeeded();
    let before = home.snapshot();
    let run = home.run(&["claude", "--check"]);
    assert!(run.ok, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.stdout.trim(), "Limpid is connected to Claude Code.");
    assert_eq!(home.snapshot(), before);
}

#[test]
fn should_report_not_connected_when_checking_and_a_plugin_file_is_missing_or_stale() {
    let home = Home::new("check-stale");
    home.run(&["claude"]).succeeded();
    fs::write(home.plugin().join("hooks/register.ts"), "// old\n").unwrap();
    let stale = home.run(&["claude", "--check"]).failed();
    assert!(stale.stdout.contains("out of date"), "{}", stale.stdout);
    fs::remove_file(home.plugin().join("hooks/register.ts")).unwrap();
    home.run(&["claude", "--check"]).failed();
    assert!(!home.plugin().join("hooks/register.ts").exists());
}

/// Settings limpid must not touch: the run fails, names the problem, says
/// what to add by hand, and leaves the file and its directory as they were.
fn assert_settings_are_refused(name: &str, settings: &str, problem: &str) {
    let home = Home::new(name);
    home.write_settings(settings);
    let run = home.run(&["claude"]).failed();
    assert!(run.stderr.contains(problem), "{}", run.stderr);
    assert!(
        run.stderr.contains(home.settings().to_str().unwrap()),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains(&format!("\"{PLUGIN_DIRS}\": {}", json(&home.plugin_text()))),
        "{}",
        run.stderr
    );
    assert!(run.stdout.is_empty(), "{}", run.stdout);
    assert_eq!(home.read_settings(), settings);
    assert!(!home.backup().exists());
    assert_eq!(
        fs::read_dir(home.config_dir()).unwrap().count(),
        1,
        "no temporary file is left behind"
    );
    assert_plugin_matches_the_repository(&home.plugin());

    let check = home.run(&["claude", "--check"]).failed();
    assert!(check.stderr.contains(problem), "{}", check.stderr);
    assert_eq!(home.read_settings(), settings);
}

#[test]
fn should_change_nothing_and_name_the_problem_when_settings_are_not_valid_json() {
    assert_settings_are_refused(
        "invalid",
        "{\n  \"model\": \"opus\",\n  // my note\n}\n",
        "is not valid JSON",
    );
}

#[test]
fn should_change_nothing_and_name_the_problem_when_settings_are_cut_short() {
    assert_settings_are_refused("truncated", "{\"env\": {\"A\": \"1\"", "is not valid JSON");
}

#[test]
fn should_change_nothing_and_name_the_problem_when_settings_are_a_top_level_array() {
    assert_settings_are_refused("array", "[{\"env\": {}}]\n", "not an object");
}

#[test]
fn should_change_nothing_and_name_the_problem_when_env_is_a_string() {
    assert_settings_are_refused(
        "env-string",
        "{\"env\": \"CLAUDE_CODE_PLUGIN_DIRS=/somewhere\"}\n",
        "\"env\" entry that is not an object",
    );
}

#[test]
fn should_change_nothing_and_name_the_problem_when_the_plugin_dirs_value_is_not_text() {
    assert_settings_are_refused(
        "value-array",
        "{\"env\": {\"CLAUDE_CODE_PLUGIN_DIRS\": [\"/somewhere\"]}}\n",
        "entry that is not text",
    );
}

#[test]
fn should_change_nothing_when_settings_are_not_utf8() {
    let home = Home::new("not-utf8");
    fs::create_dir_all(home.config_dir()).unwrap();
    fs::write(home.settings(), [b'{', 0xff, 0xfe, b'}']).unwrap();
    let run = home.run(&["claude"]).failed();
    assert!(run.stderr.contains("not valid UTF-8"), "{}", run.stderr);
    assert_eq!(fs::read(home.settings()).unwrap(), [b'{', 0xff, 0xfe, b'}']);
}

#[test]
fn should_append_after_the_existing_directory_when_a_different_one_is_set() {
    let home = Home::new("different");
    let other = home.root.join("my plugins/other");
    fs::create_dir_all(other.join(".claude-plugin")).unwrap();
    fs::write(
        other.join(".claude-plugin/plugin.json"),
        "{\"name\": \"something-else\"}",
    )
    .unwrap();
    let other = other.to_str().unwrap();
    home.write_settings(&format!(
        "{{\n  \"env\": {{\n    \"{PLUGIN_DIRS}\": {}\n  }}\n}}\n",
        json(other)
    ));
    home.run(&["claude"]).succeeded();
    assert_eq!(
        home.plugin_dirs(),
        format!("{other}{SEPARATOR}{}", home.plugin_text())
    );
    let check = home.run(&["claude", "--check"]);
    assert!(check.ok, "{}", check.stdout);
    let again = home.run(&["claude"]).succeeded();
    assert!(again.stdout.contains("nothing was changed"));
    assert_eq!(
        home.plugin_dirs(),
        format!("{other}{SEPARATOR}{}", home.plugin_text())
    );
}

#[test]
fn should_change_nothing_when_the_existing_value_is_already_this_path() {
    let home = Home::new("same");
    let settings = format!(
        "{{\"env\":{{\"{PLUGIN_DIRS}\":{}}},\"model\":\"opus\"}}",
        json(&home.plugin_text())
    );
    home.write_settings(&settings);
    let run = home.run(&["claude"]).succeeded();
    // The folder was named but empty, so the files were written.
    assert!(run.stdout.contains("was updated"), "{}", run.stdout);
    assert_eq!(home.read_settings(), settings);
    assert!(!home.backup().exists());
    assert_plugin_matches_the_repository(&home.plugin());
    let again = home.run(&["claude"]).succeeded();
    assert!(again.stdout.contains("nothing was changed"));
    assert_eq!(home.read_settings(), settings);
}

#[test]
fn should_leave_settings_alone_when_they_name_another_copy_of_the_plugin() {
    let home = Home::new("checkout");
    let checkout = home.root.join("Projects/limpid/integrations/claude-code");
    fs::create_dir_all(checkout.join(".claude-plugin")).unwrap();
    fs::write(
        checkout.join(".claude-plugin/plugin.json"),
        repository_plugin_file(".claude-plugin/plugin.json"),
    )
    .unwrap();
    let settings = format!(
        "{{\"env\": {{\"{PLUGIN_DIRS}\": \"~/Projects/limpid/integrations/claude-code\"}}}}\n"
    );
    home.write_settings(&settings);
    let before = home.snapshot();

    let run = home.run(&["claude"]).succeeded();
    assert!(run.stdout.contains("already connected"), "{}", run.stdout);
    assert!(
        run.stdout.contains(checkout.to_str().unwrap()),
        "{}",
        run.stdout
    );
    assert_eq!(home.snapshot(), before, "nothing was written anywhere");

    let check = home.run(&["claude", "--check"]);
    assert!(check.ok, "{}", check.stdout);
    assert!(check.stdout.contains(checkout.to_str().unwrap()));
}

// Symbolic links need a privilege or developer mode on Windows.
#[cfg(unix)]
#[test]
fn should_write_through_the_link_and_keep_it_when_settings_are_a_symlink() {
    let home = Home::new("symlink");
    let dotfiles = home.root.join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    fs::create_dir_all(home.config_dir()).unwrap();
    let real = dotfiles.join("claude-settings.json");
    let before = "{\n  \"model\": \"opus\"\n}\n";
    fs::write(&real, before).unwrap();
    std::os::unix::fs::symlink(&real, home.settings()).unwrap();

    home.run(&["claude"]).succeeded();
    assert!(
        fs::symlink_metadata(home.settings())
            .unwrap()
            .file_type()
            .is_symlink(),
        "the link is still a link"
    );
    assert_eq!(fs::read_link(home.settings()).unwrap(), real);
    let written: Value = serde_json::from_str(&fs::read_to_string(&real).unwrap()).unwrap();
    assert_eq!(written["env"][PLUGIN_DIRS], home.plugin_text().as_str());
    assert_eq!(written["model"], "opus");
    assert_eq!(fs::read_to_string(home.backup()).unwrap(), before);
    assert_eq!(
        fs::read_dir(&dotfiles).unwrap().count(),
        1,
        "nothing else lands beside the real file"
    );
}

#[cfg(unix)]
#[test]
fn should_refuse_when_settings_are_a_link_to_nothing() {
    let home = Home::new("dangling");
    fs::create_dir_all(home.config_dir()).unwrap();
    std::os::unix::fs::symlink(home.root.join("gone.json"), home.settings()).unwrap();
    let run = home.run(&["claude"]).failed();
    assert!(run.stderr.contains("link to a file that does not exist"));
    assert!(fs::symlink_metadata(home.settings()).is_ok());
    assert!(!home.root.join("gone.json").exists());
}

#[test]
fn should_give_a_clear_error_and_change_nothing_when_settings_are_read_only() {
    let home = Home::new("read-only");
    let before = "{\"model\": \"opus\"}\n";
    home.write_settings(before);
    set_read_only(&home.settings(), true);
    let run = home.run(&["claude"]).failed();
    assert!(run.stderr.contains("is read-only"), "{}", run.stderr);
    assert!(
        run.stderr.contains(home.settings().to_str().unwrap()),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains(PLUGIN_DIRS), "{}", run.stderr);
    assert_eq!(home.read_settings(), before);
    assert!(
        fs::metadata(home.settings())
            .unwrap()
            .permissions()
            .readonly()
    );
    assert!(!home.backup().exists());
    // Windows will not delete a read-only file.
    set_read_only(&home.settings(), false);
}

fn set_read_only(path: &Path, read_only: bool) {
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(read_only);
    fs::set_permissions(path, permissions).unwrap();
}

// A read-only folder on Windows still takes new files.
#[cfg(unix)]
#[test]
fn should_give_a_clear_error_when_the_settings_directory_is_read_only() {
    let home = Home::new("read-only-dir");
    let before = "{\"model\": \"opus\"}\n";
    home.write_settings(before);
    fs::set_permissions(home.config_dir(), fs::Permissions::from_mode(0o555)).unwrap();
    let run = home.run(&["claude"]);
    fs::set_permissions(home.config_dir(), fs::Permissions::from_mode(0o755)).unwrap();
    // Root ignores directory permissions, so there is nothing to see there.
    if run.ok {
        return;
    }
    assert!(run.stderr.contains("could not be"), "{}", run.stderr);
    assert_eq!(home.read_settings(), before);
}

#[cfg(unix)]
#[test]
fn should_keep_the_permissions_of_the_settings_file_when_editing_it() {
    for permissions in [0o600, 0o640, 0o644] {
        let home = Home::new("mode");
        home.write_settings("{}\n");
        fs::set_permissions(home.settings(), fs::Permissions::from_mode(permissions)).unwrap();
        home.run(&["claude"]).succeeded();
        assert_eq!(mode(&home.settings()), permissions);
        assert_eq!(
            mode(&home.backup()),
            permissions,
            "the backup is no more open"
        );
    }
}

#[test]
fn should_work_when_the_home_path_has_spaces_and_non_ascii_characters() {
    let home = Home::new("Zoë's home ✓ 日本語");
    home.write_settings("{\n  \"model\": \"opus\"\n}\n");
    home.run(&["claude"]).succeeded();
    assert_eq!(home.plugin_dirs(), home.plugin_text());
    assert!(home.read_settings().contains("Zoë's home ✓ 日本語"));
    assert_plugin_matches_the_repository(&home.plugin());
    let check = home.run(&["claude", "--check"]);
    assert!(check.ok, "{}{}", check.stdout, check.stderr);
    let again = home.run(&["claude"]).succeeded();
    assert!(again.stdout.contains("nothing was changed"));
}

#[test]
fn should_use_the_config_and_data_directories_the_environment_names() {
    let mut home = Home::new("environment");
    home.config = Some(home.root.join("claude config"));
    home.data = Some(home.root.join("xdg data"));
    home.run(&["claude"]).succeeded();
    assert_eq!(home.plugin_dirs(), home.plugin_text());
    assert!(home.plugin().starts_with(home.root.join("xdg data")));
    assert!(home.root.join("claude config/settings.json").is_file());
    assert!(!home.root.join(".claude").exists());
    assert!(!home.root.join(".local").exists());
    assert_plugin_matches_the_repository(&home.plugin());
}

#[test]
fn should_replace_older_plugin_files_when_upgrading() {
    let home = Home::new("upgrade");
    home.run(&["claude"]).succeeded();
    let plugin = home.plugin();
    fs::write(plugin.join("hooks/register.ts"), "// an older release\n").unwrap();
    fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        "{\"name\": \"limpid\", \"version\": \"0.0.1\"}",
    )
    .unwrap();
    fs::remove_file(plugin.join("CLAUDE.md")).unwrap();
    let settings = home.read_settings();

    let run = home.run(&["claude"]).succeeded();
    assert!(run.stdout.contains("was updated"), "{}", run.stdout);
    assert_plugin_matches_the_repository(&plugin);
    assert_eq!(home.read_settings(), settings);
    let leftovers: Vec<_> = fs::read_dir(plugin.join("hooks"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(leftovers.len(), 2, "no temporary files: {leftovers:?}");
}

#[test]
fn should_treat_an_empty_settings_file_as_having_no_settings() {
    let home = Home::new("empty");
    home.write_settings("");
    home.run(&["claude"]).succeeded();
    assert_eq!(home.plugin_dirs(), home.plugin_text());
    assert_eq!(fs::read_to_string(home.backup()).unwrap(), "");
}

#[test]
fn should_refuse_when_the_plugin_folder_path_holds_the_separator() {
    let mut home = Home::new("separator");
    home.data = Some(home.root.join(format!("data{SEPARATOR}dir")));
    let run = home.run(&["claude"]).failed();
    assert!(
        run.stderr.contains(&format!("\"{SEPARATOR}\"")),
        "{}",
        run.stderr
    );
    assert!(!home.config_dir().exists());
}

#[test]
fn should_list_what_is_supported_when_no_agent_is_named() {
    let home = Home::new("no-agent");
    let run = home.run(&[]).failed();
    assert!(
        run.stderr.contains("needs the name of an agent"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("limpid setup claude"), "{}", run.stderr);
    assert!(run.stderr.contains("Supported: claude"), "{}", run.stderr);
    assert!(home.snapshot().is_empty());
}

#[test]
fn should_list_what_is_supported_when_the_agent_is_unknown() {
    let home = Home::new("unknown-agent");
    for args in [
        &["gemini"][..],
        &["Claude"],
        &["claude", "codex"],
        &["claude", "--force"],
    ] {
        let run = home.run(args).failed();
        assert!(
            run.stderr.contains("Supported: claude"),
            "{args:?}: {}",
            run.stderr
        );
    }
    assert!(home.snapshot().is_empty());
}
