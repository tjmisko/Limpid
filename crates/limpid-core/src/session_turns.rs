//! Lists every response in the agent session that a page came from. The viewer
//! shows this list when you press `?`.
//!
//! The page's `.meta.json` file names the agent and the session. We use them to
//! find the session's transcript, and read it again each time so that the list
//! includes responses newer than the page. If the transcript is gone, we use the
//! index that the last `/read ?` saved.

use crate::{
    agent_page::PageMeta,
    claude,
    codex::{self, Turn},
    opencode,
    page_meta::{find_claude_transcript, is_agent_page, transcript_context, turn_excerpt},
    paths::Paths,
    pi,
    spec::{self, TurnSpec},
    turn_index::{IndexedTurn, TurnIndex, index_path, index_turns, utc_timestamp},
};
use serde_json::Value;
use std::{
    fmt,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTurns {
    pub index: TurnIndex,
    /// The row of the response on the page. If the page shows several responses,
    /// this is the newest of them.
    pub shown: Option<usize>,
    /// Whether the page shows exactly one response.
    pub single: bool,
}

/// Why we cannot list responses for a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoTurns {
    /// The page is a file, standard input or command output.
    NotAResponse,
    /// The page came from another machine over the SSH bridge.
    OtherMachine,
    /// We found neither a transcript nor a saved index that we can read.
    NoSession,
    /// We found the session, but it has no responses.
    Empty,
}

impl fmt::Display for NoTurns {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotAResponse => "Not an agent response",
            Self::OtherMachine => "This response's session is on another machine",
            Self::NoSession => "This response's session was not found",
            Self::Empty => "This session has no responses",
        })
    }
}

