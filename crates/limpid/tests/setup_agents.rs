//! `limpid setup codex` and `limpid setup pi` against a made-up home. Each
//! test runs a copy of `limpid` with a stand-in `limpid-core` beside it, with
//! its own HOME, CODEX_HOME and PI_CODING_AGENT_DIR, so the files of whoever
//! runs the tests are never read or written.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    env::consts::EXE_SUFFIX,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::Duration,
};

use serde_json::{Value, json};

const CODEX_NEXT_STEP: &str =
    "Restart Codex, review and trust the handler with /hooks, then type $read.";
const PI_NEXT_STEP: &str = "Restart pi, or type /reload in it, then type /read or press Ctrl-R.";

/// A home directory that exists for one test, and an install of limpid in it.
struct Home {
    root: PathBuf,
    limpid: PathBuf,
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Home {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "limpid-setup-agents-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let bin = root.join("an install/bin");
        fs::create_dir_all(&bin).unwrap();
        let limpid = bin.join(format!("limpid{EXE_SUFFIX}"));
        fs::copy(env!("CARGO_BIN_EXE_limpid"), &limpid).unwrap();
        let home = Self { root, limpid };
        home.install_core();
        home
    }

    fn core(&self) -> PathBuf {
        self.limpid
            .with_file_name(format!("limpid-core{EXE_SUFFIX}"))
    }

