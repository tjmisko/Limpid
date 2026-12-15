//! What the picker shows about an agent page: its title, project, branch and
//! session, and where its saved feedback stands.

use crate::{delivery_log, paths::Paths, replies};
use serde_json::Value;
use std::{path::Path, time::SystemTime};

pub use limpid_shared::page_meta::*;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PageInfo {
    pub title: String,
    pub project: Option<String>,
    pub branch: Option<String>,
    pub session: Option<String>,
    /// Where the page's saved feedback stands; `None` without feedback.
    pub delivery: Option<DeliveryState>,
}

/// Whether a page's saved feedback reached an agent. It agrees with
/// `limpid-core unsent`: a page is `Unsent` or `Failed` exactly when that
/// command, given the same cutoff, lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryState {
    /// Saved feedback that no attempt has failed to deliver, and that is not
    /// what was last delivered.
    Unsent,
    /// The last attempt reached no agent, and the feedback is still
    /// undelivered.
    Failed { error: Option<String> },
    /// The saved feedback is what was delivered. `at` is the last attempt's
    /// time, when the meta records it.
    Sent { at: Option<SystemTime> },
}

/// Read the display info for an agent page (`X.md` beside `X.meta.json`). `None` for a plain file or a page with no title. Its
/// delivery state applies no cutoff: see [`page_info_since`].
pub fn page_info(page: &Path, home: Option<&Path>) -> Option<PageInfo> {
    page_info_since(page, home, None)
}