/// List the responses in the session that `page` came from, newest first. This
/// reads the whole transcript, so do not call it on the UI thread.
pub fn for_page(page: &Path, paths: &Paths) -> Result<SessionTurns, NoTurns> {
    if !is_agent_page(page) {
        return Err(NoTurns::NotAResponse);
    }
    let meta: Value = std::fs::read(page.with_extension("meta.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(NoTurns::NoSession)?;
    if !meta["remote"].is_null() {
        return Err(NoTurns::OtherMachine);
    }
    if meta["agent"] == "file" {
        return Err(NoTurns::NotAResponse);
    }
    let meta: PageMeta = serde_json::from_value(meta).map_err(|_| NoTurns::NoSession)?;
    let index = find_index(&meta, paths)?;
    let markdown = std::fs::read(page).unwrap_or_default();
    let shown = row_of(&index, &meta, &String::from_utf8_lossy(&markdown));
    Ok(SessionTurns {
        index,
        shown,
        single: is_single(&meta),
    })
}

fn find_index(meta: &PageMeta, paths: &Paths) -> Result<TurnIndex, NoTurns> {
    let mut found = false;
    for read in [live_index, written_index] {
        let Some(index) = read(meta, paths) else {
            continue;
        };
        if !index.turns.is_empty() {
            return Ok(index);
        }
        found = true;
    }
    Err(if found {
        NoTurns::Empty
    } else {
        NoTurns::NoSession
    })
}

/// Build the index from the session's transcript.
fn live_index(meta: &PageMeta, paths: &Paths) -> Option<TurnIndex> {
    let transcript = find_transcript(meta, paths.home.as_deref())?;
    // The agent may still be writing the last line, so the file can end partway
    // through a character.
    let bytes = std::fs::read(&transcript).ok()?;
    let (turns, model) = parse(&meta.agent, &String::from_utf8_lossy(&bytes))?;
    Some(TurnIndex {
        agent: meta.agent.clone(),
        session_id: meta.session_id.clone(),
        model,
        feedback_sock: meta.feedback_sock.clone(),
        cwd: meta
            .cwd
            .clone()
            .or_else(|| transcript_context(&transcript).0),
        source: Some(transcript),
        created_at: utc_timestamp(SystemTime::now()),
        turns: index_turns(&turns),
    })
}

/// Load the index that the last `/read ?` saved for this session.
fn written_index(meta: &PageMeta, paths: &Paths) -> Option<TurnIndex> {
    let session = meta.session_id.as_deref().filter(|id| !id.is_empty())?;
    let path = index_path(&paths.cache_dir()?, &meta.agent, Some(session));
    TurnIndex::load(&path).ok()
}

/// Find the transcript the page was written from. If that file is gone, look for
/// the session's transcript in the agent's own directory.
fn find_transcript(meta: &PageMeta, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(source) = meta.source.as_ref().filter(|source| source.is_file()) {
        return Some(source.clone());
    }
    let session = meta.session_id.as_deref()?;
    match meta.agent.as_str() {
        "claude" => find_claude_transcript(home?, session),
        "pi" => find_pi_transcript(home?, session),
        _ => None,
    }
}

/// Look for `~/.pi/agent/sessions/<directory>/<time>_<session>.jsonl`.
fn find_pi_transcript(home: &Path, session: &str) -> Option<PathBuf> {
    if session.is_empty() {
        return None;
    }
    let suffix = format!("_{session}.jsonl");
    std::fs::read_dir(home.join(".pi/agent/sessions"))
        .ok()?
        .flatten()
        .filter_map(|directory| std::fs::read_dir(directory.path()).ok())
        .flat_map(|files| files.flatten())
        .find(|file| file.file_name().to_string_lossy().ends_with(&suffix))
        .map(|file| file.path())
}

fn parse(agent: &str, transcript: &str) -> Option<(Vec<Turn>, Option<String>)> {
    let (turns, model) = match agent {
        "claude" => {
            let (turns, _, model) = claude::parse_transcript(transcript);
            (turns, model)
        }
        "pi" => {
            let (turns, _, model) = pi::parse_session(transcript);
            (turns, model)
        }
        "codex" => {
            let parsed = codex::parse_rollout(transcript);
            (parsed.turns, parsed.model)
        }
        "opencode" => {
            let (turns, _, model) = opencode::parse_export(transcript).ok()?;
            (turns, model)
        }
        _ => return None,
    };
    Some((turns, model))
}

fn is_single(meta: &PageMeta) -> bool {
    matches!(spec::parse(&meta.turn_spec), Ok(TurnSpec::Single(_)))
}

/// Find the row of the response that the page shows.
///
/// The page's turn number counts back from the newest response, so it is wrong
/// once another response arrives. We match a single response by its text instead.
/// If the page shows several responses, or its text was edited, we match the
/// newest response by its time, or by its position and first line.
fn row_of(index: &TurnIndex, meta: &PageMeta, markdown: &str) -> Option<usize> {
    let same_time = |turn: &IndexedTurn| meta.turn_at.is_some() && turn.at == meta.turn_at;
    let ordinal = meta
        .turn_ordinal
        .or_else(|| meta.turn_ordinals.as_ref()?.last().copied());
    let same_place = |turn: &IndexedTurn| ordinal == Some(turn.ordinal);
    if is_single(meta) {
        let rows: Vec<usize> = (0..index.turns.len())
            .filter(|&row| index.turns[row].response.trim() == markdown.trim())
            .collect();
        // Short responses such as "Done." can appear more than once.
        let row = rows
            .iter()
            .find(|&&row| same_time(&index.turns[row]))
            .or_else(|| rows.iter().find(|&&row| same_place(&index.turns[row])))
            .or(rows.first());
        if let Some(row) = row {
            return Some(*row);
        }
    }
    index.turns.iter().position(same_time).or_else(|| {
        index
            .turns
            .iter()
            .position(|turn| same_place(turn) && turn_excerpt(&turn.response) == meta.turn_excerpt)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_page::{PageSession, write_page};
    use serde_json::json;
    use std::fs;

    const SESSION: &str = "aaaa-1111";

    struct World {
        dir: PathBuf,
        paths: Paths,
    }

    impl World {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "limpid-session-turns-{name}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let paths = Paths {
                home: Some(dir.join("home")),
                cache: Some(dir.join("cache")),
                ..Paths::default()
            };
            Self { dir, paths }
        }

        /// Write a page for `spec` of `turns`, as `limpid-core AGENT` does.
        fn page(
            &self,
            agent: &str,
            turns: &[Turn],
            spec: &str,
            source: Option<PathBuf>,
        ) -> PathBuf {
            let session = PageSession {
                agent,
                session_id: Some(SESSION.into()),
                source,
                feedback_sock: Some("/run/a.sock".into()),
                cwd: Some("/work/limpid".into()),
            };
            write_page(turns, spec, session, &self.paths).unwrap()
        }

        fn write(&self, path: &str, text: &str) -> PathBuf {
            let path = self.dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn claude_transcript(&self, turns: &[Turn]) -> PathBuf {
            self.write(
                &format!("home/.claude/projects/-work/{SESSION}.jsonl"),
                &claude_lines(turns),
            )
        }

        fn index(&self, turns: &[Turn]) -> PathBuf {
            TurnIndex {
                agent: "claude".into(),
                session_id: Some(SESSION.into()),
                model: None,
                feedback_sock: None,
                cwd: None,
                source: None,
                created_at: "2026-12-30T00:00:00Z".into(),
                turns: index_turns(turns),
            }
            .write(&self.paths)
            .unwrap()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn turn(response: &str) -> Turn {
        Turn {
            prompt: format!("ask for {response}"),
            response: response.into(),
            at: None,
        }
    }

    fn claude_lines(turns: &[Turn]) -> String {
        let mut lines = String::new();
        for (at, turn) in turns.iter().enumerate() {
            let time = format!("2026-12-30T10:{at:02}:00.000Z");
            for (role, text) in [("user", &turn.prompt), ("assistant", &turn.response)] {
                let record = json!({
                    "type": role, "timestamp": time, "sessionId": SESSION,
                    "message": {"content": text},
                });
                lines.push_str(&format!("{record}\n"));
            }
        }
        lines
    }

    fn responses(found: &SessionTurns) -> Vec<&str> {
        let turns = found.index.turns.iter();
        turns.map(|turn| turn.response.as_str()).collect()
    }

    #[test]
    fn should_list_later_responses_and_keep_the_shown_row_when_the_session_moved_on() {
        let world = World::new("later");
        let before = [turn("one"), turn("two")];
        let page = world.page("claude", &before, "0", None);
        world.claude_transcript(&[turn("one"), turn("two"), turn("three")]);
        let found = for_page(&page, &world.paths).unwrap();
        assert_eq!(responses(&found), ["three", "two", "one"]);
        assert_eq!(found.shown, Some(1));
        assert!(found.single);
        assert_eq!(found.index.feedback_sock.as_deref(), Some("/run/a.sock"));
        assert_eq!(found.index.cwd.as_deref(), Some("/work/limpid"));
    }

    #[test]
    fn should_prefer_the_transcript_when_the_written_index_is_stale() {
        let world = World::new("stale");
        let page = world.page("claude", &[turn("one")], "0", None);
        world.index(&[turn("one")]);
        world.claude_transcript(&[turn("one"), turn("two")]);
        let found = for_page(&page, &world.paths).unwrap();
        assert_eq!(responses(&found), ["two", "one"]);
    }

    #[test]
    fn should_use_the_written_index_when_the_transcript_is_gone() {
        let world = World::new("fallback");
        let page = world.page("claude", &[turn("one")], "0", None);
        world.index(&[turn("one"), turn("two")]);
        let found = for_page(&page, &world.paths).unwrap();
        assert_eq!(responses(&found), ["two", "one"]);
        assert_eq!(found.shown, Some(1));
    }

    #[test]
    fn should_say_the_session_is_not_found_when_the_index_is_missing_or_broken() {
        let world = World::new("broken");
        let page = world.page("claude", &[turn("one")], "0", None);
        assert_eq!(for_page(&page, &world.paths), Err(NoTurns::NoSession));
        let index = world.index(&[turn("one")]);
        fs::write(index, "{not json").unwrap();
        assert_eq!(for_page(&page, &world.paths), Err(NoTurns::NoSession));
    }

    #[test]
    fn should_say_so_when_the_index_or_transcript_has_no_responses() {
        let world = World::new("empty");
        let page = world.page("claude", &[turn("one")], "0", None);
        world.index(&[]);
        assert_eq!(for_page(&page, &world.paths), Err(NoTurns::Empty));
        world.claude_transcript(&[]);
        assert_eq!(for_page(&page, &world.paths), Err(NoTurns::Empty));
    }

    #[test]
    fn should_highlight_nothing_when_the_page_is_not_in_the_session() {
        let world = World::new("absent");
        let page = world.page("claude", &[turn("compacted away")], "0", None);
        world.claude_transcript(&[turn("one"), turn("two")]);
        let found = for_page(&page, &world.paths).unwrap();
        assert_eq!(found.shown, None);
        assert_eq!(found.index.turns.len(), 2);
    }

    #[test]
    fn should_still_know_the_response_when_the_page_text_was_edited() {
        let world = World::new("edited");
        let turns = [turn("one"), turn("two")];
        let page = world.page("claude", &turns, "1", None);
        fs::write(&page, "one, reworded").unwrap();
        world.claude_transcript(&[turn("one"), turn("two"), turn("three")]);
        assert_eq!(for_page(&page, &world.paths).unwrap().shown, Some(2));
    }

    #[test]
    fn should_tell_equal_responses_apart_by_position_when_the_page_has_one() {
        let world = World::new("repeat");
        let turns = [turn("Done."), turn("two"), turn("Done.")];
        world.claude_transcript(&turns);
        for (spec, row) in [("0", 0), ("2", 2)] {
            let page = world.page("claude", &turns, spec, None);
            let found = for_page(&page, &world.paths).unwrap();
            assert_eq!(found.shown, Some(row), "spec {spec}");
        }
    }

    #[test]
    fn should_mark_the_newest_response_when_the_page_shows_several() {
        let world = World::new("range");
        let turns = [turn("one"), turn("two"), turn("three")];
        let page = world.page("claude", &turns, "1..3", None);
        world.claude_transcript(&turns);
        let found = for_page(&page, &world.paths).unwrap();
        assert_eq!(found.shown, Some(1));
        assert!(!found.single);
    }

    #[test]
    fn should_read_the_rest_when_the_transcript_ends_inside_a_character() {
        let world = World::new("partial");
        let page = world.page("claude", &[turn("one")], "0", None);
        let transcript = world.claude_transcript(&[turn("one")]);
        let mut bytes = fs::read(&transcript).unwrap();
        bytes.extend(b"{\"type\":\"assistant\",\"message\":\"\xe2\x80");
        fs::write(&transcript, bytes).unwrap();
        let found = for_page(&page, &world.paths).unwrap();
        assert_eq!(responses(&found), ["one"]);
    }

    #[test]
    fn should_open_the_list_when_an_older_version_wrote_the_page() {
        let world = World::new("older");
        let page = world.write("cache/limpid/claude-1.md", "one");
        let meta = json!({"agent": "claude", "session_id": SESSION, "turn_spec": "0"});
        world.write("cache/limpid/claude-1.meta.json", &meta.to_string());
        world.claude_transcript(&[turn("one"), turn("two")]);
        let found = for_page(&page, &world.paths).unwrap();
        assert_eq!(found.shown, Some(1));
        // The metadata names no session.
        world.write("cache/limpid/claude-1.meta.json", r#"{"agent":"claude"}"#);
        assert_eq!(for_page(&page, &world.paths), Err(NoTurns::NoSession));
        world.write("cache/limpid/claude-1.meta.json", "{not json");
        assert_eq!(for_page(&page, &world.paths), Err(NoTurns::NoSession));
    }

    #[test]
    fn should_refuse_when_the_page_is_a_file_or_from_another_machine() {
        let world = World::new("refuse");
        let file = world.write("notes.md", "# Notes\n");
        assert_eq!(for_page(&file, &world.paths), Err(NoTurns::NotAResponse));
        let page = world.write("remote.md", "one");
        world.claude_transcript(&[turn("one")]);
        let meta = json!({
            "agent": "claude", "session_id": SESSION, "turn_spec": "0",
            "remote": {"route": "r"},
        });
        world.write("remote.meta.json", &meta.to_string());
        assert_eq!(for_page(&page, &world.paths), Err(NoTurns::OtherMachine));
    }

    #[test]
    fn should_find_the_session_file_when_the_page_is_from_pi() {
        let world = World::new("pi");
        let page = world.page("pi", &[turn("one")], "0", None);
        let lines = [
            json!({"type": "session", "id": SESSION}),
            json!({"type": "message", "id": "a", "parentId": null,
                "message": {"role": "user", "content": "first"}}),
            json!({"type": "message", "id": "b", "parentId": "a",
                "message": {"role": "assistant", "content": "one"}}),
            json!({"type": "message", "id": "c", "parentId": "b",
                "message": {"role": "user", "content": "second"}}),
            json!({"type": "message", "id": "d", "parentId": "c",
                "message": {"role": "assistant", "content": "two"}}),
        ]
        .map(|line| line.to_string())
        .join("\n");
        let name =
            format!("home/.pi/agent/sessions/--work--/2026-12-30T10-00-00-000Z_{SESSION}.jsonl");
        world.write(&name, &lines);
        let found = for_page(&page, &world.paths).unwrap();
        assert_eq!(responses(&found), ["two", "one"]);
        assert_eq!(found.shown, Some(1));
    }

    #[test]
    fn should_read_the_recorded_transcript_when_the_page_is_from_codex_or_opencode() {
        let world = World::new("recorded");
        let rollout = [
            json!({"type": "event_msg", "payload": {"type": "task_started"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "first"}]}}),
            json!({"type": "event_msg",
                "payload": {"type": "task_complete", "last_agent_message": "one"}}),
        ]
        .map(|line| line.to_string())
        .join("\n");
        let source = world.write("rollout.jsonl", &rollout);
        let page = world.page("codex", &[turn("one")], "0", Some(source));
        assert_eq!(for_page(&page, &world.paths).unwrap().shown, Some(0));

        let export = json!({"messages": [{"type": "assistant",
            "content": [{"type": "text", "text": "one"}]}]});
        let source = world.write("export.json", &export.to_string());
        let page = world.page("opencode", &[turn("one")], "0", Some(source.clone()));
        assert_eq!(for_page(&page, &world.paths).unwrap().shown, Some(0));
        // opencode pages usually come from a pipe, so they record no file.
        fs::remove_file(source).unwrap();
        assert_eq!(for_page(&page, &world.paths), Err(NoTurns::NoSession));
    }
}
