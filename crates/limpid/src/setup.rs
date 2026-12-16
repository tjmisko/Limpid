//! `limpid setup claude|codex|pi`: connect Limpid to an agent. This file is
//! Claude Code's setup and what the three share; Codex and pi have a module
//! each.
//!
//! Claude Code loads a plugin from every directory named in the environment
//! variable `CLAUDE_CODE_PLUGIN_DIRS`, which users set under the top-level
//! `env` object of its `settings.json`. A release install has no checkout of
//! this repository, so the plugin's files are compiled in here, written to
//! limpid's data directory, and that directory is added to the variable.
//!
//! The settings file belongs to the user. It is edited as text, not parsed
//! and written back, so every other key, the key order, the indentation and
//! the line endings stay as they were.

use std::{
    ffi::OsString,
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use serde_json::Value;

mod codex;
mod pi;

/// The variable Claude Code reads its plugin directories from.
const PLUGIN_DIRS: &str = "CLAUDE_CODE_PLUGIN_DIRS";

/// What separates the directories in it. Claude Code splits the value on
/// Node's `path.delimiter`, which is `:` on macOS and Linux and `;` on
/// Windows, trims each entry and drops the empty ones.
const SEPARATOR: char = limpid_platform::files::PATH_LIST_SEPARATOR;

/// The last sentence of every message that leaves limpid connected.
const NEXT_STEP: &str = "Restart Claude Code, then type /read.";

const USAGE: &str = "Usage: limpid setup AGENT [--check]\n       limpid setup claude          connect Limpid to Claude Code\n       limpid setup codex           connect Limpid to Codex\n       limpid setup pi              connect Limpid to pi\n       limpid setup AGENT --check   say whether it is connected, and change nothing\n       Supported: claude, codex, pi";

/// The files Claude Code needs to run the plugin, by their path inside the
/// plugin directory. The plugin's tests and its `tsconfig.json` are for
/// development and stay out.
const PLUGIN_FILES: [(&str, &str); 4] = [
    (
        ".claude-plugin/plugin.json",
        include_str!("../../../integrations/claude-code/.claude-plugin/plugin.json"),
    ),
    (
        "hooks/hooks.json",
        include_str!("../../../integrations/claude-code/hooks/hooks.json"),
    ),
    (
        "hooks/register.ts",
        include_str!("../../../integrations/claude-code/hooks/register.ts"),
    ),
    (
        "CLAUDE.md",
        include_str!("../../../integrations/claude-code/CLAUDE.md"),
    ),
];

/// The `name` in the plugin's `plugin.json`: how another copy of this plugin
/// is recognized.
const PLUGIN_NAME: &str = "limpid";

/// Runs `limpid setup …` with the arguments after `setup`. `Ok(false)` is
/// `--check` finding limpid not connected: the message is already printed and
/// the exit status is 1.
pub fn run(args: impl Iterator<Item = OsString>) -> Result<bool, String> {
    let mut agent = None;
    let mut check = false;
    for arg in args {
        match arg.to_str() {
            Some("--check") => check = true,
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return Ok(true);
            }
            Some(option) if option.starts_with('-') => {
                return Err(format!("unknown option: {option}\n{USAGE}"));
            }
            Some(name) if agent.is_none() => agent = Some(name.to_owned()),
            _ => return Err(format!("setup takes one agent\n{USAGE}")),
        }
    }
    match agent.as_deref() {
        Some("claude") => {}
        Some("codex") => return codex::run(check),
        Some("pi") => return pi::run(check),
        Some(other) => {
            return Err(format!(
                "setup does not know \"{other}\"; it supports claude, codex and pi\n{USAGE}"
            ));
        }
        None => return Err(format!("setup needs the name of an agent\n{USAGE}")),
    }
    let places = Places::from_environment()?;
    if check {
        let (connected, message) = places.check()?;
        println!("{message}");
        return Ok(connected);
    }
    println!("{}", places.connect()?);
    Ok(true)
}

/// Where setup reads and writes.
struct Places {
    /// The directory the plugin's files go to.
    plugin: PathBuf,
    /// Claude Code's `settings.json`.
    settings: PathBuf,
    home: Option<PathBuf>,
}

