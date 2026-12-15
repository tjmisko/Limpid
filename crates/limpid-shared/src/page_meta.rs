//! What an agent page's `<stem>.meta.json` says: whether the page is one, the
//! project and branch it was written from, and the responses it shows. Pages
//! written before `cwd` was recorded are backfilled from the agent's own
//! transcript.

use serde_json::Value;
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};

/// How many transcript lines to scan for the session's working directory. It
/// sits in the first handful of records.
const TRANSCRIPT_SCAN_LINES: usize = 200;

/// Whether `path` is an agent page: an `X.md` with the `X.meta.json` Limpid
/// writes beside it. Feedback on an agent page goes to its sidecar; feedback
/// on any other Markdown file goes into that file, so a `.meta.json` some
/// other tool wrote must not count. One that cannot be read does count: the
/// sidecar is the place that never damages a file.
pub fn is_agent_page(path: &Path) -> bool {
    if path.extension().is_none_or(|extension| extension != "md") || !path.is_file() {
        return false;
    }
    let Ok(bytes) = std::fs::read(path.with_extension("meta.json")) else {
        return path.with_extension("meta.json").is_file();
    };
    serde_json::from_slice::<Value>(&bytes).map_or(true, |meta| meta["agent"].is_string())
}

/// The working directory of the agent session that wrote `page`: the meta
/// file's `cwd`, else the session transcript's. `None` for a plain file.
pub fn session_cwd(page: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let bytes = std::fs::read(page.with_extension("meta.json")).ok()?;
    let meta: Value = serde_json::from_slice(&bytes).ok()?;
    recorded_context(&meta, home).0.map(PathBuf::from)
}