    /// A stand-in: setup only checks that it is there and executable (on
    /// Windows, by its `.exe`).
    fn install_core(&self) {
        fs::write(self.core(), "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        fs::set_permissions(self.core(), fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The handler command setup writes: the stand-in's path has a space, so
    /// it is quoted for `sh` (`'...'`) or `cmd` (`"..."`).
    fn hook_command(&self) -> String {
        let core = limpid_platform::files::canonical(self.core()).unwrap();
        format!(
            "{} codex-hook",
            limpid_platform::launch::shell_word(core.to_str().unwrap())
        )
    }

    fn codex(&self) -> PathBuf {
        self.root.join(".codex")
    }

    fn hooks(&self) -> PathBuf {
        self.codex().join("hooks.json")
    }

    fn skill(&self) -> PathBuf {
        self.codex().join("skills/read/SKILL.md")
    }

    fn pi_extension(&self) -> PathBuf {
        self.root.join(".pi/agent/extensions/limpid-read.ts")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.limpid);
        command
            .arg("setup")
            .args(args)
            .env(limpid_platform::dirs::HOME, &self.root)
            .env_remove("CODEX_HOME")
            .env_remove("PI_CODING_AGENT_DIR");
        command
    }

    fn run(&self, args: &[&str]) -> Run {
        Run::of(self.command(args))
    }

    fn hooks_json(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.hooks()).unwrap()).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Run {
    /// Retries a spawn that fails with "Text file busy": the copy of `limpid`
    /// was just written, and a child forked by another test thread can hold
    /// that write handle open until it execs.
    fn of(mut command: Command) -> Self {
        let mut attempts = 0;
        let output = loop {
            match command.output() {
                Err(error) if error.kind() == ErrorKind::ExecutableFileBusy && attempts < 50 => {
                    attempts += 1;
                    thread::sleep(Duration::from_millis(20));
                }
                result => break result.unwrap(),
            }
        };
        Self {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn succeeded(self, next_step: &str) -> Self {
        assert_eq!(self.code, Some(0), "{}\n{}", self.stdout, self.stderr);
        assert!(
            self.stdout.trim_end().ends_with(next_step),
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

fn repository_file(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../integrations")
        .join(name);
    fs::read_to_string(path).unwrap()
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

// ---------------------------------------------------------------------------
// Codex

#[test]
fn should_write_the_handler_and_the_skill_when_codex_has_no_files() {
    let home = Home::new("codex-fresh");
    let run = home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    assert!(
        run.stdout.starts_with("Limpid is now connected to Codex."),
        "{}",
        run.stdout
    );
    assert_eq!(
        home.hooks_json(),
        json!({"hooks": {"UserPromptSubmit": [{"hooks": [
            {"type": "command", "command": home.hook_command(), "timeout": 30}
        ]}]}})
    );
    #[cfg(unix)]
    assert_eq!(mode(&home.hooks()), 0o600);
    assert_eq!(
        fs::read_to_string(home.skill()).unwrap(),
        repository_file("codex/skills/read/SKILL.md")
    );
}

#[test]
fn should_change_nothing_when_codex_setup_runs_twice() {
    let home = Home::new("codex-twice");
    home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    let hooks = fs::read(home.hooks()).unwrap();
    let run = home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    assert!(run.stdout.contains("nothing was changed"), "{}", run.stdout);
    assert_eq!(fs::read(home.hooks()).unwrap(), hooks);
    assert!(!home.codex().join("hooks.json.limpid-backup").exists());
}

#[test]
fn should_keep_other_handlers_and_a_backup_when_codex_already_has_hooks() {
    let home = Home::new("codex-existing");
    let other = json!({"hooks": [{"type": "command", "command": "existing-hook"}]});
    let before = serde_json::to_string_pretty(
        &json!({"hooks": {"Stop": [other], "UserPromptSubmit": [other]}}),
    )
    .unwrap();
    fs::create_dir_all(home.codex()).unwrap();
    fs::write(home.hooks(), &before).unwrap();
    #[cfg(unix)]
    fs::set_permissions(home.hooks(), fs::Permissions::from_mode(0o640)).unwrap();

    let run = home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    assert!(
        run.stdout.contains("hooks.json.limpid-backup"),
        "{}",
        run.stdout
    );
    let after = home.hooks_json();
    assert_eq!(after["hooks"]["Stop"], json!([other]));
    assert_eq!(after["hooks"]["UserPromptSubmit"][0], other);
    assert_eq!(
        after["hooks"]["UserPromptSubmit"][1]["hooks"][0]["command"],
        home.hook_command()
    );
    assert_eq!(
        after["hooks"]["UserPromptSubmit"].as_array().unwrap().len(),
        2
    );
    #[cfg(unix)]
    assert_eq!(mode(&home.hooks()), 0o640);
    assert_eq!(
        fs::read_to_string(home.codex().join("hooks.json.limpid-backup")).unwrap(),
        before
    );
    // Everything that was there is still there, byte for byte, around the addition.
    let text = fs::read_to_string(home.hooks()).unwrap();
    assert!(text.starts_with(&before[..before.find("\"UserPromptSubmit\"").unwrap()]));
}

#[test]
fn should_leave_the_hooks_alone_when_codex_already_runs_another_limpid_core() {
    let home = Home::new("codex-elsewhere");
    let before = json!({"hooks": {"UserPromptSubmit": [{"hooks": [
        {"type": "command", "command": "limpid-core codex-hook", "timeout": 30}
    ]}]}})
    .to_string();
    fs::create_dir_all(home.codex()).unwrap();
    fs::write(home.hooks(), &before).unwrap();
    let run = home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    assert!(
        run.stdout.contains("through `limpid-core codex-hook`"),
        "{}",
        run.stdout
    );
    assert_eq!(fs::read_to_string(home.hooks()).unwrap(), before);
    // The skill is still installed, so the connection is whole.
    assert!(home.skill().is_file());
    assert_eq!(home.run(&["codex", "--check"]).code, Some(0));
}

#[test]
fn should_refuse_and_change_nothing_when_another_read_skill_is_installed() {
    let home = Home::new("codex-foreign-skill");
    fs::create_dir_all(home.skill().parent().unwrap()).unwrap();
    fs::write(home.skill(), "my own read skill").unwrap();
    fs::write(home.hooks(), "{}").unwrap();
    let run = home.run(&["codex"]).failed();
    assert!(
        run.stderr.contains("another skill named read"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("SKILL.md"), "{}", run.stderr);
    assert_eq!(fs::read_to_string(home.hooks()).unwrap(), "{}");
    assert_eq!(
        fs::read_to_string(home.skill()).unwrap(),
        "my own read skill"
    );
}

#[test]
fn should_replace_its_own_skill_when_an_older_version_is_installed() {
    let home = Home::new("codex-old-skill");
    home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    fs::write(
        home.skill(),
        "---\nname: read\n---\nRun limpid-core codex SPEC, the old way.\n",
    )
    .unwrap();
    assert_eq!(home.run(&["codex", "--check"]).code, Some(1));
    let run = home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    assert!(
        run.stdout.contains("skill for Codex was updated"),
        "{}",
        run.stdout
    );
    assert_eq!(
        fs::read_to_string(home.skill()).unwrap(),
        repository_file("codex/skills/read/SKILL.md")
    );
}

#[test]
fn should_refuse_and_say_what_to_add_when_codex_hooks_are_not_valid_json() {
    let home = Home::new("codex-broken");
    fs::create_dir_all(home.codex()).unwrap();
    fs::write(home.hooks(), "{ \"hooks\": ").unwrap();
    let run = home.run(&["codex"]).failed();
    assert!(run.stderr.contains("is not valid JSON"), "{}", run.stderr);
    assert!(run.stderr.contains("changed nothing"), "{}", run.stderr);
    assert!(run.stderr.contains("codex-hook"), "{}", run.stderr);
    assert_eq!(fs::read_to_string(home.hooks()).unwrap(), "{ \"hooks\": ");
    assert!(!home.skill().exists());
}

#[test]
fn should_fail_and_write_nothing_when_limpid_core_is_not_beside_limpid() {
    let home = Home::new("codex-no-core");
    fs::remove_file(home.core()).unwrap();
    // Windows may keep a deleted file's name while another process (a virus
    // scanner looking at a new .exe) still has it open.
    for _ in 0..200 {
        if !home.core().exists() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!home.core().exists(), "the stand-in is gone");
    let run = home.run(&["codex"]).failed();
    assert!(
        run.stderr.contains("limpid-core was not found"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("Install Limpid again"),
        "{}",
        run.stderr
    );
    assert!(!home.codex().exists());

    // Present but not executable is no better.
    fs::write(home.core(), "").unwrap();
    home.run(&["codex"]).failed();
    assert!(!home.codex().exists());
}

#[test]
fn should_use_codex_home_when_it_is_set() {
    let home = Home::new("codex-home");
    let elsewhere = home.root.join("other codex");
    let run = Run::of({
        let mut command = home.command(&["codex"]);
        command.env("CODEX_HOME", &elsewhere);
        command
    });
    run.succeeded(CODEX_NEXT_STEP);
    assert!(elsewhere.join("hooks.json").is_file());
    assert!(elsewhere.join("skills/read/SKILL.md").is_file());
    assert!(!home.codex().exists());
}

#[test]
fn should_remove_the_prototype_prompt_only_when_it_is_unchanged() {
    const OLD: &str = "---\ndescription: Open a response or a range of turns in Limpid\nargument-hint: \"[0 | 0..2 | 1..=3 | 2.. | ..4]\"\n---\n/read $ARGUMENTS\n";
    let home = Home::new("codex-prompt");
    let prompt = home.codex().join("prompts/read.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    fs::write(&prompt, OLD).unwrap();
    home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    assert!(!prompt.exists());

    let home = Home::new("codex-own-prompt");
    let prompt = home.codex().join("prompts/read.md");
    fs::create_dir_all(prompt.parent().unwrap()).unwrap();
    fs::write(&prompt, "my own prompt").unwrap();
    home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    assert_eq!(fs::read_to_string(&prompt).unwrap(), "my own prompt");
}

#[test]
fn should_report_the_state_and_change_nothing_when_checking_codex() {
    let home = Home::new("codex-check");
    let run = home.run(&["codex", "--check"]).failed();
    assert!(
        run.stdout.contains("not connected to Codex"),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("limpid setup codex"), "{}", run.stdout);
    assert!(!home.codex().exists());

    home.run(&["codex"]).succeeded(CODEX_NEXT_STEP);
    let run = home.run(&["codex", "--check"]);
    assert_eq!(run.code, Some(0), "{}", run.stdout);
    assert_eq!(run.stdout.trim_end(), "Limpid is connected to Codex.");

    fs::remove_file(home.skill()).unwrap();
    let run = home.run(&["codex", "--check"]).failed();
    assert!(run.stdout.contains("read skill"), "{}", run.stdout);
}

// ---------------------------------------------------------------------------
// pi

#[test]
fn should_write_the_extension_when_pi_has_no_files() {
    let home = Home::new("pi-fresh");
    let run = home.run(&["pi"]).succeeded(PI_NEXT_STEP);
    assert!(
        run.stdout.starts_with("Limpid is now connected to pi."),
        "{}",
        run.stdout
    );
    assert_eq!(
        fs::read_to_string(home.pi_extension()).unwrap(),
        repository_file("pi/read.ts")
    );
    #[cfg(unix)]
    assert_eq!(mode(&home.pi_extension()), 0o644);
}

#[test]
fn should_change_nothing_when_pi_setup_runs_twice() {
    let home = Home::new("pi-twice");
    home.run(&["pi"]).succeeded(PI_NEXT_STEP);
    let run = home.run(&["pi"]).succeeded(PI_NEXT_STEP);
    assert!(run.stdout.contains("nothing was changed"), "{}", run.stdout);
}

#[test]
fn should_update_the_extension_when_an_older_one_is_installed() {
    let home = Home::new("pi-old");
    fs::create_dir_all(home.pi_extension().parent().unwrap()).unwrap();
    fs::write(home.pi_extension(), "// an older limpid extension\n").unwrap();
    let run = home.run(&["pi", "--check"]).failed();
    assert!(run.stdout.contains("out of date"), "{}", run.stdout);
    let run = home.run(&["pi"]).succeeded(PI_NEXT_STEP);
    assert!(run.stdout.contains("was updated"), "{}", run.stdout);
    assert_eq!(
        fs::read_to_string(home.pi_extension()).unwrap(),
        repository_file("pi/read.ts")
    );
}

#[test]
fn should_leave_other_extensions_and_settings_alone_when_setting_up_pi() {
    let home = Home::new("pi-others");
    let agent = home.root.join(".pi/agent");
    fs::create_dir_all(agent.join("extensions")).unwrap();
    fs::write(agent.join("extensions/mine.ts"), "export default () => {}").unwrap();
    fs::write(
        agent.join("settings.json"),
        "{\"packages\": [\"npm:other\"]}",
    )
    .unwrap();
    home.run(&["pi"]).succeeded(PI_NEXT_STEP);
    assert_eq!(
        fs::read_to_string(agent.join("extensions/mine.ts")).unwrap(),
        "export default () => {}"
    );
    assert_eq!(
        fs::read_to_string(agent.join("settings.json")).unwrap(),
        "{\"packages\": [\"npm:other\"]}"
    );
}

#[test]
fn should_write_no_second_copy_when_pi_already_loads_a_checkout_as_a_package() {
    let home = Home::new("pi-package");
    let agent = home.root.join(".pi/agent");
    let checkout = home.root.join("Projects/limpid");
    fs::create_dir_all(checkout.join("integrations/pi")).unwrap();
    fs::write(checkout.join("integrations/pi/read.ts"), "").unwrap();
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("settings.json"),
        "{\"packages\": [\"npm:other\", \"../../Projects/limpid\"]}",
    )
    .unwrap();
    let run = home.run(&["pi"]).succeeded(PI_NEXT_STEP);
    assert!(
        run.stdout.contains("already connected to pi from"),
        "{}",
        run.stdout
    );
    assert!(!home.pi_extension().exists());
    let run = home.run(&["pi", "--check"]);
    assert_eq!(run.code, Some(0), "{}", run.stdout);
}

#[test]
fn should_use_the_pi_agent_directory_when_it_is_set() {
    let home = Home::new("pi-dir");
    let elsewhere = home.root.join("other pi");
    let run = Run::of({
        let mut command = home.command(&["pi"]);
        command.env("PI_CODING_AGENT_DIR", &elsewhere);
        command
    });
    run.succeeded(PI_NEXT_STEP);
    assert!(elsewhere.join("extensions/limpid-read.ts").is_file());
    assert!(!home.root.join(".pi").exists());
}

#[test]
fn should_report_the_state_and_change_nothing_when_checking_pi() {
    let home = Home::new("pi-check");
    let run = home.run(&["pi", "--check"]).failed();
    assert!(run.stdout.contains("not connected to pi"), "{}", run.stdout);
    assert!(run.stdout.contains("limpid setup pi"), "{}", run.stdout);
    assert!(!home.root.join(".pi").exists());

    home.run(&["pi"]).succeeded(PI_NEXT_STEP);
    let run = home.run(&["pi", "--check"]);
    assert_eq!(run.code, Some(0), "{}", run.stdout);
    assert_eq!(run.stdout.trim_end(), "Limpid is connected to pi.");
}

#[test]
fn should_fail_with_a_clear_error_when_the_extensions_folder_cannot_be_made() {
    let home = Home::new("pi-blocked");
    fs::create_dir_all(home.root.join(".pi")).unwrap();
    fs::write(home.root.join(".pi/agent"), "a file in the way").unwrap();
    let run = home.run(&["pi"]).failed();
    assert!(run.stderr.starts_with("limpid: "), "{}", run.stderr);
    assert!(run.stderr.contains(".pi/agent"), "{}", run.stderr);
    assert!(!run.stderr.contains("panicked"), "{}", run.stderr);
}
