use crate::{
    page_meta::is_agent_page,
    paths::Paths,
    spec::{self, ResolvedTurnSpec},
    turn::Turn,
};
use serde::{Deserialize, Serialize};
use std::{
    error::Error,
    path::{Path, PathBuf},
};

/// How many agent pages without feedback the cache keeps.
pub const KEEP_AGENT_PAGES: usize = 500;

/// The `<page>.meta.json` written beside every agent page.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageMeta {
    pub agent: String,
    pub session_id: Option<String>,
    pub turn_spec: String,
    pub source: Option<PathBuf>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub feedback_sock: Option<String>,
    /// Working directory and branch the session was in when the page was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Position of the response from the start of the session, from 1, for a
    /// single-turn spec. Stable as later turns arrive, unlike `turn_spec`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_ordinal: Option<usize>,
    /// Positions from the start of the session, ascending, for a range spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_ordinals: Option<Vec<usize>>,
    /// First non-empty line of the (newest) response, Markdown removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_excerpt: Option<String>,
    /// Timestamp of the response, when the transcript records one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_at: Option<String>,
}

/// Where the turns of a page came from: everything the meta records besides
/// what the turns themselves say.
#[derive(Debug, Clone, Default)]
pub struct PageSession<'a> {
    pub agent: &'a str,
    pub session_id: Option<String>,
    pub source: Option<PathBuf>,
    pub feedback_sock: Option<String>,
    pub cwd: Option<String>,
}

/// Write the turns `spec` picks out of `turns` (oldest first) into the cache
/// as `<agent>-<hash>.md` with its `.meta.json`, and return the `.md` path.
/// Does not prune; call [`prune_pages`] after.
pub fn write_page(
    turns: &[Turn],
    spec: &str,
    session: PageSession<'_>,
    paths: &Paths,
) -> Result<PathBuf, Box<dyn Error>> {
    let page = build(turns, spec)?;
    let cache = paths.cache_dir().ok_or("a cache directory is required")?;
    std::fs::create_dir_all(&cache)?;
    let filename = page_filename(
        session.agent,
        session.session_id.as_deref(),
        spec,
        &page.content_hash,
    );
    let destination = cache.join(filename);
    std::fs::write(&destination, &page.markdown)?;
    let identity = crate::page_meta::response_identity(turns, spec);
    std::fs::write(
        destination.with_extension("meta.json"),
        serde_json::to_vec_pretty(&PageMeta {
            agent: session.agent.to_owned(),
            session_id: session.session_id,
            turn_spec: spec.to_owned(),
            source: session.source,
            title: page.title.clone(),
            feedback_sock: session.feedback_sock,
            branch: session
                .cwd
                .as_deref()
                .and_then(|cwd| crate::page_meta::git_branch(Path::new(cwd))),
            cwd: session.cwd,
            turn_ordinal: identity.ordinal,
            turn_ordinals: Some(identity.ordinals).filter(|ordinals| !ordinals.is_empty()),
            turn_excerpt: identity.excerpt,
            turn_at: newest_chosen_time(turns, spec),
        })?,
    )?;
    Ok(destination)
}

/// The time of the newest response `spec` picks out of `turns`, skipping
/// empty responses as the page builder does.
fn newest_chosen_time(turns: &[Turn], spec: &str) -> Option<String> {
    let kept: Vec<_> = turns
        .iter()
        .filter(|turn| !turn.response.trim().is_empty())
        .collect();
    let resolved = spec::resolve(&spec::parse(spec).ok()?, kept.len()).ok()?;
    let newest = resolved.indices.iter().min().copied()?;
    kept[kept.len() - 1 - newest].at.clone()
}

pub fn page_filename(agent: &str, session: Option<&str>, spec: &str, content_hash: &str) -> String {
    let joined = format!("{agent}\0{}\0{spec}\0{content_hash}", session.unwrap_or(""));
    let digest = blake3::hash(joined.as_bytes()).to_hex().to_string();
    format!("{agent}-{}.md", &digest[..16])
}

