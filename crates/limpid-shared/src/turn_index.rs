//! The index `/read ?` picks from: every response of a session, newest first,
//! written once to `<cache>/<agent>-<session-hash>-index.json`. Picking a row
//! renders that turn's page from this snapshot, so the numbers never shift
//! under the user while the session moves on.

use crate::{
    agent_page::{self, PageSession},
    paths::Paths,
    turn::Turn,
};
use serde::{Deserialize, Serialize};
use std::{
    error::Error,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnIndex {
    pub agent: String,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub feedback_sock: Option<String>,
    pub cwd: Option<String>,
    /// The transcript the turns were read from, when there was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PathBuf>,
    /// When the index was written, RFC 3339 UTC.
    pub created_at: String,
    /// Newest first: `turns[i].rel == i`.
    pub turns: Vec<IndexedTurn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedTurn {
    /// Position counted back from the newest response, from 0: the turn spec
    /// that names this response in the snapshot.
    pub rel: usize,
    /// Position from the start of the session, from 1.
    pub ordinal: usize,
    #[serde(default)]
    pub at: Option<String>,
    pub prompt: String,
    pub response: String,
    pub title: String,
    /// Length of the response in characters.
    pub chars: usize,
}

/// The rows of an index for `turns` (oldest first), newest first. Turns with
/// an empty response are left out, as pages leave them out, so `rel` is the
/// same spec a page would resolve.
pub fn index_turns(turns: &[Turn]) -> Vec<IndexedTurn> {
    let kept: Vec<&Turn> = turns
        .iter()
        .filter(|turn| !turn.response.trim().is_empty())
        .collect();
    let total = kept.len();
    kept.iter()
        .rev()
        .enumerate()
        .map(|(rel, turn)| IndexedTurn {
            rel,
            ordinal: total - rel,
            at: turn.at.clone(),
            prompt: turn.prompt.clone(),
            response: turn.response.clone(),
            title: agent_page::first_line(&turn.response),
            chars: turn.response.chars().count(),
        })
        .collect()
}

/// `<cache>/<agent>-<blake3(session)[..16]>-index.json`. One file per session,
/// so each new index replaces the last.
pub fn index_path(cache: &Path, agent: &str, session: Option<&str>) -> PathBuf {
    let digest = blake3::hash(session.unwrap_or("").as_bytes())
        .to_hex()
        .to_string();
    cache.join(format!("{agent}-{}-index.json", &digest[..16]))
}

impl TurnIndex {
    pub fn load(path: &Path) -> Result<Self, Box<dyn Error>> {
        let bytes = std::fs::read(path)
            .map_err(|error| format!("cannot read turn index {}: {error}", path.display()))?;
        serde_json::from_slice(&bytes)
            .map_err(|error| format!("malformed turn index {}: {error}", path.display()).into())
    }

    /// Write the index into the cache, replacing this session's last one, and
    /// return its path.
    pub fn write(&self, paths: &Paths) -> Result<PathBuf, Box<dyn Error>> {
        let cache = paths.cache_dir().ok_or("a cache directory is required")?;
        std::fs::create_dir_all(&cache)?;
        let path = index_path(&cache, &self.agent, self.session_id.as_deref());
        crate::replies::write_atomic(&path, &serde_json::to_vec(self)?)?;
        Ok(path)
    }

    /// The indexed turns, oldest first, as the page writer takes them.
    pub fn snapshot(&self) -> Vec<Turn> {
        let mut rows: Vec<&IndexedTurn> = self.turns.iter().collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.rel));
        rows.into_iter()
            .map(|row| Turn {
                prompt: row.prompt.clone(),
                response: row.response.clone(),
                at: row.at.clone(),
            })
            .collect()
    }

    /// Write the page for the turn at `rel` from the snapshot, with the
    /// index's session, socket and working directory in its meta. Does not
    /// prune; call [`agent_page::prune_pages`] after.
    pub fn write_turn_page(&self, rel: usize, paths: &Paths) -> Result<PathBuf, Box<dyn Error>> {
        if rel >= self.turns.len() {
            return Err(format!(
                "turn {rel} is not in the index (only {} turns)",
                self.turns.len()
            )
            .into());
        }
        agent_page::write_page(
            &self.snapshot(),
            &rel.to_string(),
            PageSession {
                agent: &self.agent,
                session_id: self.session_id.clone(),
                source: self.source.clone(),
                feedback_sock: self.feedback_sock.clone(),
                cwd: self.cwd.clone(),
            },
            paths,
        )
    }
}