/// The `cwd` and branch of the session behind a meta file: as recorded, else
/// read from the session transcript.
pub fn recorded_context(meta: &Value, home: Option<&Path>) -> (Option<String>, Option<String>) {
    let text = |key: &str| {
        meta[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let cwd = text("cwd");
    let branch = text("branch");
    if cwd.is_some() {
        return (cwd, branch);
    }
    let transcript = text("source")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| find_claude_transcript(home?, text("session_id")?.as_str()));
    let Some(transcript) = transcript else {
        return (None, branch);
    };
    let (found_cwd, found_branch) = transcript_context(&transcript);
    (found_cwd, branch.or(found_branch))
}

/// Collapse whitespace and drop the markdown that survives in a stored title.
pub fn clean_title(raw: &str) -> String {
    raw.replace(['`', '*'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Cut `text` to at most `max` characters, at a word boundary when one is near
/// the end, with an ellipsis. A single long word is cut hard.
pub fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max).collect();
    let boundary = head
        .char_indices()
        .rev()
        .find(|(_, character)| *character == ' ')
        .filter(|(at, _)| head[..*at].chars().count() >= max / 2);
    match boundary {
        Some((at, _)) => format!(
            "{}…",
            head[..at].trim_end_matches([',', ';', ':', '.', '-', '(', ' '])
        ),
        None => head,
    }
}

/// The project a working directory belongs to: the repository name, looking
/// through worktrees (`~/.worktrees/<repo>/<branch>` and `<repo>/.worktrees/<branch>`).
pub fn project_name(cwd: &Path, home: Option<&Path>) -> Option<String> {
    let parts: Vec<_> = cwd.components().collect();
    if let Some(at) = parts
        .iter()
        .position(|part| part.as_os_str() == ".worktrees")
    {
        let store = cwd.components().take(at).collect::<PathBuf>();
        let global = home.is_some_and(|home| store == home);
        let pick = if global {
            parts.get(at + 1)
        } else {
            at.checked_sub(1).and_then(|before| parts.get(before))
        };
        if let Some(name) = pick.and_then(|part| part.as_os_str().to_str()) {
            return Some(name.to_owned());
        }
    }
    if home.is_some_and(|home| cwd == home) {
        return Some("~".into());
    }
    cwd.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

/// The checked-out branch of the repository containing `dir`, read from
/// `.git/HEAD` without running git. `None` outside a repository or detached.
pub fn git_branch(dir: &Path) -> Option<String> {
    for ancestor in dir.ancestors() {
        let dot_git = ancestor.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else if dot_git.is_file() {
            let pointer = std::fs::read_to_string(&dot_git).ok()?;
            let target = pointer.trim().strip_prefix("gitdir:")?.trim();
            ancestor.join(target)
        } else {
            continue;
        };
        let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
        return head
            .trim()
            .strip_prefix("ref: refs/heads/")
            .map(str::to_owned);
    }
    None
}

/// `~/.claude/projects/*/<session>.jsonl`, for a session whose page predates
/// the recorded `cwd`.
pub fn find_claude_transcript(home: &Path, session: &str) -> Option<PathBuf> {
    // The id comes from a file on disk; keep it from naming a path.
    if session.is_empty()
        || !session
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return None;
    }
    let projects = home.join(".claude").join("projects");
    std::fs::read_dir(projects)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(format!("{session}.jsonl")))
        .find(|path| path.is_file())
}

/// The working directory and branch recorded in a transcript's first records:
/// Claude and Pi put `cwd` on a record, Codex under `payload`.
pub fn transcript_context(path: &Path) -> (Option<String>, Option<String>) {
    let Ok(file) = File::open(path) else {
        return (None, None);
    };
    for line in BufReader::new(file)
        .lines()
        .take(TRANSCRIPT_SCAN_LINES)
        .map_while(Result::ok)
    {
        if !line.contains("\"cwd\"") {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let cwd = record["cwd"]
            .as_str()
            .or_else(|| record.pointer("/payload/cwd").and_then(Value::as_str));
        let Some(cwd) = cwd else {
            continue;
        };
        let branch = record["gitBranch"]
            .as_str()
            .filter(|branch| !branch.is_empty())
            .map(str::to_owned);
        return (Some(cwd.to_owned()), branch);
    }
    (None, None)
}

/// Longest excerpt of a response kept in a page's meta.
const TURN_EXCERPT_CHARS: usize = 80;

/// Which response(s) of a session a page shows, independent of how many
/// responses came after it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResponseIdentity {
    /// Position from the start of the session, from 1, for a single-turn spec.
    pub ordinal: Option<usize>,
    /// Positions from the start of the session, ascending, for a range spec.
    pub ordinals: Vec<usize>,
    /// First non-empty line of the newest response shown, Markdown removed.
    pub excerpt: Option<String>,
}

/// Name the responses `spec` picks out of `turns` (oldest first) by their
/// position from the start of the session. Turns with an empty response are
/// skipped, as the page builder skips them. A spec that does not resolve
/// names nothing.
pub fn response_identity(turns: &[crate::turn::Turn], spec: &str) -> ResponseIdentity {
    let kept: Vec<_> = turns
        .iter()
        .filter(|turn| !turn.response.trim().is_empty())
        .collect();
    let Ok(parsed) = crate::spec::parse(spec) else {
        return ResponseIdentity::default();
    };
    let Ok(resolved) = crate::spec::resolve(&parsed, kept.len()) else {
        return ResponseIdentity::default();
    };
    let Some(newest) = resolved.indices.iter().min().copied() else {
        return ResponseIdentity::default();
    };
    let mut ordinals: Vec<usize> = resolved
        .indices
        .iter()
        .map(|relative| kept.len() - relative)
        .collect();
    ordinals.sort_unstable();
    let excerpt = turn_excerpt(&kept[kept.len() - 1 - newest].response);
    if matches!(parsed, crate::spec::TurnSpec::Single(_)) {
        return ResponseIdentity {
            ordinal: ordinals.first().copied(),
            ordinals: Vec::new(),
            excerpt,
        };
    }
    ResponseIdentity {
        ordinal: None,
        ordinals,
        excerpt,
    }
}

/// The first non-empty line of `response`, without heading, quote, list and
/// emphasis markers, at most 80 characters. `None` when no line has text.
pub fn turn_excerpt(response: &str) -> Option<String> {
    let line = response
        .lines()
        .map(strip_line_markers)
        .map(clean_title)
        .map(|line| line.trim_matches(['_', ' ']).to_owned())
        .find(|line| !line.is_empty())?;
    Some(shorten(&line, TURN_EXCERPT_CHARS))
}

/// Drop the block markers at the start of a Markdown line: headings, quotes,
/// bullets and ordered-list numbers.
fn strip_line_markers(line: &str) -> &str {
    let mut rest = line.trim();
    loop {
        let before = rest;
        rest = rest.trim_start_matches(['#', '>']).trim_start();
        for bullet in ["- ", "* ", "+ "] {
            if let Some(after) = rest.strip_prefix(bullet) {
                rest = after.trim_start();
            }
        }
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0
            && let Some(after) = rest[digits..]
                .strip_prefix(". ")
                .or_else(|| rest[digits..].strip_prefix(") "))
        {
            rest = after.trim_start();
        }
        if rest == before {
            return rest;
        }
    }
}

/// A `file://` URL for `path`, percent-encoding every byte outside the
/// unreserved set and `/`, so spaces and parentheses survive inside a
/// Markdown link target.
pub fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for byte in path.as_os_str().as_encoded_bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || b"-._~/".contains(byte);
        if unreserved {
            url.push(char::from(*byte));
            continue;
        }
        url.push_str(&format!("%{byte:02X}"));
    }
    url
}