/// [`page_info`], with feedback saved before `since` and never attempted left
/// without a delivery state, as `limpid-core unsent` leaves it out.
pub fn page_info_since(
    page: &Path,
    home: Option<&Path>,
    since: Option<SystemTime>,
) -> Option<PageInfo> {
    let bytes = std::fs::read(page.with_extension("meta.json")).ok()?;
    let meta: Value = serde_json::from_slice(&bytes).ok()?;
    let title = clean_title(meta["title"].as_str()?);
    if title.is_empty() {
        return None;
    }
    let text = |key: &str| {
        meta[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let session = text("session_id");
    let (cwd, branch) = recorded_context(&meta, home);
    Some(PageInfo {
        title,
        project: cwd.and_then(|cwd| project_name(Path::new(&cwd), home)),
        branch,
        session,
        delivery: delivery_state(page, &meta, since),
    })
}

/// The cutoff `limpid-core unsent` applies, read without writing: the time in
/// the data directory's `deliveries.since`. A missing file means no delivery
/// was ever recorded, so the cutoff is now, as `unsent` would write it. A file
/// that is not a time is the epoch. `None` without a data directory, where
/// `unsent` lists every page.
pub fn delivery_cutoff(paths: &Paths) -> Option<SystemTime> {
    let path = delivery_log::since_path(paths)?;
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            Some(delivery_log::parse_utc_timestamp(text.trim()).unwrap_or(SystemTime::UNIX_EPOCH))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(SystemTime::now()),
        Err(_) => Some(SystemTime::UNIX_EPOCH),
    }
}

/// Where the feedback saved beside `page` stands, read from its parsed `meta`
/// and its replies sidecar, the way `delivery_log::unsent_pages` reads them.
fn delivery_state(page: &Path, meta: &Value, since: Option<SystemTime>) -> Option<DeliveryState> {
    let saved = replies::read_annotations_file(page).ok()?;
    if !saved.has_feedback() {
        return None;
    }
    let last_delivery: Option<delivery_log::LastDelivery> = meta
        .get(delivery_log::LAST_DELIVERY)
        .and_then(|value| serde_json::from_value(value.clone()).ok());
    let delivered =
        meta[replies::DELIVERED_HASH].as_str() == Some(replies::feedback_hash(&saved).as_str());
    if delivered {
        let at = last_delivery
            .as_ref()
            .and_then(|last| delivery_log::parse_utc_timestamp(&last.at));
        return Some(DeliveryState::Sent { at });
    }
    if let Some(last) = last_delivery {
        if last.via == replies::DeliveryVia::None {
            return Some(DeliveryState::Failed { error: last.error });
        }
        return Some(DeliveryState::Unsent);
    }
    let Some(since) = since else {
        return Some(DeliveryState::Unsent);
    };
    // Only stat the sidecar for undelivered, never-attempted feedback.
    let saved_at = std::fs::metadata(replies::sidecar_path(page))
        .or_else(|_| std::fs::metadata(page.with_extension("meta.json")))
        .and_then(|metadata| metadata.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    if saved_at < since {
        return None;
    }
    Some(DeliveryState::Unsent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("limpid-page-meta-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn should_backfill_project_and_branch_from_the_session_transcript_when_meta_has_no_cwd() {
        let home = scratch("backfill");
        let projects = home.join(".claude/projects/-p");
        fs::create_dir_all(&projects).unwrap();
        fs::write(
            projects.join("abc-123.jsonl"),
            concat!(
                "{\"type\":\"mode\"}\n",
                "{\"type\":\"user\",\"cwd\":\"/work/limpid\",\"gitBranch\":\"main\"}\n"
            ),
        )
        .unwrap();
        let cache = home.join("cache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(
            cache.join("claude-1.meta.json"),
            r#"{"agent":"claude","session_id":"abc-123","title":"A `title`"}"#,
        )
        .unwrap();
        let info = page_info(&cache.join("claude-1.md"), Some(&home)).unwrap();
        assert_eq!(
            info,
            PageInfo {
                title: "A title".into(),
                project: Some("limpid".into()),
                branch: Some("main".into()),
                session: Some("abc-123".into()),
                delivery: None,
            }
        );
        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn should_prefer_recorded_cwd_over_the_transcript_when_meta_has_one() {
        let dir = scratch("recorded");
        fs::write(
            dir.join("claude-1.meta.json"),
            r#"{"title":"T","session_id":"s","cwd":"/work/other","branch":"dev"}"#,
        )
        .unwrap();
        let info = page_info(&dir.join("claude-1.md"), None).unwrap();
        assert_eq!(info.project.as_deref(), Some("other"));
        assert_eq!(info.branch.as_deref(), Some("dev"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_return_nothing_when_the_page_has_no_meta_or_no_title() {
        let dir = scratch("none");
        assert_eq!(page_info(&dir.join("plain.md"), None), None);
        fs::write(dir.join("claude-1.meta.json"), "{}").unwrap();
        assert_eq!(page_info(&dir.join("claude-1.md"), None), None);
        fs::write(dir.join("claude-2.meta.json"), "{not json").unwrap();
        assert_eq!(page_info(&dir.join("claude-2.md"), None), None);
        let _ = fs::remove_dir_all(dir);
    }

    /// An agent page `stem` in `dir`, with `feedback` saved beside it.
    fn agent_page(dir: &Path, stem: &str, feedback: Option<&str>) -> replies::FeedbackPage {
        let markdown = dir.join(format!("{stem}.md"));
        fs::write(&markdown, "# Answer\n").unwrap();
        fs::write(
            dir.join(format!("{stem}.meta.json")),
            r#"{"agent":"claude","session_id":"s","title":"Answer"}"#,
        )
        .unwrap();
        if let Some(text) = feedback {
            let mut saved = replies::AgentReplies::default();
            saved.replies.insert("q1".into(), text.into());
            saved.save(&replies::sidecar_path(&markdown)).unwrap();
        }
        replies::FeedbackPage {
            path: markdown,
            source: None,
            source_hash: None,
        }
    }

    fn last_delivery(via: replies::DeliveryVia, error: Option<&str>) -> delivery_log::LastDelivery {
        delivery_log::LastDelivery {
            at: "2026-11-28T21:04:11Z".into(),
            via,
            error: error.map(str::to_owned),
        }
    }

    fn state(page: &Path, since: Option<SystemTime>) -> Option<DeliveryState> {
        page_info_since(page, None, since).unwrap().delivery
    }

    #[test]
    fn should_give_no_delivery_state_when_the_page_has_no_feedback() {
        let dir = scratch("delivery-none");
        agent_page(&dir, "claude-1", None);
        agent_page(&dir, "claude-2", Some("   "));
        assert_eq!(state(&dir.join("claude-1.md"), None), None);
        assert_eq!(state(&dir.join("claude-2.md"), None), None, "blank text");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_be_unsent_when_feedback_was_never_delivered() {
        let dir = scratch("delivery-unsent");
        agent_page(&dir, "claude-1", Some("yes"));
        assert_eq!(
            state(&dir.join("claude-1.md"), None),
            Some(DeliveryState::Unsent)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_be_failed_when_the_last_attempt_reached_no_agent() {
        let dir = scratch("delivery-failed");
        let request = agent_page(&dir, "claude-1", Some("yes"));
        let last = last_delivery(replies::DeliveryVia::None, Some("socket gone"));
        delivery_log::write_last_delivery(&request, &last).unwrap();
        // A failed attempt shows however old the feedback is.
        assert_eq!(
            state(
                &dir.join("claude-1.md"),
                Some(SystemTime::now() + std::time::Duration::from_secs(60))
            ),
            Some(DeliveryState::Failed {
                error: Some("socket gone".into())
            })
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_be_sent_at_the_last_attempt_when_the_feedback_was_delivered() {
        let dir = scratch("delivery-sent");
        let request = agent_page(&dir, "claude-1", Some("yes"));
        replies::record_delivered(&request).unwrap();
        assert_eq!(
            state(&dir.join("claude-1.md"), None),
            Some(DeliveryState::Sent { at: None })
        );
        let last = last_delivery(replies::DeliveryVia::Socket, None);
        delivery_log::write_last_delivery(&request, &last).unwrap();
        assert_eq!(
            state(&dir.join("claude-1.md"), None),
            Some(DeliveryState::Sent {
                at: delivery_log::parse_utc_timestamp(&last.at)
            })
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_be_unsent_when_feedback_changed_after_a_successful_delivery() {
        let dir = scratch("delivery-changed");
        let request = agent_page(&dir, "claude-1", Some("yes"));
        replies::record_delivered(&request).unwrap();
        delivery_log::write_last_delivery(
            &request,
            &last_delivery(replies::DeliveryVia::Command, None),
        )
        .unwrap();
        let mut saved = replies::AgentReplies::default();
        saved.replies.insert("q1".into(), "no, actually".into());
        saved.save(&replies::sidecar_path(&request.path)).unwrap();
        let cutoff = SystemTime::now() + std::time::Duration::from_secs(60);
        assert_eq!(
            state(&dir.join("claude-1.md"), Some(cutoff)),
            Some(DeliveryState::Unsent),
            "an attempted page shows past the cutoff, as unsent lists it"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_give_no_delivery_state_when_untried_feedback_predates_the_cutoff() {
        let dir = scratch("delivery-cutoff");
        let request = agent_page(&dir, "claude-1", Some("old"));
        let old = SystemTime::now() - std::time::Duration::from_secs(30 * 86_400);
        fs::File::options()
            .write(true)
            .open(replies::sidecar_path(&request.path))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let cutoff = SystemTime::now() - std::time::Duration::from_secs(86_400);
        assert_eq!(state(&dir.join("claude-1.md"), Some(cutoff)), None);
        assert_eq!(
            state(&dir.join("claude-1.md"), None),
            Some(DeliveryState::Unsent)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn should_read_the_cutoff_without_writing_it_when_the_since_file_is_missing() {
        let dir = scratch("delivery-since");
        let paths = Paths {
            data: Some(dir.join("data")),
            ..Paths::default()
        };
        let before = SystemTime::now();
        let cutoff = delivery_cutoff(&paths).unwrap();
        assert!(cutoff >= before, "a missing file is now");
        assert!(
            !delivery_log::since_path(&paths).unwrap().exists(),
            "nothing written"
        );
        fs::create_dir_all(paths.data_dir().unwrap()).unwrap();
        fs::write(
            delivery_log::since_path(&paths).unwrap(),
            "2026-11-25T00:00:00Z\n",
        )
        .unwrap();
        assert_eq!(
            delivery_cutoff(&paths),
            delivery_log::parse_utc_timestamp("2026-11-25T00:00:00Z")
        );
        fs::write(delivery_log::since_path(&paths).unwrap(), "garbage").unwrap();
        assert_eq!(delivery_cutoff(&paths), Some(SystemTime::UNIX_EPOCH));
        assert_eq!(delivery_cutoff(&Paths::default()), None);
        let _ = fs::remove_dir_all(dir);
    }
}
