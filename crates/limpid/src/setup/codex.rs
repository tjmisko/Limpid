//! `limpid setup codex`: connect Limpid to Codex.
//!
//! Codex runs the `UserPromptSubmit` handlers listed in `hooks.json` of its
//! home (`$CODEX_HOME`, else `~/.codex`). Setup adds one that runs
//! `limpid-core codex-hook`, by the full path of the `limpid-core` installed
//! beside this program, and installs the `read` skill.
//!
//! `hooks.json` belongs to the user. Like Claude Code's settings it is edited
//! as text, so every other handler, the key order and the indentation stay as
//! they were.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use super::{
    Layout, Object, absolute, file_is, json_string, read_settings, skip_space, write_atomically,
    write_settings,
};

/// The skill, as the repository holds it.
const SKILL: &str = include_str!("../../../../integrations/codex/skills/read/SKILL.md");

/// A line every version of limpid's skill has, and no other skill would.
const SKILL_MARK: &str = "limpid-core codex";

/// The event the handler is listed under.
const EVENT: &str = "UserPromptSubmit";

/// What the handler's command ends with, whatever path it starts with.
const HOOK_ARGUMENT: &str = "codex-hook";

/// Seconds Codex gives the handler.
const TIMEOUT: u64 = 30;

/// The prompt file the first prototype wrote. Only this exact text is removed.
const OLD_PROMPT: &str = "---\ndescription: Open a response or a range of turns in Limpid\nargument-hint: \"[0 | 0..2 | 1..=3 | 2.. | ..4]\"\n---\n/read $ARGUMENTS\n";

/// The last sentence of every message that leaves limpid connected.
const NEXT_STEP: &str = "Restart Codex, review and trust the handler with /hooks, then type $read.";

/// Runs `limpid setup codex`. `Ok(false)` is `--check` finding limpid not
/// connected.
pub(super) fn run(check: bool) -> Result<bool, String> {
    let places = Places::from_environment()?;
    if check {
        let (connected, message) = places.check()?;
        println!("{message}");
        return Ok(connected);
    }
    println!("{}", places.connect()?);
    Ok(true)
}

struct Places {
    home: PathBuf,
    hooks: PathBuf,
    skill: PathBuf,
}

impl Places {
    fn from_environment() -> Result<Self, String> {
        let home = match std::env::var_os("CODEX_HOME").filter(|dir| !dir.is_empty()) {
            Some(dir) => absolute(Path::new(&dir))?,
            None => limpid_platform::dirs::home()
                .ok_or("HOME is not set, so Codex's folder cannot be found")?
                .join(".codex"),
        };
        Ok(Self {
            hooks: home.join("hooks.json"),
            skill: home.join("skills/read/SKILL.md"),
            home,
        })
    }

    /// A refusal to touch `hooks.json`, with what to add by hand.
    fn hooks_problem(&self, problem: &str, command: &str) -> String {
        format!(
            "{} {problem}, so Limpid changed nothing in it. To connect Limpid by hand, add this to the \"{EVENT}\" list under \"hooks\" in that file:\n    {}",
            self.hooks.display(),
            group_text(command),
        )
    }

    /// Another skill named `read`, which is not limpid's to replace.
    fn foreign_skill(&self) -> Option<String> {
        let existing = fs::read_to_string(&self.skill).ok()?;
        if existing == SKILL || existing.contains(SKILL_MARK) {
            return None;
        }
        Some(format!(
            "{} is another skill named read, shadowing Limpid. Limpid will not work while shadowed.",
            self.skill.display()
        ))
    }

    fn check(&self) -> Result<(bool, String), String> {
        const HOW: &str = "Run `limpid setup codex` to connect it.";
        let existing = read_settings(&self.hooks)?;
        // A handler that runs any limpid-core counts, so a limpid-core that
        // cannot be found here does not stop the answer.
        let command = limpid_core()
            .and_then(|core| hook_command(&core))
            .unwrap_or_else(|_| HOOK_ARGUMENT.to_owned());
        let plan = plan(existing.as_deref().unwrap_or(""), &command)
            .map_err(|problem| format!("{} {problem}", self.hooks.display()))?;
        Ok(match plan {
            Plan::Write(_) => (false, format!("Limpid is not connected to Codex. {HOW}")),
            Plan::Registered | Plan::Elsewhere(_) if !file_is(&self.skill, SKILL) => (
                false,
                format!(
                    "Limpid is not connected to Codex: its read skill {} is missing or out of date. {HOW}",
                    self.skill.display()
                ),
            ),
            Plan::Elsewhere(command) => (
                true,
                format!("Limpid is connected to Codex, through `{command}`."),
            ),
            Plan::Registered => (true, "Limpid is connected to Codex.".to_owned()),
        })
    }

