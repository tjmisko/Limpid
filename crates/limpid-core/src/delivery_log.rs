//! Every feedback delivery attempt, one JSON line each, in
//! `<data_dir>/deliveries.jsonl`, plus the last attempt in each page's meta
//! and the pages whose saved feedback never reached an agent.

use crate::{
    page_meta::is_agent_page,
    paths::Paths,
    replies::{self, DeliveryReport, DeliveryVia, FeedbackPage},
    transport::FeedbackOutcome,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

pub const LOG_FILE: &str = "deliveries.jsonl";
const LOCK_FILE: &str = "deliveries.lock";
/// The log is trimmed only once it grows past this size.
pub const TRIM_ABOVE_BYTES: u64 = 2 * 1024 * 1024;
/// A trim keeps at most this many of the newest lines...
pub const KEEP_LINES: usize = 5000;
/// ...and at most this many bytes of them, so long lines cannot keep the log
/// above [`TRIM_ABOVE_BYTES`] and make every append trim again.
const KEEP_BYTES: usize = 1024 * 1024;
pub const LAST_DELIVERY: &str = "last_delivery";
/// When delivery recording started on this machine: an RFC 3339 time written
/// once. Feedback saved before it predates the log, and `unsent` hides it.
pub const SINCE_FILE: &str = "deliveries.since";

/// One line of the delivery log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    pub at: String,
    pub page: PathBuf,
    pub agent: Option<String>,
    pub session_id: Option<String>,
    pub turn_ordinal: Option<u64>,
    pub feedback_hash: String,
    pub via: DeliveryVia,
    /// `accepted`, `refused`, `uncertain`, `not_delivered`, or `absent` when
    /// the page names no feedback socket.
    pub socket: String,
    pub error: Option<String>,
}

/// The newest attempt, kept in the page's meta as `last_delivery`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastDelivery {
    pub at: String,
    pub via: DeliveryVia,
    pub error: Option<String>,
}

pub fn log_path(paths: &Paths) -> Option<PathBuf> {
    Some(paths.data_dir()?.join(LOG_FILE))
}

pub fn since_path(paths: &Paths) -> Option<PathBuf> {
    Some(paths.data_dir()?.join(SINCE_FILE))
}

/// The time delivery recording started, from [`SINCE_FILE`]. Writes the
/// current time there the first time it is asked for. A file that cannot be
/// read as a time counts as the epoch, so nothing is hidden.
pub fn recording_since(paths: &Paths) -> Result<SystemTime, String> {
    let path = since_path(paths).ok_or("a data directory is required for the delivery log")?;
    let describe = |error: io::Error| format!("{}: {error}", path.display());
    if let Some(since) = read_since(&path).map_err(describe)? {
        return Ok(since);
    }
    let directory = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    fs::create_dir_all(directory).map_err(describe)?;
    let now = SystemTime::now();
    let created = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path);
    match created {
        Ok(mut file) => {
            file.write_all(format!("{}\n", utc_timestamp(now)).as_bytes())
                .map_err(describe)?;
            // The file keeps whole seconds; answer what a later read will.
            Ok(parse_utc_timestamp(&utc_timestamp(now)).unwrap_or(now))
        }
        // Another process wrote it first: its time stands.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(read_since(&path)
            .map_err(describe)?
            .unwrap_or(SystemTime::UNIX_EPOCH)),
        Err(error) => Err(describe(error)),
    }
}

fn read_since(path: &Path) -> io::Result<Option<SystemTime>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(
            parse_utc_timestamp(text.trim()).unwrap_or(SystemTime::UNIX_EPOCH),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn socket_label(outcome: Option<&FeedbackOutcome>) -> &'static str {
    match outcome {
        None => "absent",
        Some(FeedbackOutcome::Accepted) => "accepted",
        Some(FeedbackOutcome::Refused(_)) => "refused",
        Some(FeedbackOutcome::Uncertain(_)) => "uncertain",
        Some(FeedbackOutcome::NotDelivered(_)) => "not_delivered",
    }
}