/// Keep the newest [`KEEP_AGENT_PAGES`] agent pages in `cache`, plus every
/// page with feedback and `preserve`, removing the rest with their sidecars.
/// A `.md` that is not an agent page is never touched.
pub fn prune_pages(cache: &Path, preserve: &Path) -> Result<(), Box<dyn Error>> {
    let mut pages = std::fs::read_dir(cache)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    ["codex-", "claude-", "pi-", "opencode-"]
                        .iter()
                        .any(|prefix| name.starts_with(prefix))
                })
                && is_agent_page(path)
        })
        .collect::<Vec<_>>();
    pages.sort_by_key(|path| {
        std::cmp::Reverse(
            std::fs::metadata(path)
                .and_then(|meta| meta.modified())
                .ok(),
        )
    });
    let (protected, unprotected): (Vec<_>, Vec<_>) =
        pages.into_iter().partition(|page| page_has_feedback(page));
    let keep = KEEP_AGENT_PAGES.saturating_sub(protected.len());
    for page in unprotected.into_iter().skip(keep) {
        if page == preserve {
            continue;
        }
        std::fs::remove_file(&page)?;
        for extension in ["meta.json", "replies.json", "revision"] {
            let mut associated = page.clone();
            associated.set_extension(extension);
            if associated.exists() {
                std::fs::remove_file(associated)?;
            }
        }
    }
    Ok(())
}

/// Whether a page has feedback that pruning must not lose. A sidecar that
/// cannot be read may hold some, so it counts.
pub fn page_has_feedback(page: &Path) -> bool {
    crate::replies::read_annotations_file(page).map_or(true, |replies| {
        !replies.replies.is_empty() || !replies.comments.is_empty() || !replies.edits.is_empty()
    })
}

#[derive(Debug, Clone)]
pub struct AgentPage {
    pub title: String,
    pub content_hash: String,
    /// What the page's `.md` holds.
    pub markdown: String,
}

/// One turn per `# Turn N` section, oldest first, the prompt quoted above
/// the response; a single turn is just its response.
fn markdown_for(kind: &str, turns: &[(usize, &Turn)]) -> String {
    if kind == "single" {
        return turns
            .first()
            .map(|(_, turn)| turn.response.clone())
            .unwrap_or_default();
    }
    let mut markdown = String::new();
    for (index, turn) in turns {
        markdown.push_str(&format!("# Turn {index}\n\n"));
        if !turn.prompt.trim().is_empty() {
            for line in turn.prompt.trim().lines() {
                markdown.push_str(&format!("> {line}\n"));
            }
            markdown.push('\n');
        }
        markdown.push_str(turn.response.trim_end());
        markdown.push_str("\n\n");
    }
    markdown
}

pub fn first_line(source: &str) -> String {
    let line = source
        .lines()
        .map(|line| line.trim_start_matches('#').trim())
        .map(|line| line.trim_matches(['*', '_', '`', '>', '#', ' ']))
        .map(crate::page_meta::clean_title)
        .find(|line| !line.is_empty())
        .unwrap_or_else(|| "Response".to_owned());
    crate::page_meta::shorten(&line, 80)
}