    fn connect(&self) -> Result<String, String> {
        let command = hook_command(&limpid_core()?)?;
        if let Some(problem) = self.foreign_skill() {
            return Err(problem);
        }
        let existing = read_settings(&self.hooks)?;
        let planned = plan(existing.as_deref().unwrap_or(""), &command)
            .map_err(|problem| self.hooks_problem(&problem, &command))?;
        let skill_updated = self.write_skill()?;
        self.remove_old_prompt();
        let text = match planned {
            Plan::Write(text) => text,
            Plan::Elsewhere(other) => {
                return Ok(format!(
                    "Limpid is already connected to Codex through `{other}`, so its hooks were not changed. {NEXT_STEP}"
                ));
            }
            Plan::Registered if skill_updated => {
                return Ok(format!(
                    "Limpid's read skill for Codex was updated. {NEXT_STEP}"
                ));
            }
            Plan::Registered => {
                return Ok(format!(
                    "Limpid is already connected to Codex, so nothing was changed. {NEXT_STEP}"
                ));
            }
        };
        let backup = write_settings(&self.hooks, existing.as_deref(), &text)
            .map_err(|problem| self.hooks_problem(&problem, &command))?;
        Ok(match backup {
            Some(backup) => format!(
                "Limpid is now connected to Codex; your hooks from before are kept in {}. {NEXT_STEP}",
                backup.display()
            ),
            None => format!("Limpid is now connected to Codex. {NEXT_STEP}"),
        })
    }

    /// Writes the skill. Returns whether the file changed.
    fn write_skill(&self) -> Result<bool, String> {
        if file_is(&self.skill, SKILL) {
            return Ok(false);
        }
        let shown = self.skill.display();
        let parent = self
            .skill
            .parent()
            .ok_or(format!("{shown} has no folder"))?;
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        write_atomically(&self.skill, SKILL.as_bytes(), 0o644)
            .map_err(|error| format!("could not write {shown}: {error}"))?;
        Ok(true)
    }

    fn remove_old_prompt(&self) {
        let prompt = self.home.join("prompts/read.md");
        if file_is(&prompt, OLD_PROMPT) {
            let _ = fs::remove_file(prompt);
        }
    }
}

/// The `limpid-core` installed beside this program, links followed.
fn limpid_core() -> Result<PathBuf, String> {
    let own = std::env::current_exe().map_err(|error| format!("cannot find limpid: {error}"))?;
    let beside = own.with_file_name(format!("limpid-core{}", std::env::consts::EXE_SUFFIX));
    let missing = || {
        format!(
            "limpid-core was not found at {}, so there is nothing for Codex to run. Install Limpid again",
            beside.display()
        )
    };
    let core = limpid_platform::files::canonical(&beside).map_err(|_| missing())?;
    if !limpid_platform::files::is_executable(&core) {
        return Err(missing());
    }
    Ok(core)
}

/// The handler's command: Codex hands it to a shell.
fn hook_command(limpid_core: &Path) -> Result<String, String> {
    let path = limpid_core.to_str().ok_or(format!(
        "{} has a name that is not valid text, so it cannot be written into Codex's hooks",
        limpid_core.display()
    ))?;
    Ok(format!(
        "{} {HOOK_ARGUMENT}",
        limpid_platform::launch::shell_word(path)
    ))
}

fn handler(command: &str) -> Value {
    json!({"type": "command", "command": command, "timeout": TIMEOUT})
}

/// The handler's group as it is written into the file, on one line.
fn group_text(command: &str) -> String {
    format!(
        "{{\"hooks\": [{{\"type\": \"command\", \"command\": {}, \"timeout\": {TIMEOUT}}}]}}",
        json_string(command)
    )
}