/// Logs one attempt and stores it as the page's `last_delivery`.
pub fn record_attempt(
    paths: &Paths,
    request: &FeedbackPage,
    report: &DeliveryReport,
) -> Result<(), String> {
    if let Err(error) = recording_since(paths) {
        eprintln!("limpid: could not note when delivery recording started: {error}");
    }
    let at = utc_timestamp(SystemTime::now());
    let meta = replies::page_meta(request).unwrap_or(serde_json::Value::Null);
    let text = |key: &str| {
        meta.get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let record = DeliveryRecord {
        at: at.clone(),
        page: request.path.clone(),
        agent: text("agent"),
        session_id: text("session_id"),
        turn_ordinal: meta.get("turn_ordinal").and_then(serde_json::Value::as_u64),
        feedback_hash: report.feedback_hash.clone(),
        via: report.via,
        socket: socket_label(report.socket_outcome.as_ref()).to_owned(),
        error: report.error.clone(),
    };
    let last = LastDelivery {
        at,
        via: report.via,
        error: report.error.clone(),
    };
    let meta_result = write_last_delivery(request, &last);
    let log = log_path(paths).ok_or("a data directory is required for the delivery log")?;
    append(&log, &record).map_err(|error| format!("{}: {error}", log.display()))?;
    meta_result.map_err(|error| format!("could not record last_delivery: {error}"))
}

/// Sets `last_delivery` in the page's meta. A page without a meta has nowhere
/// to keep it, and is left alone.
pub fn write_last_delivery(request: &FeedbackPage, last: &LastDelivery) -> Result<(), String> {
    let meta_path = request.path.with_extension("meta.json");
    let bytes = match fs::read(&meta_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    let mut meta: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    let Some(object) = meta.as_object_mut() else {
        return Ok(());
    };
    object.insert(
        LAST_DELIVERY.into(),
        serde_json::to_value(last).map_err(|error| error.to_string())?,
    );
    let pretty = serde_json::to_vec_pretty(&meta).map_err(|error| error.to_string())?;
    replies::write_atomic(&meta_path, &pretty).map_err(|error| error.to_string())
}

/// The prefix of the error an undelivered page records.
pub const DROPPED_AFTER_QUEUEING: &str = "agent dropped the prompt after queueing it";

/// `limpid-core undeliver`: the agent's listener acknowledged the prompt for
/// `page` as queued, so the viewer recorded it delivered, but the agent later
/// dropped it. Removes `delivered_hash` from the meta, so the page is unsent
/// again, and records a failed attempt in the meta and the log. The log's
/// socket outcome is `refused`, since the agent turned the prompt down.
pub fn record_undelivered(paths: &Paths, page: &Path, reason: &str) -> Result<(), String> {
    let meta_path = page.with_extension("meta.json");
    if !is_agent_page(page) {
        return Err(format!(
            "{} is not an agent page: it needs a .md and a {}",
            page.display(),
            meta_path.display()
        ));
    }
    let request = FeedbackPage::with_sidecar(page.to_path_buf());
    let saved = replies::saved_replies(&request).map_err(|error| error.to_string())?;
    let report = DeliveryReport {
        via: DeliveryVia::None,
        socket_outcome: Some(FeedbackOutcome::Refused(reason.to_owned())),
        error: Some(format!("{DROPPED_AFTER_QUEUEING}: {reason}")),
        feedback_hash: replies::feedback_hash(&saved),
    };
    clear_delivered_hash(&meta_path)?;
    record_attempt(paths, &request, &report)
}

/// Removes `delivered_hash` from the meta at `meta_path`.
fn clear_delivered_hash(meta_path: &Path) -> Result<(), String> {
    let bytes = fs::read(meta_path).map_err(|error| format!("{}: {error}", meta_path.display()))?;
    let mut meta: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: {error}", meta_path.display()))?;
    let Some(object) = meta.as_object_mut() else {
        return Err(format!("{} is not a JSON object", meta_path.display()));
    };
    if object.remove(replies::DELIVERED_HASH).is_none() {
        return Ok(());
    }
    let pretty = serde_json::to_vec_pretty(&meta).map_err(|error| error.to_string())?;
    replies::write_atomic(meta_path, &pretty).map_err(|error| error.to_string())
}

/// Appends `record` as one line: the log is opened with `O_APPEND` and the
/// line goes out in one `write`, so lines from several processes never
/// interleave. A log past [`TRIM_ABOVE_BYTES`] is trimmed first.
pub fn append(log: &Path, record: &DeliveryRecord) -> io::Result<()> {
    let directory = log
        .parent()
        .ok_or_else(|| io::Error::other("the delivery log has no parent directory"))?;
    fs::create_dir_all(directory)?;
    trim_if_large(log)?;
    let mut line = serde_json::to_vec(record).map_err(io::Error::other)?;
    line.push(b'\n');
    let lock = open_lock(log)?;
    lock.lock_shared()?;
    let mut file = fs::OpenOptions::new().create(true).append(true).open(log)?;
    let written = file.write(&line)?;
    if written != line.len() {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            format!("wrote {written} of {} bytes of a log line", line.len()),
        ));
    }
    Ok(())
}

