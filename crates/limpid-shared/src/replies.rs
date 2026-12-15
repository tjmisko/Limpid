//! The feedback on a page: what it holds, the sidecar an agent page keeps it
//! in, and the message an agent reads. `limpid-core` adds what needs the
//! parser (feedback inside a Markdown file) and sending.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

mod edits;
pub use edits::BlockEdit;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentReplies {
    pub replies: BTreeMap<String, String>,
    pub comments: BTreeMap<String, Comment>,
    /// Source replacements in save order, distinct from comments about text.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<BlockEdit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Comment {
    pub text: String,
    pub quote: String,
    pub start_line: usize,
    pub end_line: usize,
}

pub fn compose_message(title: &str, agent: &str, context: &str, replies: &AgentReplies) -> String {
    let mut lines = vec![format!("re: {title} ({agent}, {context})")];
    let mut answers = replies.replies.iter().collect::<Vec<_>>();
    answers.sort_by_key(|(field, _)| {
        field
            .strip_prefix('q')
            .and_then(|number| number.parse::<usize>().ok())
            .unwrap_or(usize::MAX)
    });
    for (field, text) in answers {
        if !text.trim().is_empty() {
            lines.push(format!("{field}: {}", text.trim()));
        }
    }
    let mut comments = replies.comments.iter().collect::<Vec<_>>();
    comments.sort_by_key(|(key, _)| comment_position(key));
    for (key, comment) in comments {
        if comment.text.trim().is_empty() {
            continue;
        }
        let quoted = truncate_words(&comment.quote, 100).replace('"', "\\\"");
        let text = comment
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let location = match comment_turn(key) {
            Some(turn) => format!("{turn}, L{}-{}", comment.start_line, comment.end_line),
            None => format!("L{}-{}", comment.start_line, comment.end_line),
        };
        lines.push(format!(
            "\"{quoted}\" ({location}): user commented: \"{}\"",
            text.replace('"', "\\\"")
        ));
    }
    let edits: Vec<_> = replies
        .edits
        .iter()
        .filter(|edit| edit.before != edit.after)
        .collect();
    if !edits.is_empty() {
        lines
            .push("\nUser edits (already saved in the viewer's copy; diffs in save order):".into());
        for (index, edit) in edits.into_iter().enumerate() {
            let diff = edit.unified_diff();
            let longest = diff.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(3.max(longest + 1));
            lines.push(format!(
                "\nEdit {} (original L{}-{}):\n{fence}diff\n{diff}{fence}",
                index + 1,
                edit.start_line,
                edit.end_line
            ));
        }
    }
    lines.join("\n")
}

fn comment_turn(key: &str) -> Option<String> {
    let (turn, _) = key.split_once(':')?;
    let number = turn.strip_prefix("turn-")?;
    Some(format!("turn {number}"))
}

fn truncate_words(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut result = String::new();
    for word in text.split_whitespace() {
        let next = if result.is_empty() {
            word.chars().count()
        } else {
            result.chars().count() + 1 + word.chars().count()
        };
        if next > limit {
            break;
        }
        if !result.is_empty() {
            result.push(' ');
        }
        result.push_str(word);
    }
    if result.is_empty() {
        return text.chars().take(limit).collect::<String>() + "…";
    }
    result.push('…');
    result
}

fn comment_position(key: &str) -> (usize, usize) {
    let (turn_order, range) = if let Some((turn, range)) = key.split_once(':') {
        let turn_order = turn
            .strip_prefix("turn-")
            .and_then(|number| number.parse::<usize>().ok())
            .map(|number| usize::MAX - number)
            .unwrap_or(usize::MAX);
        (turn_order, range)
    } else {
        (0, key)
    };
    let start = range
        .split_once('-')
        .and_then(|(start, _)| start.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    (turn_order, start)
}

impl AgentReplies {
    pub fn has_feedback(&self) -> bool {
        self.replies.values().any(|text| !text.trim().is_empty())
            || self
                .comments
                .values()
                .any(|comment| !comment.text.trim().is_empty())
            || self.edits.iter().any(|edit| edit.before != edit.after)
    }

    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(Box::new(error)),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        write_atomic(path, &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

/// Where an agent page keeps its replies: `<page>.replies.json` next to it.
pub fn sidecar_path(page: &Path) -> PathBuf {
    page.with_extension("replies.json")
}

/// The annotations in a page's sidecar; none when it has no sidecar.
pub fn read_annotations_file(page: &Path) -> Result<AgentReplies, Box<dyn std::error::Error>> {
    AgentReplies::load(&sidecar_path(page))
}

pub fn write_annotations_file(
    page: &Path,
    replies: &AgentReplies,
) -> Result<(), Box<dyn std::error::Error>> {
    replies.save(&sidecar_path(page))
}

pub fn source_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub fn valid_question_id(field: &str) -> bool {
    field
        .strip_prefix('q')
        .and_then(|digits| digits.parse::<usize>().ok().map(|number| (digits, number)))
        .is_some_and(|(digits, number)| number > 0 && number.to_string() == digits)
}

/// Replace `path` atomically with `bytes`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("destination has no parent"))?;
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("destination has no filename"))?
        .to_string_lossy();
    for attempt in 0..100u32 {
        let temp = parent.join(format!(
            ".{name}.limpid-{}-{attempt}.tmp",
            std::process::id()
        ));
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        if let Ok(metadata) = fs::metadata(path)
            && let Err(error) = file.set_permissions(metadata.permissions())
        {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        let result = file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temp, path));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        return result;
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not reserve temporary file",
    ))
}