/// Whether a handler's command runs some `limpid-core codex-hook`.
fn runs_the_hook(command: &str) -> bool {
    let command = command.trim_end();
    command.ends_with(HOOK_ARGUMENT) && command.contains("limpid-core")
}

#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// The hooks already hold this handler.
    Registered,
    /// The hooks hold a handler that runs another `limpid-core codex-hook`.
    Elsewhere(String),
    /// The hooks need to become this text.
    Write(String),
}

/// What to do with a `hooks.json` that reads `text` (empty when there is no
/// file) so that Codex runs `command` on every prompt. The error is the rest
/// of a sentence that starts with the file's path.
fn plan(text: &str, command: &str) -> Result<Plan, String> {
    let blank = text.trim().is_empty();
    let source = if blank { "{}\n" } else { text };
    let before: Value =
        serde_json::from_str(source).map_err(|error| format!("is not valid JSON ({error})"))?;
    if !before.is_object() {
        return Err("holds JSON that is not an object (it should start with \"{\")".to_owned());
    }
    let hooks = match before.get("hooks") {
        None => None,
        Some(Value::Object(hooks)) => Some(hooks),
        Some(_) => return Err("has a \"hooks\" entry that is not an object".to_owned()),
    };
    let groups = match hooks.and_then(|hooks| hooks.get(EVENT)) {
        None => None,
        Some(Value::Array(groups)) => Some(groups),
        Some(_) => return Err(format!("has a \"{EVENT}\" entry that is not a list")),
    };
    let wanted = handler(command);
    let mut elsewhere = None;
    let handlers = groups
        .into_iter()
        .flatten()
        .filter_map(|group| group.get("hooks")?.as_array())
        .flatten();
    for existing in handlers {
        if *existing == wanted {
            return Ok(Plan::Registered);
        }
        if let Some(other) = existing.get("command").and_then(Value::as_str)
            && runs_the_hook(other)
        {
            elsewhere.get_or_insert_with(|| other.to_owned());
        }
    }
    if let Some(other) = elsewhere {
        return Ok(Plan::Elsewhere(other));
    }

    let unreadable = || "could not be edited safely".to_owned();
    let group = group_text(command);
    let root = Object::scan(source, skip_space(source.as_bytes(), 0)).ok_or_else(unreadable)?;
    let around = root.layout(source).unwrap_or(Layout {
        newline: Some("\n"),
        indent: "  ".to_owned(),
    });
    let event = format!("\"{EVENT}\": [{group}]");
    let edited = match root
        .members
        .iter()
        .rev()
        .find(|member| member.key == "hooks")
    {
        None => {
            let hooks = format!(
                "\"hooks\": {}",
                around.child().object(&around.indent, &event)
            );
            if root.members.is_empty() {
                root.replaced(source, &around.object("", &hooks))
            } else {
                root.appended(source, &around, &hooks)
            }
        }
        Some(hooks) => {
            let hooks = Object::scan(source, hooks.value.start).ok_or_else(unreadable)?;
            match hooks
                .members
                .iter()
                .rev()
                .find(|member| member.key == EVENT)
            {
                None => match hooks.layout(source) {
                    Some(inside) => hooks.appended(source, &inside, &event),
                    None => hooks.replaced(source, &around.child().object(&around.indent, &event)),
                },
                Some(groups) => {
                    with_element(source, groups.value.clone(), &group).ok_or_else(unreadable)?
                }
            }
        }
    };

    let mut expected = before.clone();
    let list = expected
        .as_object_mut()
        .ok_or_else(unreadable)?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(unreadable)?
        .entry(EVENT)
        .or_insert_with(|| json!([]));
    list.as_array_mut()
        .ok_or_else(unreadable)?
        .push(json!({"hooks": [wanted]}));
    if serde_json::from_str::<Value>(&edited).ok().as_ref() != Some(&expected) {
        return Err(unreadable());
    }
    Ok(Plan::Write(edited))
}