/// Keeps the newest lines (at most [`KEEP_LINES`]) once the log is larger
/// than [`TRIM_ABOVE_BYTES`]. Returns whether it trimmed.
pub fn trim_if_large(log: &Path) -> io::Result<bool> {
    if !is_large(log)? {
        return Ok(false);
    }
    let lock = open_lock(log)?;
    lock.lock()?;
    // Another process may have trimmed while this one waited for the lock.
    if !is_large(log)? {
        return Ok(false);
    }
    let bytes = fs::read(log)?;
    let complete = match bytes.iter().rposition(|&byte| byte == b'\n') {
        Some(end) => &bytes[..=end],
        None => &[][..],
    };
    let mut start = complete.len();
    let mut kept_lines = 0;
    while kept_lines < KEEP_LINES && start > 0 {
        let line_start = complete[..start - 1]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |newline| newline + 1);
        if complete.len() - line_start > KEEP_BYTES {
            break;
        }
        start = line_start;
        kept_lines += 1;
    }
    replies::write_atomic(log, &complete[start..])?;
    Ok(true)
}

fn is_large(log: &Path) -> io::Result<bool> {
    match fs::metadata(log) {
        Ok(metadata) => Ok(metadata.len() > TRIM_ABOVE_BYTES),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Appends share this lock and a trim holds it alone, so a trim's rename
/// never drops a line written to the file it replaces.
fn open_lock(log: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(log.with_file_name(LOCK_FILE))
}

/// A page in the agent-page cache whose saved feedback is not what was last
/// delivered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnsentPage {
    pub page: PathBuf,
    pub title: String,
    pub session_id: Option<String>,
    /// When the feedback was last saved.
    pub feedback_at: Option<String>,
    pub last_delivery: Option<LastDelivery>,
}

/// Every agent page in `cache` with feedback that differs from its
/// `delivered_hash`, newest feedback first. Unreadable pages are skipped.
///
/// With `since`, a page is listed only when a delivery of it was attempted
/// (it has `last_delivery`) or its feedback was saved at or after `since`:
/// older feedback predates delivery recording. `None` lists every page.
pub fn unsent_pages(cache: &Path, since: Option<SystemTime>) -> io::Result<Vec<UnsentPage>> {
    let mut unsent = Vec::new();
    for entry in fs::read_dir(cache)?.flatten() {
        let meta_path = entry.path();
        let Some(name) = meta_path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".meta.json") else {
            continue;
        };
        let page = meta_path.with_file_name(format!("{stem}.md"));
        let Some((saved_at, page)) = unsent_page(&meta_path, &page) else {
            continue;
        };
        let predates_recording = since.is_some_and(|since| saved_at < since);
        if predates_recording && page.last_delivery.is_none() {
            continue;
        }
        unsent.push((saved_at, page));
    }
    unsent.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    Ok(unsent.into_iter().map(|(_, page)| page).collect())
}