/// The page feedback is about: all that saving and sending it needs, however
/// the page came to be shown. A [`crate::transport`] frame that opens a
/// window converts into one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackPage {
    pub path: PathBuf,
    /// The file that replies and comments are written into. Without one they
    /// go to the sidecar beside `path`.
    pub source: Option<PathBuf>,
    /// The hash of `source` when it was read; a save refuses a file that has
    /// changed since.
    pub source_hash: Option<String>,
}

impl FeedbackPage {
    /// A page that keeps its feedback in the sidecar beside it.
    pub fn with_sidecar(path: PathBuf) -> Self {
        Self {
            path,
            source: None,
            source_hash: None,
        }
    }
}

pub fn page_meta(request: &FeedbackPage) -> Result<serde_json::Value, Box<dyn Error>> {
    let mut path = request.path.clone();
    path.set_extension("meta.json");
    match fs::read(&path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Value::Null),
        Err(error) => Err(error.into()),
    }
}

/// The message for `replies` with the page's agent and turn named in its
/// first line. An agent page's message leads with a link to the page that
/// names the response by its position in the session, so it still points at
/// the right response after later turns or a `/clear`.
pub fn compose_for_page(
    request: &FeedbackPage,
    title: &str,
    replies: &AgentReplies,
) -> Result<String, Box<dyn Error>> {
    let meta = page_meta(request)?;
    let agent = meta
        .get("agent")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("file");
    if agent == "file" {
        return Ok(compose_message(title, agent, "file", replies));
    }
    let spec = meta
        .get("turn_spec")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("0");
    let context = format!("turn {}", if spec.is_empty() { "0" } else { spec });
    Ok(format!(
        "{}\n{}",
        crate::page_meta::response_link(&meta, &request.path),
        compose_message(title, agent, &context, replies)
    ))
}