/// The text with `element` added at the end of the list that spans `list`,
/// brackets included. It goes on a line of its own when the list's closing
/// bracket has one.
fn with_element(text: &str, list: std::ops::Range<usize>, element: &str) -> Option<String> {
    let close = list.end.checked_sub(1)?;
    if text.as_bytes().get(list.start) != Some(&b'[') || text.as_bytes().get(close) != Some(&b']') {
        return None;
    }
    let inside = text.get(list.start + 1..close)?;
    let kept = inside.trim_end_matches([' ', '\t', '\n', '\r']);
    let mut edited = text.to_owned();
    if kept.trim().is_empty() {
        edited.replace_range(list, &format!("[{element}]"));
        return Some(edited);
    }
    let tail = &inside[kept.len()..];
    let addition = match tail.rfind('\n') {
        Some(line_start) => {
            let newline = if tail.contains('\r') { "\r\n" } else { "\n" };
            let closing_indent = &tail[line_start + 1..];
            let step = if closing_indent.contains('\t') {
                "\t"
            } else {
                "  "
            };
            format!(",{newline}{closing_indent}{step}{element}")
        }
        None => format!(", {element}"),
    };
    edited.insert_str(list.start + 1 + kept.len(), &addition);
    Some(edited)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND: &str = "/home/someone/.local/bin/limpid-core codex-hook";
    const GROUP: &str = r#"{"hooks": [{"type": "command", "command": "/home/someone/.local/bin/limpid-core codex-hook", "timeout": 30}]}"#;

    fn written(text: &str) -> String {
        match plan(text, COMMAND) {
            Ok(Plan::Write(text)) => text,
            other => panic!("expected an edit, got {other:?}"),
        }
    }

    #[test]
    fn should_write_only_the_handler_when_there_are_no_hooks() {
        let expected =
            format!("{{\n  \"hooks\": {{\n    \"UserPromptSubmit\": [{GROUP}]\n  }}\n}}\n");
        assert_eq!(written(""), expected);
        assert_eq!(written(" \n"), expected);
        assert_eq!(written("{}\n"), expected);
    }

    #[test]
    fn should_keep_other_handlers_and_events_when_adding_to_a_list() {
        let text = "{\n  \"hooks\": {\n    \"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"existing\"}]}],\n    \"UserPromptSubmit\": [\n      {\"hooks\": [{\"type\": \"command\", \"command\": \"existing\"}]}\n    ]\n  }\n}\n";
        assert_eq!(
            written(text),
            format!(
                "{{\n  \"hooks\": {{\n    \"Stop\": [{{\"hooks\": [{{\"type\": \"command\", \"command\": \"existing\"}}]}}],\n    \"UserPromptSubmit\": [\n      {{\"hooks\": [{{\"type\": \"command\", \"command\": \"existing\"}}]}},\n      {GROUP}\n    ]\n  }}\n}}\n"
            )
        );
    }

    #[test]
    fn should_stay_on_one_line_when_the_list_is_on_one_line() {
        assert_eq!(
            written("{\"hooks\":{\"UserPromptSubmit\":[{\"hooks\":[]}]}}"),
            format!("{{\"hooks\":{{\"UserPromptSubmit\":[{{\"hooks\":[]}}, {GROUP}]}}}}")
        );
        assert_eq!(
            written("{\"hooks\":{\"UserPromptSubmit\":[ ]}}"),
            format!("{{\"hooks\":{{\"UserPromptSubmit\":[{GROUP}]}}}}")
        );
    }

    #[test]
    fn should_add_the_event_when_hooks_has_other_events_or_none() {
        assert_eq!(
            written("{\n\t\"hooks\": {\n\t\t\"Stop\": []\n\t}\n}\n"),
            format!(
                "{{\n\t\"hooks\": {{\n\t\t\"Stop\": [],\n\t\t\"UserPromptSubmit\": [{GROUP}]\n\t}}\n}}\n"
            )
        );
        assert_eq!(
            written("{\n  \"description\": \"mine\",\n  \"hooks\": {}\n}\n"),
            format!(
                "{{\n  \"description\": \"mine\",\n  \"hooks\": {{\n    \"UserPromptSubmit\": [{GROUP}]\n  }}\n}}\n"
            )
        );
    }

    #[test]
    fn should_add_hooks_after_the_last_key_when_the_file_has_none() {
        assert_eq!(
            written("{\n    \"description\": \"mine\"\n}\n"),
            format!(
                "{{\n    \"description\": \"mine\",\n    \"hooks\": {{\n        \"UserPromptSubmit\": [{GROUP}]\n    }}\n}}\n"
            )
        );
    }

    #[test]
    fn should_count_as_registered_when_the_same_handler_is_listed() {
        let text = written("");
        assert_eq!(plan(&text, COMMAND), Ok(Plan::Registered));
        // Written by the Python installer: other spacing, the same handler.
        let python = serde_json::to_string_pretty(
            &json!({"hooks": {"UserPromptSubmit": [{"hooks": [handler(COMMAND)]}]}}),
        )
        .unwrap();
        assert_eq!(plan(&python, COMMAND), Ok(Plan::Registered));
    }

    #[test]
    fn should_leave_the_hooks_alone_when_another_limpid_core_is_listed() {
        for other in [
            "limpid-core codex-hook",
            "'/opt/my tools/limpid-core' codex-hook ",
        ] {
            let text = json!({"hooks": {"UserPromptSubmit": [{"hooks": [
                {"type": "command", "command": other, "timeout": 30}
            ]}]}})
            .to_string();
            assert_eq!(
                plan(&text, COMMAND),
                Ok(Plan::Elsewhere(other.to_owned())),
                "{other}"
            );
        }
        // The same command with another timeout is not this handler either.
        let text = json!({"hooks": {"UserPromptSubmit": [{"hooks": [
            {"type": "command", "command": COMMAND, "timeout": 5}
        ]}]}})
        .to_string();
        assert_eq!(
            plan(&text, COMMAND),
            Ok(Plan::Elsewhere(COMMAND.to_owned()))
        );
    }

    #[test]
    fn should_not_take_an_unrelated_handler_for_the_hook() {
        for other in ["codex-hook", "limpid-core codex 0", "echo limpid-core"] {
            assert!(!runs_the_hook(other), "{other}");
        }
    }

    #[test]
    fn should_refuse_when_the_file_cannot_hold_the_handler() {
        let problems = [
            ("{", "not valid JSON"),
            ("// note\n{}", "not valid JSON"),
            ("[]", "not an object"),
            ("{\"hooks\": []}", "\"hooks\" entry that is not an object"),
            ("{\"hooks\": null}", "\"hooks\" entry that is not an object"),
            (
                "{\"hooks\": {\"UserPromptSubmit\": {}}}",
                "\"UserPromptSubmit\" entry that is not a list",
            ),
        ];
        for (text, expected) in problems {
            let problem = plan(text, COMMAND).unwrap_err();
            assert!(problem.contains(expected), "{text}: {problem}");
        }
    }

    #[test]
    fn should_skip_groups_that_are_not_shaped_like_groups() {
        let text = "{\"hooks\": {\"UserPromptSubmit\": [1, null, {\"hooks\": 2}, {\"x\": []}]}}";
        let value: Value = serde_json::from_str(&written(text)).unwrap();
        let groups = value["hooks"]["UserPromptSubmit"].as_array().unwrap();
        assert_eq!(groups.len(), 5);
        assert_eq!(groups[4]["hooks"][0], handler(COMMAND));
    }

    #[test]
    fn should_leave_a_plain_path_unquoted_in_the_hook_command() {
        let core = if cfg!(windows) {
            r"C:\Users\someone\.local\bin\limpid-core.exe"
        } else {
            "/home/someone/.local/bin/limpid-core"
        };
        assert_eq!(
            hook_command(Path::new(core)).unwrap(),
            format!("{core} codex-hook")
        );
    }

    #[test]
    fn should_escape_the_command_when_it_holds_quotes_or_backslashes() {
        let command = "'/we \"said\" \\ é/limpid-core' codex-hook";
        let Ok(Plan::Write(text)) = plan("{}", command) else {
            panic!("expected an edit");
        };
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
            command
        );
    }

    #[test]
    fn should_recognize_every_version_of_its_own_skill() {
        assert!(SKILL.contains(SKILL_MARK));
    }
}