pub fn build(turns: &[Turn], requested: &str) -> Result<AgentPage, String> {
    let kept: Vec<_> = turns
        .iter()
        .filter(|turn| !turn.response.trim().is_empty())
        .collect();
    let spec = spec::parse(requested)?;
    let ResolvedTurnSpec { kind, indices } = spec::resolve(&spec, kept.len())?;
    let newest = *indices.iter().min().ok_or("No response to read yet.")?;
    let mut content = String::new();
    for index in &indices {
        let turn = kept[kept.len() - 1 - index];
        content.push_str(&format!("{index}\0{}\0{}", turn.prompt, turn.response));
    }
    let chosen: Vec<(usize, &Turn)> = indices
        .iter()
        .rev()
        .map(|index| (*index, kept[kept.len() - 1 - index]))
        .collect();
    Ok(AgentPage {
        markdown: markdown_for(kind, &chosen),
        title: first_line(&kept[kept.len() - 1 - newest].response),
        content_hash: crate::replies::source_hash(content.as_bytes()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn should_use_the_response_as_markdown_when_one_turn_is_selected() {
        let turns = [Turn {
            prompt: "p".into(),
            response: "## Plan\n\n- a\n".into(),
            at: None,
        }];
        let page = build(&turns, "").unwrap();
        assert_eq!(page.markdown, "## Plan\n\n- a\n");
    }

    #[test]
    fn should_write_turn_sections_oldest_first_when_several_turns_are_selected() {
        let turn = |prompt: &str, response: &str| Turn {
            prompt: prompt.into(),
            response: response.into(),
            at: None,
        };
        let page = build(&[turn("first\nask", "one"), turn("", "two")], "0..2").unwrap();
        assert_eq!(
            page.markdown,
            "# Turn 1\n\n> first\n> ask\n\none\n\n# Turn 0\n\ntwo\n\n"
        );
    }

    #[test]
    fn content_hash_tracks_only_the_selected_turns() {
        let turn = |prompt: &str, response: &str| Turn {
            prompt: prompt.into(),
            response: response.into(),
            at: None,
        };
        let before = [turn("x", "oldest"), turn("a", "one"), turn("b", "two")];
        let after = [
            turn("x", "oldest"),
            turn("a", "one"),
            turn("b", "two"),
            turn("c", "three"),
        ];
        let first = build(&before, "0").unwrap();
        assert_eq!(
            first.content_hash,
            build(&before, "0").unwrap().content_hash
        );
        assert_ne!(first.content_hash, build(&after, "0").unwrap().content_hash);
        assert_ne!(
            first.content_hash,
            build(&before, "0..3").unwrap().content_hash
        );
    }

    #[test]
    fn should_title_a_page_with_its_first_line_when_it_has_one() {
        let turn = |response: &str| Turn {
            prompt: "p".into(),
            response: response.into(),
            at: None,
        };
        assert_eq!(build(&[turn("***")], "").unwrap().title, "Response");
        let long = format!("# {}", "x".repeat(200));
        assert_eq!(build(&[turn(&long)], "").unwrap().title.len(), 80);
    }

    #[test]
    fn page_filename_is_deterministic_and_separates_sessions() {
        let name = page_filename("pi", Some("s1"), "0", "abc");
        assert_eq!(name, page_filename("pi", Some("s1"), "0", "abc"));
        assert!(name.starts_with("pi-"));
        assert!(name.ends_with(".md"));
        assert_eq!(name.len(), "pi-".len() + 16 + ".md".len());
        assert_ne!(name, page_filename("pi", Some("s2"), "0", "abc"));
        assert_ne!(name, page_filename("pi", Some("s1"), "1", "abc"));
        assert_ne!(name, page_filename("pi", Some("s1"), "0", "def"));
        assert_ne!(name, page_filename("claude", Some("s1"), "0", "abc"));
    }

    fn prune_scratch(name: &str) -> PathBuf {
        let cache =
            std::env::temp_dir().join(format!("limpid-prune-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        std::fs::create_dir_all(&cache).unwrap();
        cache
    }

    /// An agent page `stem`, `age` seconds after a fixed time, with `sidecar`
    /// beside it.
    fn aged_page(cache: &Path, stem: &str, age: u64, sidecar: Option<&str>) -> PathBuf {
        let page = cache.join(format!("{stem}.md"));
        std::fs::write(&page, "# Q\n").unwrap();
        std::fs::write(page.with_extension("meta.json"), r#"{"agent":"pi"}"#).unwrap();
        if let Some(sidecar) = sidecar {
            std::fs::write(page.with_extension("replies.json"), sidecar).unwrap();
        }
        set_age(&page, age);
        page
    }

    fn set_age(path: &Path, age: u64) {
        let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(base + std::time::Duration::from_secs(age))
            .unwrap();
    }

    /// `KEEP_AGENT_PAGES` pages newer than any `aged_page` under 1000; returns
    /// the newest.
    fn fill_cache(cache: &Path) -> PathBuf {
        let mut newest = PathBuf::new();
        for index in 0..KEEP_AGENT_PAGES as u64 {
            newest = aged_page(cache, &format!("pi-new-{index:03}"), 1000 + index, None);
        }
        newest
    }

    #[test]
    fn should_keep_the_newest_500_pages_when_pruning() {
        assert_eq!(KEEP_AGENT_PAGES, 500);
        let cache = prune_scratch("newest");
        let oldest = aged_page(&cache, "pi-old", 1, Some("{}"));
        std::fs::write(oldest.with_extension("revision"), "{}").unwrap();
        let newest = fill_cache(&cache);
        prune_pages(&cache, &newest).unwrap();
        for extension in ["md", "meta.json", "replies.json", "revision"] {
            assert!(
                !oldest.with_extension(extension).exists(),
                "{extension} goes with its page"
            );
        }
        let kept = std::fs::read_dir(&cache)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|e| e == "md"))
            .count();
        assert_eq!(kept, KEEP_AGENT_PAGES);
        assert!(cache.join("pi-new-000.meta.json").exists());
        std::fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn should_keep_every_page_with_feedback_when_pruning() {
        let cache = prune_scratch("feedback");
        let reply = aged_page(&cache, "pi-a", 1, Some(r#"{"replies":{"q1":"keep"}}"#));
        let comment = aged_page(
            &cache,
            "claude-b",
            2,
            Some(r#"{"comments":{"0-3":{"text":"keep","quote":"q","start_line":1,"end_line":1}}}"#),
        );
        let unreadable = aged_page(&cache, "codex-c", 3, Some("{not json"));
        let blank = aged_page(&cache, "opencode-d", 4, Some("{}"));
        let newest = fill_cache(&cache);
        prune_pages(&cache, &newest).unwrap();
        for page in [&reply, &comment, &unreadable] {
            assert!(page.exists(), "{}", page.display());
            assert!(page.with_extension("replies.json").exists());
            assert!(page.with_extension("meta.json").exists());
        }
        assert!(!blank.exists(), "an empty sidecar is not feedback");
        std::fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn should_never_touch_a_markdown_file_without_limpids_meta_when_pruning() {
        let cache = prune_scratch("foreign");
        let bare = cache.join("claude-notes.md");
        std::fs::write(&bare, "mine").unwrap();
        set_age(&bare, 1);
        let foreign = cache.join("pi-notes.md");
        std::fs::write(&foreign, "mine").unwrap();
        std::fs::write(foreign.with_extension("meta.json"), r#"{"tags":[]}"#).unwrap();
        set_age(&foreign, 2);
        let stdin_page = cache.join("stdin-1.md");
        std::fs::write(&stdin_page, "piped").unwrap();
        set_age(&stdin_page, 3);
        let newest = fill_cache(&cache);
        prune_pages(&cache, &newest).unwrap();
        for file in [bare, foreign, stdin_page] {
            assert!(file.exists(), "{}", file.display());
        }
        std::fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn should_keep_the_new_page_when_feedback_fills_the_cache() {
        let cache = prune_scratch("full");
        for index in 0..KEEP_AGENT_PAGES as u64 {
            aged_page(
                &cache,
                &format!("pi-{index:03}"),
                10 + index,
                Some(r#"{"replies":{"q1":"keep"}}"#),
            );
        }
        let fresh = aged_page(&cache, "pi-fresh", 1, None);
        prune_pages(&cache, &fresh).unwrap();
        assert!(fresh.exists());
        std::fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn should_write_only_markdown_and_meta_when_a_page_is_written() {
        let cache = prune_scratch("written");
        let paths = Paths {
            cache: Some(cache.clone()),
            ..Paths::default()
        };
        let turns = [Turn {
            prompt: "p".into(),
            response: "# Hi\n".into(),
            at: None,
        }];
        let session = PageSession {
            agent: "claude",
            ..PageSession::default()
        };
        let page = write_page(&turns, "0", session, &paths).unwrap();
        assert!(is_agent_page(&page));
        assert_eq!(std::fs::read_to_string(&page).unwrap(), "# Hi\n");
        let mut names: Vec<_> = std::fs::read_dir(page.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        names.sort();
        assert_eq!(names, [page.clone(), page.with_extension("meta.json")]);
        std::fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn page_meta_reads_old_files_without_new_fields() {
        let old: PageMeta = serde_json::from_str(
            r#"{"agent":"pi","session_id":"s","turn_spec":"0","source":"/tmp/a.jsonl"}"#,
        )
        .unwrap();
        assert_eq!(old.agent, "pi");
        assert!(old.title.is_empty());
        assert!(old.feedback_sock.is_none());
        let new: PageMeta = serde_json::from_str(
            r#"{"agent":"pi","session_id":null,"turn_spec":"0","source":null,"title":"T","feedback_sock":"/run/s.sock"}"#,
        )
        .unwrap();
        assert_eq!(new.title, "T");
        assert_eq!(new.feedback_sock.as_deref(), Some("/run/s.sock"));
        assert!(new.turn_ordinal.is_none());
        assert!(new.turn_ordinals.is_none());
        assert!(new.turn_excerpt.is_none());
        assert!(new.turn_at.is_none());
    }

    fn written_meta(cache: &Path, spec: &str) -> PageMeta {
        let turns = ["## First answer", "Second *answer*", "", "Third answer"]
            .iter()
            .map(|response| crate::turn::Turn {
                prompt: "question".into(),
                response: (*response).into(),
                at: None,
            })
            .collect::<Vec<_>>();
        let paths = Paths {
            cache: Some(cache.to_path_buf()),
            ..Paths::default()
        };
        write_page(
            &turns,
            spec,
            PageSession {
                agent: "claude",
                session_id: Some(format!("session-{spec}")),
                ..PageSession::default()
            },
            &paths,
        )
        .unwrap();
        let meta_path = std::fs::read_dir(cache.join("limpid"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.to_string_lossy().ends_with(".meta.json")
                    && std::fs::read_to_string(path)
                        .unwrap()
                        .contains(&format!("session-{spec}"))
            })
            .unwrap();
        serde_json::from_slice(&std::fs::read(meta_path).unwrap()).unwrap()
    }

    #[test]
    fn should_round_trip_ordinal_and_excerpt_when_writing_a_single_turn_page() {
        let cache =
            std::env::temp_dir().join(format!("limpid-meta-ordinal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let meta = written_meta(&cache, "1");
        assert_eq!(meta.turn_spec, "1");
        assert_eq!(meta.turn_ordinal, Some(2));
        assert_eq!(meta.turn_ordinals, None);
        assert_eq!(meta.turn_excerpt.as_deref(), Some("Second answer"));
        assert_eq!(meta.turn_at, None);
        let again: PageMeta = serde_json::from_slice(&serde_json::to_vec(&meta).unwrap()).unwrap();
        assert_eq!(again.turn_ordinal, Some(2));
        assert_eq!(again.turn_excerpt, meta.turn_excerpt);
        let text = serde_json::to_string(&meta).unwrap();
        assert!(!text.contains("turn_at"), "unknown time is omitted: {text}");
        assert!(!text.contains("turn_ordinals"), "{text}");
        std::fs::remove_dir_all(&cache).unwrap();
    }

    fn timed_meta(cache: &Path, spec: &str) -> PageMeta {
        let turns = [
            ("one", Some("2026-11-28T10:00:00.000Z")),
            ("", Some("2026-11-28T10:30:00.000Z")),
            ("two", None),
            ("three", Some("2026-11-28T12:00:00.000Z")),
        ]
        .iter()
        .map(|(response, at)| Turn {
            prompt: "q".into(),
            response: (*response).into(),
            at: at.map(str::to_owned),
        })
        .collect::<Vec<_>>();
        let paths = Paths {
            cache: Some(cache.to_path_buf()),
            ..Paths::default()
        };
        let page = write_page(
            &turns,
            spec,
            PageSession {
                agent: "claude",
                session_id: Some("timed".into()),
                ..PageSession::default()
            },
            &paths,
        )
        .unwrap();
        serde_json::from_slice(&std::fs::read(page.with_extension("meta.json")).unwrap()).unwrap()
    }

    #[test]
    fn should_record_the_chosen_turn_time_when_the_turn_has_one() {
        let cache = std::env::temp_dir().join(format!("limpid-meta-at-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        assert_eq!(
            timed_meta(&cache, "2").turn_at.as_deref(),
            Some("2026-11-28T10:00:00.000Z"),
            "the empty response is skipped when counting back"
        );
        assert_eq!(timed_meta(&cache, "1").turn_at, None);
        assert_eq!(
            timed_meta(&cache, "0..=2").turn_at.as_deref(),
            Some("2026-11-28T12:00:00.000Z"),
            "a range records its newest response's time"
        );
        std::fs::remove_dir_all(&cache).unwrap();
    }

    #[test]
    fn should_write_turn_ordinals_when_writing_a_range_page() {
        let cache = std::env::temp_dir().join(format!("limpid-meta-range-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let meta = written_meta(&cache, "0..=1");
        assert_eq!(meta.turn_ordinal, None);
        assert_eq!(meta.turn_ordinals, Some(vec![2, 3]));
        assert_eq!(meta.turn_excerpt.as_deref(), Some("Third answer"));
        std::fs::remove_dir_all(&cache).unwrap();
    }
}