impl Places {
    fn from_environment() -> Result<Self, String> {
        let home = limpid_platform::dirs::home();
        let data = limpid_platform::dirs::data()
            .ok_or("HOME is not set, so there is nowhere to put the plugin")?;
        let plugin = absolute(&data.join("limpid/integrations/claude-code"))?;
        let config = match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => home
                .as_ref()
                .ok_or("HOME is not set, so Claude Code's settings cannot be found")?
                .join(".claude"),
        };
        Ok(Self {
            plugin,
            settings: absolute(&config)?.join("settings.json"),
            home,
        })
    }

    /// The plugin directory as it is written into the settings.
    fn plugin_text(&self) -> Result<&str, String> {
        let shown = self.plugin.display();
        let text = self.plugin.to_str().ok_or(format!(
            "the plugin folder {shown} has a name that is not valid text, so it cannot be written into Claude Code's settings"
        ))?;
        if text.contains(SEPARATOR) {
            return Err(format!(
                "the plugin folder {shown} has a \"{SEPARATOR}\" in its path, which Claude Code reads as the gap between two folders. Set XDG_DATA_HOME to a folder without one and run this again"
            ));
        }
        Ok(text)
    }

    fn plan(&self) -> Result<(Option<String>, Plan), String> {
        let directory = self.plugin_text()?;
        let existing = read_settings(&self.settings)?;
        let plan = plan(
            existing.as_deref().unwrap_or(""),
            directory,
            self.home.as_deref(),
        )
        .map_err(|problem| self.settings_problem(&problem, directory))?;
        Ok((existing, plan))
    }

    /// A refusal to touch the settings, with what to add by hand.
    fn settings_problem(&self, problem: &str, directory: &str) -> String {
        format!(
            "{} {problem}, so Limpid changed nothing in it. To connect Limpid by hand, put this line inside the \"env\" section of that file:\n    \"{PLUGIN_DIRS}\": {}",
            self.settings.display(),
            json_string(directory),
        )
    }

    fn check(&self) -> Result<(bool, String), String> {
        const HOW: &str = "Run `limpid setup claude` to connect it.";
        let (_, plan) = self.plan()?;
        Ok(match plan {
            Plan::Elsewhere(other) => (
                true,
                format!(
                    "Limpid is connected to Claude Code, from {}.",
                    other.display()
                ),
            ),
            Plan::Write(_) => (
                false,
                format!("Limpid is not connected to Claude Code. {HOW}"),
            ),
            Plan::Registered if !plugin_is_current(&self.plugin) => (
                false,
                format!(
                    "Limpid is not connected to Claude Code: its plugin files in {} are missing or out of date. {HOW}",
                    self.plugin.display()
                ),
            ),
            Plan::Registered => (true, "Limpid is connected to Claude Code.".to_owned()),
        })
    }

    fn connect(&self) -> Result<String, String> {
        let directory = self.plugin_text()?;
        let existing = read_settings(&self.settings)?;
        let planned = plan(
            existing.as_deref().unwrap_or(""),
            directory,
            self.home.as_deref(),
        );
        if let Ok(Plan::Elsewhere(other)) = &planned {
            return Ok(format!(
                "Limpid is already connected to Claude Code from {}, so nothing was changed. {NEXT_STEP}",
                other.display()
            ));
        }
        // The files go in even when the settings cannot be edited, so that
        // the line to add by hand names a folder that holds the plugin.
        let updated = write_plugin(&self.plugin)?;
        let text = match planned.map_err(|problem| self.settings_problem(&problem, directory))? {
            Plan::Write(text) => text,
            Plan::Registered | Plan::Elsewhere(_) if updated => {
                return Ok(format!(
                    "Limpid's plugin for Claude Code was updated. {NEXT_STEP}"
                ));
            }
            Plan::Registered | Plan::Elsewhere(_) => {
                return Ok(format!(
                    "Limpid is already connected to Claude Code, so nothing was changed. {NEXT_STEP}"
                ));
            }
        };
        let backup = write_settings(&self.settings, existing.as_deref(), &text)
            .map_err(|problem| self.settings_problem(&problem, directory))?;
        Ok(match backup {
            Some(backup) => format!(
                "Limpid is now connected to Claude Code; your settings from before are kept in {}. {NEXT_STEP}",
                backup.display()
            ),
            None => format!("Limpid is now connected to Claude Code. {NEXT_STEP}"),
        })
    }
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn json_string(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

// ---------------------------------------------------------------------------
// The plugin's files

/// Writes the compiled-in plugin files over whatever is there. Returns
/// whether any file changed.
fn write_plugin(directory: &Path) -> Result<bool, String> {
    let mut changed = false;
    for (name, content) in PLUGIN_FILES {
        let path = directory.join(name);
        if file_is(&path, content) {
            continue;
        }
        let shown = path.display();
        let parent = path.parent().ok_or(format!("{shown} has no folder"))?;
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        write_atomically(&path, content.as_bytes(), 0o644)
            .map_err(|error| format!("could not write {shown}: {error}"))?;
        changed = true;
    }
    Ok(changed)
}

fn plugin_is_current(directory: &Path) -> bool {
    PLUGIN_FILES
        .iter()
        .all(|(name, content)| file_is(&directory.join(name), content))
}

fn file_is(path: &Path, content: &str) -> bool {
    fs::read(path).is_ok_and(|bytes| bytes == content.as_bytes())
}

/// Whether `directory` holds a copy of this plugin, such as a checkout's
/// `integrations/claude-code`.
fn is_limpid_plugin(directory: &Path) -> bool {
    let Ok(manifest) = fs::read_to_string(directory.join(".claude-plugin/plugin.json")) else {
        return false;
    };
    serde_json::from_str::<Value>(&manifest)
        .is_ok_and(|manifest| manifest.get("name").and_then(Value::as_str) == Some(PLUGIN_NAME))
}

// ---------------------------------------------------------------------------
// Reading and writing the settings file

/// The settings as text, or `None` when there is no file yet.
fn read_settings(path: &Path) -> Result<Option<String>, String> {
    let shown = path.display();
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(path).is_ok() {
                return Err(format!(
                    "{shown} is a link to a file that does not exist, so Limpid changed nothing"
                ));
            }
            return Ok(None);
        }
        Err(error) => return Err(format!("could not read {shown}: {error}")),
    };
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("{shown} is not valid UTF-8 text, so Limpid changed nothing in it"))
}