pub fn wake_message(page: &Path, message: &str) -> String {
    format!(
        "{message}\n\nThis feedback is complete; only run `limpid-core feedback {}` if something is unclear.",
        page.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_replies_round_trip() {
        let path = std::env::temp_dir().join(format!("limpid-replies-{}.json", std::process::id()));
        let mut replies = AgentReplies::default();
        replies.replies.insert("q1".into(), "SQLite".into());
        replies.comments.insert(
            "12-34".into(),
            Comment {
                text: "Fix this".into(),
                quote: "Use the existing pool".into(),
                start_line: 42,
                end_line: 48,
            },
        );
        replies.save(&path).unwrap();
        assert_eq!(AgentReplies::load(&path).unwrap(), replies);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn embedded_annotations_round_trip() {
        let mut replies = AgentReplies::default();
        replies.replies.insert("q1".into(), "SQLite".into());
        replies.comments.insert(
            "turn-0:12-34".into(),
            Comment {
                text: "Fix <this> & that".into(),
                quote: "Use the existing pool".into(),
                start_line: 42,
                end_line: 48,
            },
        );
        let directory = scratch_dir("round-trip");
        let page = directory.join("claude-1.md");
        write_annotations_file(&page, &replies).unwrap();
        assert_eq!(read_annotations_file(&page).unwrap(), replies);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn composes_answered_fields_and_comments_in_source_order() {
        let mut replies = AgentReplies::default();
        replies.replies.insert("q10".into(), "later".into());
        replies.replies.insert("q2".into(), "no".into());
        replies.replies.insert("q1".into(), "SQLite".into());
        replies.comments.insert(
            "42-48".into(),
            Comment {
                text: "this leaks".into(),
                quote: "Use the existing pool".into(),
                start_line: 42,
                end_line: 48,
            },
        );
        assert_eq!(
            compose_message("Plan", "claude", "turn 0", &replies),
            "re: Plan (claude, turn 0)\nq1: SQLite\nq2: no\nq10: later\n\"Use the existing pool\" (L42-48): user commented: \"this leaks\""
        );
    }

    #[test]
    fn composes_agent_comments_in_displayed_turn_order() {
        let mut replies = AgentReplies::default();
        for (key, text) in [
            ("turn-0:50-60", "newer late"),
            ("turn-1:40-50", "older late"),
            ("turn-0:10-20", "newer early"),
            ("turn-1:5-10", "older early"),
        ] {
            replies.comments.insert(
                key.into(),
                Comment {
                    text: text.into(),
                    quote: text.into(),
                    start_line: 1,
                    end_line: 1,
                },
            );
        }
        let message = compose_message("Plan", "codex", "turns 0–1", &replies);
        let comments = message
            .lines()
            .filter(|line| line.starts_with('"'))
            .collect::<Vec<_>>();
        assert_eq!(
            comments,
            [
                "\"older early\" (turn 1, L1-1): user commented: \"older early\"",
                "\"older late\" (turn 1, L1-1): user commented: \"older late\"",
                "\"newer early\" (turn 0, L1-1): user commented: \"newer early\"",
                "\"newer late\" (turn 0, L1-1): user commented: \"newer late\"",
            ]
        );
    }

    fn compose_handoff(page: &Path) -> FeedbackPage {
        FeedbackPage {
            path: page.to_path_buf(),
            source: None,
            source_hash: None,
        }
    }

    fn one_reply() -> AgentReplies {
        let mut replies = AgentReplies::default();
        replies.replies.insert("q1".into(), "SQLite".into());
        replies
    }

    #[test]
    fn should_lead_the_composed_message_with_a_file_link_naming_the_ordinal_and_excerpt() {
        let directory = scratch_dir("compose-link");
        let page = directory.join("claude-ab12 copy.md");
        fs::write(&page, "# Answer\n").unwrap();
        fs::write(
            page.with_extension("meta.json"),
            r#"{"agent":"claude","turn_spec":"3","turn_ordinal":12,
                "turn_excerpt":"First line of it…","session_id":"s"}"#,
        )
        .unwrap();
        let message = compose_for_page(&compose_handoff(&page), "Plan", &one_reply()).unwrap();
        let url = crate::page_meta::file_url(&page);
        assert!(url.contains("claude-ab12%20copy.md"), "{url}");
        assert_eq!(
            message,
            format!(
                "[turn 3 · response #12 · \"First line of it…\"]({url})\nre: Plan (claude, turn 3)\nq1: SQLite"
            )
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn should_label_the_link_turn_n_when_the_meta_lacks_turn_ordinal() {
        let directory = scratch_dir("compose-old-meta");
        let page = directory.join("claude-old.md");
        fs::write(&page, "# Answer\n").unwrap();
        fs::write(
            page.with_extension("meta.json"),
            r#"{"agent":"claude","session_id":"s","turn_spec":"2","source":null}"#,
        )
        .unwrap();
        let message = compose_for_page(&compose_handoff(&page), "Plan", &one_reply()).unwrap();
        let first = message.lines().next().unwrap();
        assert_eq!(
            first,
            format!("[turn 2]({})", crate::page_meta::file_url(&page))
        );
        assert_eq!(message.lines().nth(1), Some("re: Plan (claude, turn 2)"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn truncates_quotes_on_word_boundaries() {
        assert_eq!(truncate_words("one two three", 100), "one two three");
        assert_eq!(truncate_words("aaaa bbbb cccc dddd", 10), "aaaa bbbb…");
        assert_eq!(truncate_words("supercalifragilistic", 5), "super…");
    }

    #[test]
    fn wake_message_appends_the_pull_command() {
        assert_eq!(
            wake_message(Path::new("/tmp/page.md"), "q1: yes"),
            "q1: yes\n\nThis feedback is complete; only run `limpid-core feedback /tmp/page.md` if something is unclear."
        );
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "limpid-replies-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn should_keep_replies_in_a_sidecar_when_the_page_has_no_source() {
        let directory = scratch_dir("sidecar");
        let page = directory.join("agent.md");
        fs::write(&page, "## Questions\n\n1. Pick?\n").unwrap();
        let mut replies = AgentReplies::default();
        replies.replies.insert("q1".into(), "SQLite".into());
        write_annotations_file(&page, &replies).unwrap();
        assert_eq!(
            fs::read_to_string(&page).unwrap(),
            "## Questions\n\n1. Pick?\n",
            "the page itself must not be touched"
        );
        assert!(directory.join("agent.replies.json").exists());
        assert_eq!(read_annotations_file(&page).unwrap(), replies);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn should_read_empty_replies_when_the_sidecar_does_not_exist() {
        let directory = scratch_dir("nosidecar");
        let page = directory.join("fresh.md");
        assert_eq!(
            read_annotations_file(&page).unwrap(),
            AgentReplies::default()
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