/// `time` as RFC 3339 UTC with whole seconds, e.g. `2026-11-28T21:04:11Z`.
pub fn utc_timestamp(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let (days, of_day) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn turn(prompt: &str, response: &str, at: Option<&str>) -> Turn {
        Turn {
            prompt: prompt.into(),
            response: response.into(),
            at: at.map(str::to_owned),
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("limpid-index-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn index_of(turns: &[Turn]) -> TurnIndex {
        TurnIndex {
            agent: "claude".into(),
            session_id: Some("sess-1".into()),
            model: Some("opus".into()),
            feedback_sock: Some("/run/limpid/claude-sess-1.sock".into()),
            cwd: None,
            source: None,
            created_at: "2026-11-28T21:04:11Z".into(),
            turns: index_turns(turns),
        }
    }

    #[test]
    fn should_list_rows_newest_first_with_ordinals_when_indexing_turns() {
        let rows = index_turns(&[
            turn("a", "## First\n\nbody", Some("t1")),
            turn("b", "  ", Some("t2")),
            turn("c", "Second ünï", None),
        ]);
        assert_eq!(rows.len(), 2, "empty responses are not rows");
        assert_eq!((rows[0].rel, rows[0].ordinal), (0, 2));
        assert_eq!(rows[0].title, "Second ünï");
        assert_eq!(rows[0].chars, 10);
        assert_eq!(rows[0].at, None);
        assert_eq!((rows[1].rel, rows[1].ordinal), (1, 1));
        assert_eq!(rows[1].title, "First");
        assert_eq!(rows[1].prompt, "a");
        assert_eq!(rows[1].at.as_deref(), Some("t1"));
        assert!(index_turns(&[]).is_empty());
    }

    #[test]
    fn should_round_trip_through_the_cache_when_written_and_loaded() {
        let dir = scratch("roundtrip");
        let paths = Paths {
            cache: Some(dir.clone()),
            ..Paths::default()
        };
        let index = index_of(&[turn("p", "one", Some("t1"))]);
        let path = index.write(&paths).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with("claude-") && name.ends_with("-index.json"),
            "{name}"
        );
        assert_eq!(TurnIndex::load(&path).unwrap(), index);
        let mut newer = index.clone();
        newer.turns = index_turns(&[turn("p", "one", None), turn("q", "two", None)]);
        assert_eq!(newer.write(&paths).unwrap(), path, "one file per session");
        assert_eq!(TurnIndex::load(&path).unwrap().turns.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_fail_with_the_path_when_the_index_is_missing_or_malformed() {
        let dir = scratch("bad");
        let missing = dir.join("nope-index.json");
        let error = TurnIndex::load(&missing).unwrap_err().to_string();
        assert!(error.contains("cannot read turn index"), "{error}");
        let malformed = dir.join("bad-index.json");
        std::fs::write(&malformed, "{\"agent\":1}").unwrap();
        let error = TurnIndex::load(&malformed).unwrap_err().to_string();
        assert!(error.contains("malformed turn index"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_write_the_chosen_turns_page_from_the_index_snapshot_not_the_live_transcript() {
        let dir = scratch("snapshot");
        let paths = Paths {
            cache: Some(dir.clone()),
            ..Paths::default()
        };
        let mut live = vec![
            turn("p1", "older answer", Some("t1")),
            turn("p2", "the answer I picked", Some("t2")),
        ];
        let index = index_of(&live);
        // The session moves on after the index is written.
        live.push(turn("p3", "a newer answer", Some("t3")));
        let picked = index.turns.iter().find(|row| row.ordinal == 2).unwrap();
        let page = index.write_turn_page(picked.rel, &paths).unwrap();
        let markdown = std::fs::read_to_string(page.with_extension("md")).unwrap();
        assert_eq!(markdown, "the answer I picked");
        assert_eq!(index.snapshot(), live[..2]);
        let error = index.write_turn_page(2, &paths).unwrap_err();
        assert!(error.to_string().contains("not in the index"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_carry_the_indexs_feedback_sock_ordinal_and_time_into_the_chosen_pages_meta() {
        let dir = scratch("meta");
        let paths = Paths {
            cache: Some(dir.clone()),
            ..Paths::default()
        };
        let index = index_of(&[
            turn("p1", "first", Some("2026-11-28T10:00:00.000Z")),
            turn("p2", "Second *answer*", Some("2026-11-28T11:00:00.000Z")),
            turn("p3", "third", Some("2026-11-28T12:00:00.000Z")),
        ]);
        let page = index.write_turn_page(1, &paths).unwrap();
        let meta: agent_page::PageMeta =
            serde_json::from_slice(&std::fs::read(page.with_extension("meta.json")).unwrap())
                .unwrap();
        assert_eq!(meta.agent, "claude");
        assert_eq!(meta.session_id.as_deref(), Some("sess-1"));
        assert_eq!(
            meta.feedback_sock.as_deref(),
            Some("/run/limpid/claude-sess-1.sock")
        );
        assert_eq!(meta.turn_spec, "1");
        assert_eq!(meta.turn_ordinal, Some(2));
        assert_eq!(meta.turn_excerpt.as_deref(), Some("Second answer"));
        assert_eq!(meta.turn_at.as_deref(), Some("2026-11-28T11:00:00.000Z"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_leave_the_index_in_place_when_pruning_agent_pages() {
        use std::fs::{File, FileTimes};
        let dir = scratch("prune");
        let paths = Paths {
            cache: Some(dir.clone()),
            ..Paths::default()
        };
        let index_file = index_of(&[turn("p", "one", None)]).write(&paths).unwrap();
        let cache = paths.cache_dir().unwrap();
        let base = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // Opened for writing: Windows refuses to set times through a
        // read-only handle.
        File::options()
            .write(true)
            .open(&index_file)
            .unwrap()
            .set_times(FileTimes::new().set_modified(base))
            .unwrap();
        let mut newest = cache.join("claude-none.md");
        for number in 0..=agent_page::KEEP_AGENT_PAGES as u64 {
            newest = cache.join(format!("claude-{number:04}.md"));
            File::create(&newest).unwrap();
            std::fs::write(newest.with_extension("meta.json"), r#"{"agent":"claude"}"#).unwrap();
            File::options()
                .write(true)
                .open(&newest)
                .unwrap()
                .set_times(FileTimes::new().set_modified(base + Duration::from_secs(1 + number)))
                .unwrap();
        }
        agent_page::prune_pages(&cache, &newest).unwrap();
        assert!(!cache.join("claude-0000.md").exists());
        assert!(index_file.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_format_utc_timestamps_when_given_known_instants() {
        assert_eq!(utc_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(
            utc_timestamp(UNIX_EPOCH + Duration::from_secs(1_798_405_451)),
            "2026-12-27T21:04:11Z"
        );
        assert_eq!(
            utc_timestamp(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "2000-02-29T00:00:00Z",
            "leap day"
        );
        assert_eq!(
            utc_timestamp(UNIX_EPOCH - Duration::from_secs(5)),
            "1970-01-01T00:00:00Z",
            "times before the epoch clamp to it"
        );
    }
}