/// What is said when the settings are not what was read at the start.
const CHANGED_MEANWHILE: &str = "was changed by another program while Limpid was editing it";

/// Replaces the settings with `text`, through a temporary file renamed into
/// place. A link is followed: the file it names is replaced and the link
/// stays. `existing` is what was read at the start: the file is read again
/// just before the rename, and when it no longer says that, nothing changes.
/// Returns the backup when this call made one. The error is the rest of a
/// sentence that starts with the path.
fn write_settings(
    path: &Path,
    existing: Option<&str>,
    text: &str,
) -> Result<Option<PathBuf>, String> {
    let Some(existing) = existing else {
        let parent = path.parent().ok_or("has no folder")?;
        fs::create_dir_all(parent).map_err(|error| format!("could not be created ({error})"))?;
        // Settings can hold tokens, so a new file is private to the user.
        let mut appeared = false;
        let written = write_atomically_if(path, text.as_bytes(), 0o600, || {
            appeared = fs::symlink_metadata(path).is_ok();
            !appeared
        });
        if appeared {
            return Err(CHANGED_MEANWHILE.to_owned());
        }
        written.map_err(|error| format!("could not be created ({error})"))?;
        return Ok(None);
    };
    let real = limpid_platform::files::canonical(path)
        .map_err(|error| format!("could not be found ({error})"))?;
    let metadata =
        fs::metadata(&real).map_err(|error| format!("could not be inspected ({error})"))?;
    // A rename would replace a read-only file without complaint. Whoever
    // made it read-only did not ask for that.
    if metadata.permissions().readonly() {
        return Err("is read-only".to_owned());
    }
    let mode = limpid_platform::files::mode(&metadata);
    let backup = backup_path(path);
    let made_backup = fs::symlink_metadata(&backup).is_err();
    if made_backup {
        write_atomically(&backup, existing.as_bytes(), mode)
            .map_err(|error| format!("could not be backed up ({error})"))?;
    }
    let mut changed = false;
    let written = write_atomically_if(&real, text.as_bytes(), mode, || {
        changed = !fs::read(&real).is_ok_and(|now| now == existing.as_bytes());
        !changed
    });
    if written.is_err() && made_backup {
        let _ = fs::remove_file(&backup);
    }
    if changed {
        return Err(CHANGED_MEANWHILE.to_owned());
    }
    written.map_err(|error| format!("could not be written ({error})"))?;
    Ok(made_backup.then_some(backup))
}