/// The Markdown link that leads a feedback message: it names the response by
/// its turn spec, its position in the session and its first line, and points
/// at the page. Meta written before the position was recorded gives a label
/// of just `turn N`.
pub fn response_link(meta: &Value, page: &Path) -> String {
    let spec = meta["turn_spec"]
        .as_str()
        .filter(|spec| !spec.is_empty())
        .unwrap_or("0");
    let mut parts = vec![format!("turn {spec}")];
    let ordinals: Vec<u64> = meta["turn_ordinals"]
        .as_array()
        .map(|values| values.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    if let Some(ordinal) = meta["turn_ordinal"].as_u64() {
        parts.push(format!("response #{ordinal}"));
    } else if let [only] = ordinals[..] {
        parts.push(format!("response #{only}"));
    } else if let (Some(first), Some(last)) = (ordinals.iter().min(), ordinals.iter().max()) {
        parts.push(format!("responses #{first}–#{last}"));
    }
    if let Some(excerpt) = meta["turn_excerpt"]
        .as_str()
        .filter(|excerpt| !excerpt.is_empty())
    {
        parts.push(format!("\"{excerpt}\""));
    }
    let label = parts
        .join(" · ")
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    let absolute = std::path::absolute(page).unwrap_or_else(|_| page.to_path_buf());
    format!("[{label}]({})", file_url(&absolute))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("limpid-page-meta-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn should_name_the_repository_when_the_directory_is_a_global_worktree() {
        let home = Path::new("/home/me");
        assert_eq!(
            project_name(
                Path::new("/home/me/.worktrees/limpid/feat/picker"),
                Some(home)
            )
            .as_deref(),
            Some("limpid")
        );
    }

    #[test]
    fn should_name_the_repository_when_the_directory_is_a_project_local_worktree() {
        let home = Path::new("/home/me");
        assert_eq!(
            project_name(
                Path::new("/home/me/Projects/limpid/.worktrees/fix"),
                Some(home)
            )
            .as_deref(),
            Some("limpid")
        );
    }

    #[test]
    fn should_use_the_directory_name_when_it_is_an_ordinary_checkout() {
        assert_eq!(
            project_name(
                Path::new("/home/me/Projects/limpid"),
                Some(Path::new("/home/me"))
            )
            .as_deref(),
            Some("limpid")
        );
        assert_eq!(
            project_name(Path::new("/home/me"), Some(Path::new("/home/me"))).as_deref(),
            Some("~")
        );
    }

    #[test]
    fn should_cut_a_title_at_a_word_boundary_when_it_is_too_long() {
        assert_eq!(shorten("short", 20), "short");
        assert_eq!(
            shorten("Versioning hurts because a durable run outlives", 30),
            "Versioning hurts because a…"
        );
        assert_eq!(shorten(&"x".repeat(100), 10), "x".repeat(10));
    }

    #[test]
    fn should_strip_markdown_and_extra_whitespace_when_cleaning_a_title() {
        assert_eq!(
            clean_title("Fixed on `fix/x`  **now**\n"),
            "Fixed on fix/x now"
        );
    }

    #[test]
    fn should_read_the_branch_from_head_when_the_directory_is_a_repository() {
        let dir = scratch("branch");
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join(".git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        fs::create_dir_all(dir.join("src/deep")).unwrap();
        assert_eq!(git_branch(&dir.join("src/deep")).as_deref(), Some("feat/x"));
        fs::write(dir.join(".git/HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(git_branch(&dir), None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_follow_the_gitdir_pointer_when_the_directory_is_a_linked_worktree() {
        let dir = scratch("worktree");
        fs::create_dir_all(dir.join("admin")).unwrap();
        fs::write(dir.join("admin/HEAD"), "ref: refs/heads/wt\n").unwrap();
        fs::create_dir_all(dir.join("checkout")).unwrap();
        fs::write(
            dir.join("checkout/.git"),
            format!("gitdir: {}\n", dir.join("admin").display()),
        )
        .unwrap();
        assert_eq!(git_branch(&dir.join("checkout")).as_deref(), Some("wt"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_refuse_a_session_id_that_names_a_path() {
        let home = scratch("traversal");
        assert_eq!(find_claude_transcript(&home, "../../etc/passwd"), None);
        assert_eq!(find_claude_transcript(&home, ""), None);
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn should_read_a_codex_cwd_from_the_session_meta_payload() {
        let dir = scratch("codex");
        let rollout = dir.join("rollout.jsonl");
        fs::write(
            &rollout,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"x\",\"cwd\":\"/work/app\"}}\n",
        )
        .unwrap();
        assert_eq!(
            transcript_context(&rollout),
            (Some("/work/app".into()), None)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_read_session_cwd_when_meta_records_it() {
        let dir = scratch("cwd-recorded");
        fs::write(
            dir.join("claude-1.meta.json"),
            r#"{"cwd":"/work/app","session_id":"s"}"#,
        )
        .unwrap();
        assert_eq!(
            session_cwd(&dir.join("claude-1.md"), None),
            Some(PathBuf::from("/work/app"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_read_session_cwd_from_transcript_when_meta_has_no_cwd_or_title() {
        let home = scratch("cwd-transcript");
        let projects = home.join(".claude/projects/-p");
        fs::create_dir_all(&projects).unwrap();
        fs::write(
            projects.join("abc-1.jsonl"),
            "{\"type\":\"user\",\"cwd\":\"/work/limpid\"}\n",
        )
        .unwrap();
        fs::write(home.join("claude-1.meta.json"), r#"{"session_id":"abc-1"}"#).unwrap();
        assert_eq!(
            session_cwd(&home.join("claude-1.md"), Some(&home)),
            Some(PathBuf::from("/work/limpid"))
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn should_return_no_session_cwd_when_meta_is_missing_or_unparseable() {
        let dir = scratch("cwd-none");
        assert_eq!(session_cwd(&dir.join("plain.md"), None), None);
        fs::write(dir.join("bad.meta.json"), "{nope").unwrap();
        assert_eq!(session_cwd(&dir.join("bad.md"), None), None);
        fs::write(dir.join("empty.meta.json"), "{}").unwrap();
        assert_eq!(session_cwd(&dir.join("empty.md"), None), None);
        let _ = fs::remove_dir_all(dir);
    }

    fn turns(responses: &[&str]) -> Vec<crate::turn::Turn> {
        responses
            .iter()
            .map(|response| crate::turn::Turn {
                prompt: "p".into(),
                response: (*response).into(),
                at: None,
            })
            .collect()
    }

    #[test]
    fn should_count_the_ordinal_from_the_session_start_when_the_spec_is_relative() {
        let session = turns(&["one", "two", "three", "four"]);
        let newest = response_identity(&session, "0");
        assert_eq!(newest.ordinal, Some(4));
        assert!(newest.ordinals.is_empty());
        assert_eq!(newest.excerpt.as_deref(), Some("four"));
        assert_eq!(response_identity(&session, "").ordinal, Some(4));
        assert_eq!(response_identity(&session, "3").ordinal, Some(1));
    }

    #[test]
    fn should_skip_empty_responses_when_counting_ordinals() {
        let session = turns(&["one", "  ", "three"]);
        assert_eq!(response_identity(&session, "1").ordinal, Some(1));
        assert_eq!(response_identity(&session, "0").ordinal, Some(2));
    }

    #[test]
    fn should_store_ascending_ordinals_and_the_newest_excerpt_when_the_spec_is_a_range() {
        let session = turns(&["one", "two", "three", "four", "five"]);
        let range = response_identity(&session, "1..=3");
        assert_eq!(range.ordinal, None);
        assert_eq!(range.ordinals, vec![2, 3, 4]);
        assert_eq!(range.excerpt.as_deref(), Some("four"));
        assert_eq!(response_identity(&session, "3..").ordinals, vec![1, 2]);
        assert_eq!(response_identity(&session, "0..1").ordinals, vec![5]);
    }

    #[test]
    fn should_name_nothing_when_the_spec_does_not_resolve() {
        let session = turns(&["one"]);
        assert_eq!(
            response_identity(&session, "4"),
            ResponseIdentity::default()
        );
        assert_eq!(
            response_identity(&session, "x"),
            ResponseIdentity::default()
        );
        assert_eq!(response_identity(&[], "0"), ResponseIdentity::default());
    }

    #[test]
    fn should_strip_markdown_markers_when_taking_the_excerpt() {
        assert_eq!(
            turn_excerpt("\n\n## **Plan** for `limpid`\nbody").as_deref(),
            Some("Plan for limpid")
        );
        assert_eq!(turn_excerpt("> - item one").as_deref(), Some("item one"));
        assert_eq!(turn_excerpt("12. twelfth").as_deref(), Some("twelfth"));
        assert_eq!(
            turn_excerpt("_emphasis_ here").as_deref(),
            Some("emphasis_ here")
        );
        assert_eq!(
            turn_excerpt("snake_case_name").as_deref(),
            Some("snake_case_name")
        );
        assert_eq!(turn_excerpt("#\n> \n---x").as_deref(), Some("---x"));
        assert_eq!(turn_excerpt("   \n#  \n"), None);
    }

    #[test]
    fn should_cut_the_excerpt_to_80_characters_when_the_line_is_long() {
        let long = "word ".repeat(40);
        let excerpt = turn_excerpt(&long).unwrap();
        assert!(excerpt.chars().count() <= 81, "{excerpt}");
        assert!(excerpt.ends_with('…'));
        let wide = "é".repeat(200);
        assert_eq!(turn_excerpt(&wide).unwrap().chars().count(), 80);
    }

    #[test]
    fn should_percent_encode_spaces_and_link_syntax_when_building_a_file_url() {
        assert_eq!(
            file_url(Path::new("/home/me/My Pages/a (1)[x].md")),
            "file:///home/me/My%20Pages/a%20%281%29%5Bx%5D.md"
        );
        assert_eq!(file_url(Path::new("/c/é%.md")), "file:///c/%C3%A9%25.md");
    }

    #[test]
    fn should_be_an_agent_page_only_when_limpids_meta_is_beside_a_markdown_file() {
        let dir = scratch("is-agent");
        let page = dir.join("claude-1.md");
        let meta = dir.join("claude-1.meta.json");
        fs::write(&meta, r#"{"agent":"claude"}"#).unwrap();
        assert!(!is_agent_page(&page), "the page itself is missing");
        fs::write(&page, "# Answer\n").unwrap();
        fs::write(dir.join("claude-1.html"), "<p>x</p>").unwrap();
        assert!(is_agent_page(&page));
        assert!(!is_agent_page(&dir.join("claude-1.html")));
        assert!(!is_agent_page(&meta));
        fs::write(&meta, "{half").unwrap();
        assert!(is_agent_page(&page), "never write into a page in doubt");
        fs::write(&meta, r#"{"title":"mine"}"#).unwrap();
        assert!(!is_agent_page(&page), "another tool's meta file");
        fs::remove_file(&meta).unwrap();
        assert!(!is_agent_page(&page));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_name_a_range_of_responses_when_the_meta_has_turn_ordinals() {
        let link = response_link(
            &serde_json::json!({
                "turn_spec": "0..=2", "turn_ordinals": [10, 11, 12],
                "turn_excerpt": "Use [SQLite]"
            }),
            Path::new("/c/p.md"),
        );
        assert_eq!(
            link,
            "[turn 0..=2 · responses #10–#12 · \"Use \\[SQLite\\]\"](file:///c/p.md)"
        );
    }

    #[test]
    fn should_label_turn_0_when_the_meta_has_no_turn_spec() {
        assert_eq!(
            response_link(&Value::Null, Path::new("/c/p.md")),
            "[turn 0](file:///c/p.md)"
        );
    }
}