fn unsent_page(meta_path: &Path, page: &Path) -> Option<(SystemTime, UnsentPage)> {
    if !replies::feedback_changed(&FeedbackPage::with_sidecar(page.to_path_buf())).ok()? {
        return None;
    }
    let meta: serde_json::Value = serde_json::from_slice(&fs::read(meta_path).ok()?).ok()?;
    let saved_at = fs::metadata(replies::sidecar_path(page))
        .or_else(|_| fs::metadata(meta_path))
        .and_then(|metadata| metadata.modified())
        .ok();
    let title = meta
        .get("title")
        .and_then(serde_json::Value::as_str)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            page.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
    Some((
        saved_at.unwrap_or(SystemTime::UNIX_EPOCH),
        UnsentPage {
            page: page.to_path_buf(),
            title,
            session_id: meta
                .get("session_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            feedback_at: saved_at.map(utc_timestamp),
            last_delivery: meta
                .get(LAST_DELIVERY)
                .and_then(|value| serde_json::from_value(value.clone()).ok()),
        },
    ))
}

/// `2026-11-28T21:04:11Z`.
pub fn utc_timestamp(time: SystemTime) -> String {
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let days = (seconds / 86_400) as i64;
    let of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day / 60 % 60,
        of_day % 60
    )
}

/// The time [`utc_timestamp`] wrote: `YYYY-MM-DDTHH:MM:SSZ`, optionally with
/// fractional seconds, which are dropped. `None` for anything else.
pub fn parse_utc_timestamp(text: &str) -> Option<SystemTime> {
    let text = text.strip_suffix('Z')?;
    let (date, time) = text.split_once('T')?;
    let time = time.split_once('.').map_or(time, |(whole, _)| whole);
    let number = |part: &str, digits: usize| -> Option<u64> {
        if part.len() != digits || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let mut date_parts = date.split('-');
    let year = number(date_parts.next()?, 4)?;
    let month = number(date_parts.next()?, 2)?;
    let day = number(date_parts.next()?, 2)?;
    let mut time_parts = time.split(':');
    let hour = number(time_parts.next()?, 2)?;
    let minute = number(time_parts.next()?, 2)?;
    let second = number(time_parts.next()?, 2)?;
    if date_parts.next().is_some() || time_parts.next().is_some() {
        return None;
    }
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let days = u64::try_from(days_from_civil(year as i64, month as u32, day as u32)).ok()?;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
}

/// A proleptic Gregorian date to days since 1970-01-01 (Howard Hinnant's
/// `days_from_civil`), the inverse of [`civil_from_days`].
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_index = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let day_of_year = (153 * month_index + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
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
    let month = (if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    }) as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replies::AgentReplies;
    #[cfg(unix)]
    use crate::replies::CheckedDelivery;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let directory = std::env::temp_dir().join(format!(
                "limpid-delivery-log-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&directory);
            fs::create_dir_all(&directory).unwrap();
            Self(directory)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn record(page: &str, error: Option<String>) -> DeliveryRecord {
        DeliveryRecord {
            at: "2026-11-28T21:04:11Z".into(),
            page: PathBuf::from(page),
            agent: Some("claude".into()),
            session_id: Some("session-1".into()),
            turn_ordinal: None,
            feedback_hash: "hash".into(),
            via: DeliveryVia::Command,
            socket: "absent".into(),
            error,
        }
    }

    fn agent_page(cache: &Path, stem: &str, feedback: Option<&str>) -> FeedbackPage {
        let markdown = cache.join(format!("{stem}.md"));
        fs::write(&markdown, "# Answer\n").unwrap();
        fs::write(
            cache.join(format!("{stem}.meta.json")),
            serde_json::to_vec(&serde_json::json!({
                "agent": "claude", "session_id": "session-1", "turn_spec": "0",
                "title": format!("Title of {stem}"),
            }))
            .unwrap(),
        )
        .unwrap();
        if let Some(text) = feedback {
            let mut saved = AgentReplies::default();
            saved.replies.insert("q1".into(), text.into());
            saved.save(&replies::sidecar_path(&markdown)).unwrap();
        }
        FeedbackPage {
            path: markdown,
            source: None,
            source_hash: None,
        }
    }

    #[cfg(unix)]
    fn send(request: &FeedbackPage, command: &str) -> CheckedDelivery {
        replies::deliver_changed_checked(
            request,
            "Answer",
            command,
            std::time::Duration::from_secs(1),
        )
        .unwrap()
    }

    #[test]
    fn should_format_utc_timestamps_when_given_known_instants() {
        let at = |seconds| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        assert_eq!(utc_timestamp(at(0)), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(at(951_782_400)), "2000-02-29T00:00:00Z");
        assert_eq!(utc_timestamp(at(1_795_900_000)), "2026-11-28T21:06:40Z");
    }

    /// Moves the page's saved feedback back to `at`, as if saved then.
    fn age_feedback(request: &FeedbackPage, at: SystemTime) {
        fs::File::options()
            .write(true)
            .open(replies::sidecar_path(&request.path))
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    fn days_ago(days: u64) -> SystemTime {
        SystemTime::now() - std::time::Duration::from_secs(days * 86_400)
    }

    #[test]
    fn should_parse_the_timestamps_it_writes_when_reading_them_back() {
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_795_900_000);
        assert_eq!(parse_utc_timestamp(&utc_timestamp(at)), Some(at));
        assert_eq!(
            parse_utc_timestamp("2000-02-29T00:00:00.250Z"),
            Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(951_782_400))
        );
        for bad in [
            "",
            "2026-11-28",
            "2026-11-28T21:04:11",
            "2026-13-01T00:00:00Z",
            "2026-11-28T24:00:00Z",
            "26-11-28T21:04:11Z",
            "2026-11-28T21:04:11+00:00",
            "2026-11-28T21:04:11:09Z",
            "1969-12-31T23:59:59Z",
        ] {
            assert_eq!(parse_utc_timestamp(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn should_hide_pages_with_old_feedback_and_no_delivery_attempt_when_listing_unsent() {
        let directory = TestDir::new("cutoff");
        let cutoff = days_ago(3);
        let old_untried = agent_page(&directory.0, "claude-old", Some("old"));
        age_feedback(&old_untried, days_ago(30));
        let old_tried = agent_page(&directory.0, "claude-tried", Some("tried"));
        write_last_delivery(
            &old_tried,
            &LastDelivery {
                at: "2026-11-01T00:00:00Z".into(),
                via: DeliveryVia::None,
                error: Some("reply command: gone".into()),
            },
        )
        .unwrap();
        age_feedback(&old_tried, days_ago(30));
        agent_page(&directory.0, "claude-new", Some("new"));

        let listed: Vec<PathBuf> = unsent_pages(&directory.0, Some(cutoff))
            .unwrap()
            .into_iter()
            .map(|page| page.page)
            .collect();

        assert_eq!(
            listed,
            [
                directory.0.join("claude-new.md"),
                directory.0.join("claude-tried.md"),
            ],
            "new feedback and pages with a delivery attempt stay, newest first"
        );
    }

    #[test]
    fn should_list_old_pages_when_all_is_given() {
        let directory = TestDir::new("all");
        let old = agent_page(&directory.0, "claude-old", Some("old"));
        age_feedback(&old, days_ago(400));

        let unsent = unsent_pages(&directory.0, None).unwrap();

        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0].page, directory.0.join("claude-old.md"));
    }

    #[test]
    fn should_write_the_cutoff_once_when_it_is_absent() {
        let directory = TestDir::new("since");
        let paths = Paths {
            data: Some(directory.0.join("data")),
            ..Paths::default()
        };
        let path = since_path(&paths).unwrap();
        assert!(!path.exists());

        let first = recording_since(&paths).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(parse_utc_timestamp(written.trim()), Some(first));
        let earlier = "2026-11-25T00:00:00Z\n";
        fs::write(&path, earlier).unwrap();
        let second = recording_since(&paths).unwrap();

        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            earlier,
            "never rewritten"
        );
        assert_eq!(parse_utc_timestamp(earlier.trim()), Some(second));
    }

    #[test]
    fn should_write_the_cutoff_on_the_first_log_append_when_it_is_absent() {
        let directory = TestDir::new("since-append");
        let request = agent_page(&directory.0, "claude-a", Some("yes"));
        let paths = Paths {
            data: Some(directory.0.join("data")),
            ..Paths::default()
        };
        let report = DeliveryReport {
            via: DeliveryVia::Command,
            socket_outcome: None,
            error: None,
            feedback_hash: "hash".into(),
        };

        record_attempt(&paths, &request, &report).unwrap();

        let written = fs::read_to_string(since_path(&paths).unwrap()).unwrap();
        assert!(parse_utc_timestamp(written.trim()).is_some(), "{written}");
    }

    #[test]
    fn should_hide_nothing_when_the_cutoff_file_is_unreadable_as_a_time() {
        let directory = TestDir::new("since-garbage");
        let paths = Paths {
            data: Some(directory.0.join("data")),
            ..Paths::default()
        };
        fs::create_dir_all(paths.data_dir().unwrap()).unwrap();
        fs::write(since_path(&paths).unwrap(), "yesterday-ish\n").unwrap();

        assert_eq!(recording_since(&paths).unwrap(), SystemTime::UNIX_EPOCH);
    }

    #[test]
    fn should_keep_log_lines_whole_when_two_processes_append_at_once() {
        let directory = TestDir::new("concurrent");
        let log = directory.0.join("data").join(LOG_FILE);
        let writers: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|writer| {
                let log = log.clone();
                std::thread::spawn(move || {
                    // Long lines make a torn write likely if appends were not atomic.
                    let error = Some(writer.repeat(3000));
                    for at in 0..300 {
                        append(&log, &record(&format!("/{writer}/{at}"), error.clone())).unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }

        let text = fs::read_to_string(&log).unwrap();
        let records: Vec<DeliveryRecord> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 600);
        for writer in ["a", "b"] {
            let pages: Vec<_> = records
                .iter()
                .filter(|record| record.page.starts_with(format!("/{writer}")))
                .map(|record| record.page.clone())
                .collect();
            let expected: Vec<_> = (0..300)
                .map(|at| PathBuf::from(format!("/{writer}/{at}")))
                .collect();
            assert_eq!(pages, expected, "each writer's lines stay in order");
        }
    }

    #[test]
    fn should_trim_the_log_to_the_newest_lines_when_it_passes_2_mb() {
        let directory = TestDir::new("trim");
        let log = directory.0.join(LOG_FILE);
        let mut text = String::new();
        let mut at = 0;
        while text.len() as u64 <= TRIM_ABOVE_BYTES {
            text.push_str(&serde_json::to_string(&record(&format!("/old/{at}"), None)).unwrap());
            text.push('\n');
            at += 1;
        }
        fs::write(&log, &text).unwrap();
        let written = at;

        append(&log, &record("/newest", None)).unwrap();

        let kept: Vec<DeliveryRecord> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            written > KEEP_LINES,
            "the fixture must exceed the line limit"
        );
        assert!(fs::metadata(&log).unwrap().len() <= TRIM_ABOVE_BYTES);
        assert!(kept.len() <= KEEP_LINES + 1);
        assert!(kept.len() > 1000, "trimming keeps a useful history");
        assert_eq!(kept.last().unwrap().page, PathBuf::from("/newest"));
        let oldest_kept = written + 1 - kept.len();
        assert_eq!(
            kept[0].page,
            PathBuf::from(format!("/old/{oldest_kept}")),
            "the kept lines are the newest, contiguous ones"
        );
    }

    #[test]
    fn should_not_trim_the_log_when_it_is_under_2_mb() {
        let directory = TestDir::new("small");
        let log = directory.0.join(LOG_FILE);
        for at in 0..10 {
            append(&log, &record(&format!("/{at}"), None)).unwrap();
        }

        assert!(!trim_if_large(&log).unwrap());
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 10);
    }

    #[test]
    fn should_drop_a_torn_final_line_when_trimming() {
        let directory = TestDir::new("torn");
        let log = directory.0.join(LOG_FILE);
        let line = serde_json::to_string(&record("/whole", None)).unwrap() + "\n";
        let mut text = line.repeat((TRIM_ABOVE_BYTES as usize / line.len()) + 2);
        text.push_str("{\"at\":\"torn");
        fs::write(&log, &text).unwrap();

        assert!(trim_if_large(&log).unwrap());
        let kept = fs::read_to_string(&log).unwrap();
        assert!(kept.ends_with('\n'));
        assert!(!kept.contains("torn"));
    }

    #[test]
    fn should_record_null_turn_ordinal_and_last_delivery_when_the_meta_lacks_turn_ordinal() {
        let directory = TestDir::new("ordinal");
        let request = agent_page(&directory.0, "claude-a", Some("yes"));
        let paths = Paths {
            data: Some(directory.0.join("data")),
            ..Paths::default()
        };
        let report = DeliveryReport {
            via: DeliveryVia::None,
            socket_outcome: Some(FeedbackOutcome::Uncertain("no answer".into())),
            error: Some("reply command: gone".into()),
            feedback_hash: "hash".into(),
        };

        record_attempt(&paths, &request, &report).unwrap();

        let log = fs::read_to_string(log_path(&paths).unwrap()).unwrap();
        let line: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
        assert!(line["turn_ordinal"].is_null());
        assert_eq!(line["socket"], "uncertain");
        assert_eq!(line["via"], "none");
        let meta = replies::page_meta(&request).unwrap();
        assert_eq!(meta[LAST_DELIVERY]["via"], "none");
        assert_eq!(meta[LAST_DELIVERY]["error"], "reply command: gone");
        assert_eq!(meta["title"], "Title of claude-a", "other fields survive");
    }

    #[test]
    fn should_list_a_page_in_unsent_when_its_feedback_hash_differs_from_delivered_hash() {
        let directory = TestDir::new("unsent");
        let request = agent_page(&directory.0, "claude-a", Some("yes"));
        agent_page(&directory.0, "claude-quiet", None);
        let report = DeliveryReport {
            via: DeliveryVia::None,
            socket_outcome: None,
            error: Some("reply command: gone".into()),
            feedback_hash: "hash".into(),
        };
        write_last_delivery(
            &request,
            &LastDelivery {
                at: "2026-11-28T21:04:11Z".into(),
                via: report.via,
                error: report.error.clone(),
            },
        )
        .unwrap();

        let unsent = unsent_pages(&directory.0, None).unwrap();

        assert_eq!(unsent.len(), 1, "a page without feedback is not unsent");
        assert_eq!(unsent[0].page, directory.0.join("claude-a.md"));
        assert_eq!(unsent[0].title, "Title of claude-a");
        assert_eq!(unsent[0].session_id.as_deref(), Some("session-1"));
        assert!(unsent[0].feedback_at.as_deref().unwrap().ends_with('Z'));
        assert_eq!(
            unsent[0].last_delivery.as_ref().unwrap().error.as_deref(),
            Some("reply command: gone")
        );
    }

    #[cfg(unix)]
    #[test]
    fn should_not_list_a_page_in_unsent_after_a_successful_delivery() {
        let directory = TestDir::new("delivered");
        let request = agent_page(&directory.0, "claude-a", Some("yes"));

        let sent = send(&request, "cat > /dev/null");

        assert!(matches!(sent, CheckedDelivery::Attempted(report) if report.delivered()));
        assert!(unsent_pages(&directory.0, None).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn should_list_a_page_in_unsent_when_feedback_changed_after_it_was_delivered() {
        let directory = TestDir::new("changed");
        let request = agent_page(&directory.0, "claude-a", Some("yes"));
        send(&request, "cat > /dev/null");
        let mut saved = AgentReplies::default();
        saved.replies.insert("q1".into(), "no, actually".into());
        saved.save(&replies::sidecar_path(&request.path)).unwrap();

        let unsent = unsent_pages(&directory.0, None).unwrap();

        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0].page, directory.0.join("claude-a.md"));
    }

    fn delivered_page(directory: &TestDir) -> (FeedbackPage, Paths) {
        let request = agent_page(&directory.0, "claude-a", Some("yes"));
        replies::record_delivered(&request).unwrap();
        assert!(replies::delivered_hash(&request).unwrap().is_some());
        let paths = Paths {
            data: Some(directory.0.join("data")),
            ..Paths::default()
        };
        (request, paths)
    }

    #[test]
    fn should_clear_delivered_hash_and_record_a_failed_last_delivery_when_undeliver_runs() {
        let directory = TestDir::new("undeliver");
        let (request, paths) = delivered_page(&directory);

        record_undelivered(
            &paths,
            &directory.0.join("claude-a.md"),
            "a hook refused it",
        )
        .unwrap();

        let meta = replies::page_meta(&request).unwrap();
        assert!(meta.get(replies::DELIVERED_HASH).is_none());
        let error = "agent dropped the prompt after queueing it: a hook refused it";
        assert_eq!(meta[LAST_DELIVERY]["via"], "none");
        assert_eq!(meta[LAST_DELIVERY]["error"], error);
        assert!(meta[LAST_DELIVERY]["at"].as_str().unwrap().ends_with('Z'));
        assert_eq!(meta["title"], "Title of claude-a", "other fields survive");
        let log = fs::read_to_string(log_path(&paths).unwrap()).unwrap();
        let lines: Vec<DeliveryRecord> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].page, directory.0.join("claude-a.md"));
        assert_eq!(lines[0].via, DeliveryVia::None);
        assert_eq!(lines[0].socket, "refused");
        assert_eq!(lines[0].error.as_deref(), Some(error));
        assert_eq!(lines[0].session_id.as_deref(), Some("session-1"));
        let saved = replies::saved_replies(&request).unwrap();
        assert_eq!(lines[0].feedback_hash, replies::feedback_hash(&saved));
    }

    #[test]
    fn should_list_the_page_in_unsent_after_undeliver() {
        let directory = TestDir::new("undeliver-unsent");
        let (request, paths) = delivered_page(&directory);
        assert!(unsent_pages(&directory.0, None).unwrap().is_empty());

        record_undelivered(&paths, &request.path, "interrupted").unwrap();

        let unsent = unsent_pages(&directory.0, None).unwrap();
        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0].page, directory.0.join("claude-a.md"));
        assert_eq!(
            unsent[0].last_delivery.as_ref().unwrap().error.as_deref(),
            Some("agent dropped the prompt after queueing it: interrupted")
        );
    }

    #[test]
    fn should_fail_with_a_plain_message_when_undeliver_names_a_page_without_meta() {
        let directory = TestDir::new("undeliver-no-meta");
        let page = directory.0.join("notes.md");
        fs::write(&page, "# Notes\n").unwrap();
        let paths = Paths {
            data: Some(directory.0.join("data")),
            ..Paths::default()
        };

        let error = record_undelivered(&paths, &page, "gone").unwrap_err();

        assert_eq!(
            error,
            format!(
                "{} is not an agent page: it needs a .md and a {}",
                page.display(),
                directory.0.join("notes.meta.json").display()
            )
        );
        assert!(!log_path(&paths).unwrap().exists(), "nothing is logged");
    }

    #[test]
    fn should_fail_with_a_plain_message_when_undeliver_names_a_missing_page() {
        let directory = TestDir::new("undeliver-missing");
        let paths = Paths {
            data: Some(directory.0.join("data")),
            ..Paths::default()
        };

        let error =
            record_undelivered(&paths, &directory.0.join("claude-gone.md"), "x").unwrap_err();

        assert!(error.contains("is not an agent page"), "{error}");
    }
}