/// `settings.json.limpid-backup` beside the settings path, which for a link
/// is beside the link. It is written once and never replaced, so it stays the
/// file as it was before limpid first touched it.
fn backup_path(settings: &Path) -> PathBuf {
    let mut name = settings
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("settings.json"));
    name.push(".limpid-backup");
    settings.with_file_name(name)
}

/// Writes `bytes` to a temporary file in the directory of `path`, then
/// renames it over `path`, so a reader sees the old file or the new one and
/// never a part of either.
fn write_atomically(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    write_atomically_if(path, bytes, mode, || true)
}

/// [`write_atomically`], with `still_wanted` asked once the temporary file is
/// complete, immediately before the rename. When it says no, `path` is left
/// as it is and the error is `Other`.
fn write_atomically_if(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    still_wanted: impl FnOnce() -> bool,
) -> io::Result<()> {
    let mut name = OsString::from(".");
    name.push(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    name.push(format!(".limpid-tmp-{}", std::process::id()));
    let temporary = path.with_file_name(name);
    let _ = fs::remove_file(&temporary);
    let written = (|| {
        let mut file = limpid_platform::files::create_new_with_mode(&temporary, mode)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        if !still_wanted() {
            return Err(io::Error::other("the file changed"));
        }
        fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

// ---------------------------------------------------------------------------
// Deciding what the settings should say

#[derive(Debug, PartialEq, Eq)]
enum Plan {
    /// The settings already name this plugin directory.
    Registered,
    /// The settings name another directory that holds this plugin.
    Elsewhere(PathBuf),
    /// The settings need to become this text.
    Write(String),
}

/// What to do with settings that read `text` (empty when there is no file)
/// so that Claude Code loads the plugin in `directory`. The error is the rest
/// of a sentence that starts with the settings path.
fn plan(text: &str, directory: &str, home: Option<&Path>) -> Result<Plan, String> {
    // An empty file is a file with nothing set.
    let blank = text.trim().is_empty();
    let source = if blank { "{}\n" } else { text };
    let before: Value =
        serde_json::from_str(source).map_err(|error| format!("is not valid JSON ({error})"))?;
    if !before.is_object() {
        return Err("holds JSON that is not an object (it should start with \"{\")".to_owned());
    }
    let unreadable = || "could not be edited safely".to_owned();
    let root = Object::scan(source, skip_space(source.as_bytes(), 0)).ok_or_else(unreadable)?;
    let pair = |value: &str| format!("{}: {}", json_string(PLUGIN_DIRS), json_string(value));

    // serde_json keeps the last of two members with one name, and so does
    // JavaScript, so the last one is the one to read and to edit.
    let Some(env) = root.members.iter().rev().find(|member| member.key == "env") else {
        let inside = root.layout(source).unwrap_or(Layout {
            newline: Some("\n"),
            indent: "  ".to_owned(),
        });
        let env = format!(
            "\"env\": {}",
            inside.child().object(&inside.indent, &pair(directory))
        );
        let edited = if root.members.is_empty() {
            root.replaced(source, &inside.object("", &env))
        } else {
            root.appended(source, &inside, &env)
        };
        return verified(&before, PLUGIN_DIRS, directory, edited);
    };
    if source.as_bytes().get(env.value.start) != Some(&b'{') {
        return Err("has an \"env\" entry that is not an object".to_owned());
    }
    let env = Object::scan(source, env.value.start).ok_or_else(unreadable)?;
    // Claude Code matches the names in `env` without regard to case.
    let existing = env
        .members
        .iter()
        .rev()
        .find(|member| member.key == PLUGIN_DIRS)
        .or_else(|| {
            env.members
                .iter()
                .rev()
                .find(|member| member.key.eq_ignore_ascii_case(PLUGIN_DIRS))
        });
    let Some(existing) = existing else {
        let edited = match env.layout(source) {
            Some(inside) => env.appended(source, &inside, &pair(directory)),
            None => {
                let around = root.layout(source).ok_or_else(unreadable)?;
                env.replaced(
                    source,
                    &around.child().object(&around.indent, &pair(directory)),
                )
            }
        };
        return verified(&before, PLUGIN_DIRS, directory, edited);
    };
    let value: Value =
        serde_json::from_str(&source[existing.value.clone()]).map_err(|_| unreadable())?;
    let Value::String(value) = value else {
        return Err(format!("has a {PLUGIN_DIRS} entry that is not text"));
    };
    let entries: Vec<PathBuf> = value
        .split(SEPARATOR)
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| expand_home(entry, home))
        .collect();
    if entries
        .iter()
        .any(|entry| same_directory(entry, Path::new(directory)))
    {
        return Ok(Plan::Registered);
    }
    if let Some(other) = entries.iter().find(|entry| is_limpid_plugin(entry)) {
        return Ok(Plan::Elsewhere(other.clone()));
    }
    let joined = if entries.is_empty() {
        directory.to_owned()
    } else {
        let kept = value.trim().trim_end_matches(SEPARATOR).trim_end();
        format!("{kept}{SEPARATOR}{directory}")
    };
    let mut edited = source.to_owned();
    edited.replace_range(existing.value.clone(), &json_string(&joined));
    verified(&before, &existing.key, &joined, edited)
}

/// The edit as a plan, once the edited text is shown to parse to the settings
/// from before with exactly `env[key]` set to `value`.
fn verified(before: &Value, key: &str, value: &str, edited: String) -> Result<Plan, String> {
    let mut expected = before.clone();
    let root = expected.as_object_mut().ok_or("is not an object")?;
    let env = root
        .entry("env")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    env.as_object_mut()
        .ok_or("has an \"env\" entry that is not an object")?
        .insert(key.to_owned(), Value::String(value.to_owned()));
    if serde_json::from_str::<Value>(&edited).ok().as_ref() != Some(&expected) {
        return Err("could not be edited safely".to_owned());
    }
    Ok(Plan::Write(edited))
}

/// `~` and `~/…` as Claude Code reads them; anything else as written.
fn expand_home(entry: &str, home: Option<&Path>) -> PathBuf {
    let Some(home) = home else {
        return PathBuf::from(entry);
    };
    if entry == "~" {
        return home.to_path_buf();
    }
    match entry.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(entry),
    }
}

/// Whether two paths name one directory: the same once written out (which
/// ignores a trailing slash), or the same once links are followed.
fn same_directory(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Finding the places to edit in JSON text
//
// These run only on text serde_json has already accepted. They still return
// `None` instead of indexing past the end, so a surprise is an error and not
// a panic.

/// One `"key": value` of an object, by where it sits in the text.
struct Member {
    key: String,
    key_start: usize,
    value: std::ops::Range<usize>,
}

/// An object in the text: its braces and its members, in order.
struct Object {
    open: usize,
    close: usize,
    members: Vec<Member>,
}

/// How the members of an object are set out.
struct Layout {
    /// The line ending between members, or `None` when they share a line.
    newline: Option<&'static str>,
    /// What comes before each member on its line.
    indent: String,
}

impl Layout {
    /// The layout one level further in. Its extra indent is this level's
    /// indent, which is right when this is the outermost object: the only
    /// case it is used for.
    fn child(&self) -> Self {
        let step = if self.indent.is_empty() {
            "  "
        } else {
            &self.indent
        };
        Self {
            newline: self.newline,
            indent: format!("{}{step}", self.indent),
        }
    }

    /// An object holding one member, set out this way, with its closing
    /// brace indented by `closing`.
    fn object(&self, closing: &str, member: &str) -> String {
        match self.newline {
            Some(newline) => format!("{{{newline}{}{member}{newline}{closing}}}", self.indent),
            None => format!("{{{member}}}"),
        }
    }
}

impl Object {
    /// Reads the object whose `{` is at `open`.
    fn scan(text: &str, open: usize) -> Option<Self> {
        let bytes = text.as_bytes();
        if *bytes.get(open)? != b'{' {
            return None;
        }
        let mut members = Vec::new();
        let mut at = skip_space(bytes, open + 1);
        while *bytes.get(at)? != b'}' {
            let key_start = at;
            let key_end = string_end(bytes, at)?;
            let key = serde_json::from_str(text.get(key_start..key_end)?).ok()?;
            let colon = skip_space(bytes, key_end);
            if *bytes.get(colon)? != b':' {
                return None;
            }
            let value_start = skip_space(bytes, colon + 1);
            let value_end = value_end(bytes, value_start)?;
            members.push(Member {
                key,
                key_start,
                value: value_start..value_end,
            });
            at = skip_space(bytes, value_end);
            if *bytes.get(at)? == b',' {
                at = skip_space(bytes, at + 1);
            }
        }
        Some(Self {
            open,
            close: at,
            members,
        })
    }

    /// How this object's members are set out, read from the space in front
    /// of the last one. `None` for an object with no members.
    fn layout(&self, text: &str) -> Option<Layout> {
        let last = self.members.last()?;
        let before = &text[..last.key_start];
        let lead = &before[before.trim_end_matches([' ', '\t', '\n', '\r']).len()..];
        let Some(line_start) = lead.rfind('\n') else {
            return Some(Layout {
                newline: None,
                indent: String::new(),
            });
        };
        Some(Layout {
            newline: Some(if lead.contains('\r') { "\r\n" } else { "\n" }),
            indent: lead[line_start + 1..].to_owned(),
        })
    }

    /// The text with `member` added after this object's last member.
    fn appended(&self, text: &str, layout: &Layout, member: &str) -> String {
        let Some(last) = self.members.last() else {
            return text.to_owned();
        };
        let addition = match layout.newline {
            Some(newline) => format!(",{newline}{}{member}", layout.indent),
            None => format!(", {member}"),
        };
        let mut edited = text.to_owned();
        edited.insert_str(last.value.end, &addition);
        edited
    }

    /// The text with this object, braces included, replaced by `object`.
    fn replaced(&self, text: &str, object: &str) -> String {
        let mut edited = text.to_owned();
        edited.replace_range(self.open..=self.close, object);
        edited
    }
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while matches!(bytes.get(at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        at += 1;
    }
    at
}

/// The index just past the string whose opening quote is at `at`.
fn string_end(bytes: &[u8], at: usize) -> Option<usize> {
    if *bytes.get(at)? != b'"' {
        return None;
    }
    let mut at = at + 1;
    loop {
        match *bytes.get(at)? {
            b'\\' => at += 2,
            b'"' => return Some(at + 1),
            _ => at += 1,
        }
    }
}

/// The index just past the value that starts at `at`.
fn value_end(bytes: &[u8], at: usize) -> Option<usize> {
    match *bytes.get(at)? {
        b'"' => string_end(bytes, at),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut at = at;
            loop {
                match *bytes.get(at)? {
                    b'"' => {
                        at = string_end(bytes, at)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(at + 1);
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
        }
        _ => {
            let mut at = at;
            while !matches!(
                bytes.get(at),
                None | Some(b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r')
            ) {
                at += 1;
            }
            Some(at)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR: &str = "/data/limpid/integrations/claude-code";

    fn written(text: &str) -> String {
        match plan(text, DIR, Some(Path::new("/home/someone"))) {
            Ok(Plan::Write(text)) => text,
            other => panic!("expected an edit, got {other:?}"),
        }
    }

    #[test]
    fn should_write_only_the_env_key_when_there_are_no_settings() {
        let expected = format!("{{\n  \"env\": {{\n    \"{PLUGIN_DIRS}\": \"{DIR}\"\n  }}\n}}\n");
        assert_eq!(written(""), expected);
        assert_eq!(written("  \n"), expected);
        assert_eq!(written("{}\n"), expected);
    }

    #[test]
    fn should_add_an_env_object_after_the_last_key_when_none_exists() {
        let text = "{\n  \"model\": \"opus\",\n  \"hooks\": {\"a\": [1, 2]}\n}\n";
        assert_eq!(
            written(text),
            format!(
                "{{\n  \"model\": \"opus\",\n  \"hooks\": {{\"a\": [1, 2]}},\n  \"env\": {{\n    \"{PLUGIN_DIRS}\": \"{DIR}\"\n  }}\n}}\n"
            )
        );
    }

    #[test]
    fn should_keep_tabs_and_crlf_line_endings_when_adding_the_key() {
        let text = "{\r\n\t\"env\": {\r\n\t\t\"A\": \"1\"\r\n\t},\r\n\t\"z\": true\r\n}\r\n";
        assert_eq!(
            written(text),
            format!(
                "{{\r\n\t\"env\": {{\r\n\t\t\"A\": \"1\",\r\n\t\t\"{PLUGIN_DIRS}\": \"{DIR}\"\r\n\t}},\r\n\t\"z\": true\r\n}}\r\n"
            )
        );
    }

    #[test]
    fn should_stay_on_one_line_when_the_settings_are_on_one_line() {
        assert_eq!(
            written("{\"a\":1,\"env\":{\"B\":\"2\"}}"),
            format!("{{\"a\":1,\"env\":{{\"B\":\"2\", \"{PLUGIN_DIRS}\": \"{DIR}\"}}}}")
        );
        assert_eq!(
            written("{\"a\":1}"),
            format!("{{\"a\":1, \"env\": {{\"{PLUGIN_DIRS}\": \"{DIR}\"}}}}")
        );
    }

    #[test]
    fn should_fill_an_empty_env_object_when_one_exists() {
        assert_eq!(
            written("{\n    \"env\": {},\n    \"a\": 1\n}\n"),
            format!(
                "{{\n    \"env\": {{\n        \"{PLUGIN_DIRS}\": \"{DIR}\"\n    }},\n    \"a\": 1\n}}\n"
            )
        );
    }

    #[test]
    fn should_not_be_fooled_by_braces_and_quotes_inside_strings() {
        let text = "{\n  \"note\": \"a } \\\" { \\\\\",\n  \"env\": {\n    \"X\": \"}\"\n  }\n}\n";
        assert_eq!(
            written(text),
            format!(
                "{{\n  \"note\": \"a }} \\\" {{ \\\\\",\n  \"env\": {{\n    \"X\": \"}}\",\n    \"{PLUGIN_DIRS}\": \"{DIR}\"\n  }}\n}}\n"
            )
        );
    }

    #[test]
    fn should_append_after_a_colon_when_another_directory_is_already_set() {
        let text = format!("{{\"env\": {{\"{PLUGIN_DIRS}\": \"/elsewhere/plugin\"}}}}");
        assert_eq!(
            written(&text),
            format!("{{\"env\": {{\"{PLUGIN_DIRS}\": \"/elsewhere/plugin{SEPARATOR}{DIR}\"}}}}")
        );
    }

    #[test]
    fn should_not_double_the_colon_when_the_value_ends_with_one() {
        let s = SEPARATOR;
        let text = format!("{{\"env\": {{\"{PLUGIN_DIRS}\": \" /a{s}/b{s} \"}}}}");
        assert_eq!(
            written(&text),
            format!("{{\"env\": {{\"{PLUGIN_DIRS}\": \"/a{s}/b{s}{DIR}\"}}}}")
        );
    }

    #[test]
    fn should_replace_the_value_when_it_names_no_directory() {
        let text = format!("{{\"env\": {{\"{PLUGIN_DIRS}\": \" {SEPARATOR} \"}}}}");
        assert_eq!(
            written(&text),
            format!("{{\"env\": {{\"{PLUGIN_DIRS}\": \"{DIR}\"}}}}")
        );
    }

    #[test]
    fn should_edit_the_key_as_spelled_when_its_case_differs() {
        let text = "{\"env\": {\"claude_code_plugin_dirs\": \"/a\"}}";
        assert_eq!(
            written(text),
            format!("{{\"env\": {{\"claude_code_plugin_dirs\": \"/a{SEPARATOR}{DIR}\"}}}}")
        );
    }

    #[test]
    fn should_count_as_registered_when_the_path_is_one_of_several_or_has_a_trailing_slash() {
        for value in [
            DIR.to_owned(),
            format!("{DIR}/"),
            format!("/a{SEPARATOR} {DIR} {SEPARATOR}/b"),
        ] {
            let text = format!("{{\"env\": {{\"{PLUGIN_DIRS}\": \"{value}\"}}}}");
            assert_eq!(plan(&text, DIR, None), Ok(Plan::Registered), "{value}");
        }
    }

    #[test]
    fn should_count_as_registered_when_the_path_is_written_with_a_tilde() {
        let text = format!("{{\"env\": {{\"{PLUGIN_DIRS}\": \"~/plugin\"}}}}");
        assert_eq!(
            plan(
                &text,
                "/home/someone/plugin",
                Some(Path::new("/home/someone"))
            ),
            Ok(Plan::Registered)
        );
    }

    #[test]
    fn should_refuse_when_the_settings_cannot_hold_the_key() {
        let problems = [
            ("{", "not valid JSON"),
            ("{\"a\": 1,}", "not valid JSON"),
            ("// note\n{}", "not valid JSON"),
            ("[]", "not an object"),
            ("\"text\"", "not an object"),
            ("null", "not an object"),
            ("{\"env\": \"A=1\"}", "\"env\" entry that is not an object"),
            (
                "{\"env\": [\"A=1\"]}",
                "\"env\" entry that is not an object",
            ),
            ("{\"env\": null}", "\"env\" entry that is not an object"),
            (
                "{\"env\": {\"CLAUDE_CODE_PLUGIN_DIRS\": [\"/a\"]}}",
                "entry that is not text",
            ),
        ];
        for (text, expected) in problems {
            let problem = plan(text, DIR, None).unwrap_err();
            assert!(problem.contains(expected), "{text}: {problem}");
        }
    }

    #[test]
    fn should_edit_the_last_env_when_the_settings_repeat_the_key() {
        let text = "{\"env\": {\"A\": \"1\"}, \"env\": {\"B\": \"2\"}}";
        assert_eq!(
            written(text),
            format!(
                "{{\"env\": {{\"A\": \"1\"}}, \"env\": {{\"B\": \"2\", \"{PLUGIN_DIRS}\": \"{DIR}\"}}}}"
            )
        );
    }

    #[test]
    fn should_escape_the_path_when_it_holds_quotes_or_backslashes() {
        let directory = "/data/we \"said\" \\ é/claude-code";
        let Ok(Plan::Write(text)) = plan("{}", directory, None) else {
            panic!("expected an edit");
        };
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["env"][PLUGIN_DIRS], directory);
        assert!(text.contains('é'), "{text}");
    }

    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("limpid-setup-unit-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn names_in(directory: &Path) -> Vec<OsString> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn should_change_nothing_when_the_settings_differ_from_what_was_read() {
        let directory = scratch("changed");
        let settings = directory.join("settings.json");
        // Another program wrote the file after limpid read "{}".
        fs::write(&settings, "{\"model\": \"sonnet\"}\n").unwrap();
        let problem = write_settings(&settings, Some("{}\n"), "{\"env\": {}}\n").unwrap_err();
        assert_eq!(problem, CHANGED_MEANWHILE);
        assert_eq!(
            fs::read_to_string(&settings).unwrap(),
            "{\"model\": \"sonnet\"}\n"
        );
        assert_eq!(
            names_in(&directory),
            ["settings.json"],
            "no backup, no temporary file"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn should_keep_an_earlier_backup_when_the_settings_differ_from_what_was_read() {
        let directory = scratch("changed-backup");
        let settings = directory.join("settings.json");
        fs::write(&settings, "{\"model\": \"sonnet\"}\n").unwrap();
        fs::write(backup_path(&settings), "first").unwrap();
        write_settings(&settings, Some("{}\n"), "{\"env\": {}}\n").unwrap_err();
        assert_eq!(fs::read_to_string(backup_path(&settings)).unwrap(), "first");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn should_change_nothing_when_settings_appear_where_none_were_read() {
        let directory = scratch("appeared");
        let settings = directory.join("settings.json");
        fs::write(&settings, "{\"model\": \"opus\"}\n").unwrap();
        let problem = write_settings(&settings, None, "{\"env\": {}}\n").unwrap_err();
        assert_eq!(problem, CHANGED_MEANWHILE);
        assert_eq!(
            fs::read_to_string(&settings).unwrap(),
            "{\"model\": \"opus\"}\n"
        );
        assert_eq!(names_in(&directory), ["settings.json"]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn should_write_the_settings_and_a_backup_when_they_are_what_was_read() {
        let directory = scratch("unchanged");
        let settings = directory.join("settings.json");
        fs::write(&settings, "{}\n").unwrap();
        let backup = write_settings(&settings, Some("{}\n"), "{\"env\": {}}\n").unwrap();
        assert_eq!(backup, Some(backup_path(&settings)));
        assert_eq!(fs::read_to_string(&settings).unwrap(), "{\"env\": {}}\n");
        assert_eq!(fs::read_to_string(backup_path(&settings)).unwrap(), "{}\n");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn should_embed_every_file_the_plugin_manifest_and_hooks_name() {
        let names: Vec<&str> = PLUGIN_FILES.iter().map(|(name, _)| *name).collect();
        assert!(names.contains(&".claude-plugin/plugin.json"));
        let manifest: Value = serde_json::from_str(PLUGIN_FILES[0].1).unwrap();
        assert_eq!(manifest["name"], PLUGIN_NAME);
        let hooks: Value = serde_json::from_str(PLUGIN_FILES[1].1).unwrap();
        for module in hooks["modules"].as_array().unwrap() {
            let module = module.as_str().unwrap().trim_start_matches("./");
            assert!(
                names.contains(&format!("hooks/{module}").as_str()),
                "{module}"
            );
        }
    }
}
