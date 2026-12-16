//! The recently used files, newest first, in two lists under the data dir:
//! `recent` for real files and `recent-pages` for pages in the cache dir
//! (agent pages and the like), so a run of `/read`s never pushes a real file
//! off. Each line is `<unix_ms>\t<path>`; a bare path, the old format, loads
//! with a time of 0.
//!
//! An agent page has one key, its `.md`, whichever of its files was named.
//! Writes take an exclusive lock on `recent.lock`, keep entries whose file is
//! missing for now, and replace each list with an atomic rename.

use crate::paths::Paths;
use std::{
    fs::{File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How many files other lists sized like the old recents keep (see `zoom`).
pub const LIMIT: usize = 50;
/// How many real files `recent` keeps.
pub const FILES_LIMIT: usize = 200;
/// How many cache pages `recent-pages` keeps; agent pages past this many are
/// pruned from the cache anyway.
pub const PAGES_LIMIT: usize = 500;

/// A missing entry is dropped once it is this old by its own time.
const MISSING_KEEP_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// How long a write waits for another process's write to finish.
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_POLL: Duration = Duration::from_millis(5);

const EXTENSIONS: &[&str] = &["md", "markdown", "mdown", "mkdn"];
const AGENT_PREFIXES: &[&str] = &["claude-", "codex-", "pi-", "opencode-"];
const AGENT_SUFFIXES: &[&str] = &[".meta.json", ".md"];

/// Set by [`enable_touch`]; see [`touch`].
static TOUCH_ENABLED: AtomicBool = AtomicBool::new(false);
static TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn is_openable(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            EXTENSIONS
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
}

/// The list of real files.
pub fn recent_file(paths: &Paths) -> Option<PathBuf> {
    Some(paths.data_dir()?.join("recent"))
}

/// The list of pages in the cache dir.
pub fn pages_file(paths: &Paths) -> Option<PathBuf> {
    Some(paths.data_dir()?.join("recent-pages"))
}

pub fn lock_file(paths: &Paths) -> Option<PathBuf> {
    Some(paths.data_dir()?.join("recent.lock"))
}

/// The key `path` is listed under: an agent page's `.md` for any of its
/// files, else `path` itself. `path` should be canonical.
pub fn key(paths: &Paths, path: &Path) -> PathBuf {
    agent_page_key(cache_dir(paths).as_deref(), path).unwrap_or_else(|| path.to_path_buf())
}

/// Both lists merged, most recently used first, without the entries whose
/// file is missing right now (they stay in the lists and show again once
/// their file is back).
pub fn load(paths: &Paths) -> Vec<PathBuf> {
    let mut entries = read_entries(paths, cache_dir(paths).as_deref());
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.at_ms));
    entries
        .into_iter()
        .map(|entry| entry.path)
        .filter(|path| path.is_file())
        .collect()
}

/// Let [`touch`] write in this process. Only a viewer binary calls this, at
/// startup, so library code run by tests never touches the user's list.
pub fn enable_touch() {
    TOUCH_ENABLED.store(true, Ordering::Relaxed);
}

/// Record that `path` was opened just now.
pub fn record(paths: &Paths, path: &Path) -> io::Result<()> {
    use_now(paths, path, LOCK_WAIT).map(|_| ())
}

/// Record that `path` was used just now: its feedback was saved, its buffer
/// became current, or it closed. Does nothing until [`enable_touch`] runs, so
/// library code run by tests leaves the user's list alone.
pub fn touch(paths: &Paths, path: &Path) -> io::Result<()> {
    if !TOUCH_ENABLED.load(Ordering::Relaxed) {
        return Ok(());
    }
    use_now(paths, path, LOCK_WAIT).map(|_| ())
}

/// [`touch`], reporting a failure on stderr: for callers on the event loop
/// that have nowhere better to put it.
pub fn touch_or_log(paths: &Paths, path: &Path) {
    if let Err(error) = touch(paths, path) {
        eprintln!("limpid: could not update recent files: {error}");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Written {
    Yes,
    /// Not a file that belongs in the lists.
    Ignored,
    /// Another write held the lock past the wait.
    LockTimeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    at_ms: u64,
    path: PathBuf,
}

fn cache_dir(paths: &Paths) -> Option<PathBuf> {
    let dir = paths.cache_dir()?;
    Some(limpid_platform::files::canonical(&dir).unwrap_or(dir))
}

fn agent_page_key(cache: Option<&Path>, path: &Path) -> Option<PathBuf> {
    let cache = cache?;
    if path.parent()? != cache {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if !AGENT_PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
        return None;
    }
    let stem = AGENT_SUFFIXES
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))?;
    Some(cache.join(format!("{stem}.md")))
}

fn in_cache(cache: Option<&Path>, path: &Path) -> bool {
    cache.is_some_and(|cache| path.starts_with(cache))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_line(line: &str) -> Option<Entry> {
    if line.is_empty() {
        return None;
    }
    if let Some((at, path)) = line.split_once('\t')
        && let Ok(at_ms) = at.parse::<u64>()
        && !path.is_empty()
    {
        return Some(Entry {
            at_ms,
            path: PathBuf::from(path),
        });
    }
    Some(Entry {
        at_ms: 0,
        path: PathBuf::from(line),
    })
}

/// Every entry of both lists, keyed, openable and once each (the newest time
/// wins), in file order: `recent` first, then `recent-pages`. Missing files
/// are kept.
fn read_entries(paths: &Paths, cache: Option<&Path>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    for file in [recent_file(paths), pages_file(paths)]
        .into_iter()
        .flatten()
    {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        for entry in text.lines().filter_map(parse_line) {
            let path = agent_page_key(cache, &entry.path).unwrap_or(entry.path);
            if !is_openable(&path) {
                continue;
            }
            match entries.iter_mut().find(|known| known.path == path) {
                Some(known) => known.at_ms = known.at_ms.max(entry.at_ms),
                None => entries.push(Entry {
                    at_ms: entry.at_ms,
                    path,
                }),
            }
        }
    }
    entries
}

/// Give entries of the old format (time 0) times just below every timed
/// entry, in their listed order, so they keep their place and their 30 days.
fn stamp_untimed(entries: &mut [Entry], now: u64) {
    let oldest_timed = entries
        .iter()
        .map(|entry| entry.at_ms)
        .filter(|&at| at > 0)
        .min()
        .unwrap_or(now)
        .min(now);
    let mut next = oldest_timed;
    for entry in entries.iter_mut().filter(|entry| entry.at_ms == 0) {
        next = next.saturating_sub(1);
        entry.at_ms = next;
    }
}

fn use_now(paths: &Paths, path: &Path, wait: Duration) -> io::Result<Written> {
    if !path.is_file() {
        return Ok(Written::Ignored);
    }
    let cache = cache_dir(paths);
    let canonical = limpid_platform::files::canonical(path)?;
    let path = agent_page_key(cache.as_deref(), &canonical).unwrap_or(canonical);
    if !is_openable(&path) {
        return Ok(Written::Ignored);
    }
    let (Some(lock_path), Some(files_path), Some(pages_path)) =
        (lock_file(paths), recent_file(paths), pages_file(paths))
    else {
        return Ok(Written::Ignored);
    };
    let Some(dir) = lock_path.parent() else {
        return Ok(Written::Ignored);
    };
    std::fs::create_dir_all(dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    if !lock_within(&lock, wait)? {
        eprintln!(
            "limpid: recent files are locked by another write; skipped recording {}",
            path.display()
        );
        return Ok(Written::LockTimeout);
    }

    let now = now_ms();
    let mut entries = read_entries(paths, cache.as_deref());
    stamp_untimed(&mut entries, now);
    let newest = entries.iter().map(|entry| entry.at_ms).max().unwrap_or(0);
    entries.retain(|entry| entry.path != path);
    entries.insert(
        0,
        Entry {
            at_ms: now.max(newest + 1),
            path,
        },
    );
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.at_ms));
    let (pages, files): (Vec<Entry>, Vec<Entry>) = entries
        .into_iter()
        .partition(|entry| in_cache(cache.as_deref(), &entry.path));
    write_list(&files_path, &prune(files, FILES_LIMIT, now))?;
    write_list(&pages_path, &prune(pages, PAGES_LIMIT, now))?;
    drop(lock);
    Ok(Written::Yes)
}

/// Whether the lock was taken before `wait` ran out.
fn lock_within(lock: &File, wait: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + wait;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(LOCK_POLL);
    }
}

/// Keep the newest `limit` entries, less those missing for 30 days.
fn prune(mut entries: Vec<Entry>, limit: usize, now: u64) -> Vec<Entry> {
    entries
        .retain(|entry| now.saturating_sub(entry.at_ms) < MISSING_KEEP_MS || entry.path.is_file());
    entries.truncate(limit);
    entries
}

fn write_list(file: &Path, entries: &[Entry]) -> io::Result<()> {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else {
        return Ok(());
    };
    let temporary = dir.join(format!(
        ".{}-{}-{}",
        name.to_string_lossy(),
        std::process::id(),
        TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut text = String::new();
    for entry in entries {
        text.push_str(&entry.at_ms.to_string());
        text.push('\t');
        text.push_str(&entry.path.to_string_lossy());
        text.push('\n');
    }
    std::fs::write(&temporary, text)?;
    std::fs::rename(temporary, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("limpid-recent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        limpid_platform::files::canonical(&dir).unwrap()
    }

    fn paths(dir: &Path) -> Paths {
        Paths {
            data: Some(dir.join("data")),
            cache: Some(dir.join("cache")),
            ..Paths::default()
        }
    }

    fn page(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "x").unwrap();
        limpid_platform::files::canonical(&path).unwrap()
    }

    /// An agent page's two files in the cache dir; returns the `.md`.
    fn agent_page(paths: &Paths, stem: &str) -> PathBuf {
        let cache = paths.cache_dir().unwrap();
        page(&cache, &format!("{stem}.meta.json"));
        page(&cache, &format!("{stem}.md"))
    }

    fn raw(file: &Path) -> Vec<Entry> {
        std::fs::read_to_string(file)
            .unwrap_or_default()
            .lines()
            .filter_map(parse_line)
            .collect()
    }

    fn raw_paths(file: &Path) -> Vec<PathBuf> {
        raw(file).into_iter().map(|entry| entry.path).collect()
    }

    fn write_raw(file: &Path, lines: &[String]) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, lines.join("\n") + "\n").unwrap();
    }

    #[test]
    fn should_recognise_only_document_extensions() {
        for name in ["a.md", "a.MD", "a.markdown", "a.mdown", "a.mkdn"] {
            assert!(is_openable(Path::new(name)), "{name}");
        }
        for name in ["a.rs", "a.txt", "a", "a.html", "a.HTM"] {
            assert!(!is_openable(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn should_list_newest_first_and_remove_duplicates() {
        let dir = scratch("order");
        let paths = paths(&dir);
        let first = page(&dir, "first.md");
        let second = page(&dir, "second.md");
        record(&paths, &first).unwrap();
        record(&paths, &second).unwrap();
        record(&paths, &first).unwrap();
        assert_eq!(load(&paths), vec![first, second]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_ignore_files_that_are_gone_or_not_openable() {
        let dir = scratch("filter");
        let paths = paths(&dir);
        let markdown = page(&dir, "page.md");
        let other = page(&dir, "other.txt");
        write_raw(
            &recent_file(&paths).unwrap(),
            &[
                markdown.display().to_string(),
                other.display().to_string(),
                markdown.display().to_string(),
            ],
        );
        std::fs::remove_file(&markdown).unwrap();
        assert!(load(&paths).is_empty());
        record(&paths, &other).unwrap();
        assert!(load(&paths).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_no_more_than_the_limit_when_more_files_are_recorded() {
        let dir = scratch("limit");
        let paths = paths(&dir);
        for at in 0..(FILES_LIMIT + 5) {
            let path = page(&dir, &format!("{at}.md"));
            record(&paths, &path).unwrap();
        }
        let listed = load(&paths);
        assert_eq!(listed.len(), FILES_LIMIT);
        assert_eq!(listed[0], dir.join(format!("{}.md", FILES_LIMIT + 4)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_a_real_file_in_recents_when_100_agent_pages_are_recorded_after_it() {
        let dir = scratch("separate");
        let paths = paths(&dir);
        let file = page(&dir, "notes.md");
        record(&paths, &file).unwrap();
        for at in 0..100 {
            let md = agent_page(&paths, &format!("claude-{at:04}"));
            record(&paths, &md).unwrap();
        }
        let listed = load(&paths);
        assert!(listed.contains(&file));
        assert_eq!(listed.len(), 101);
        assert_eq!(raw_paths(&recent_file(&paths).unwrap()), vec![file]);
        assert_eq!(raw(&pages_file(&paths).unwrap()).len(), 100);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_no_more_than_the_pages_limit_when_more_pages_are_recorded() {
        let dir = scratch("pages-limit");
        let paths = paths(&dir);
        let file = page(&dir, "notes.md");
        record(&paths, &file).unwrap();
        for at in 0..(PAGES_LIMIT + 3) {
            let md = agent_page(&paths, &format!("codex-{at:04}"));
            record(&paths, &md).unwrap();
        }
        assert_eq!(raw(&pages_file(&paths).unwrap()).len(), PAGES_LIMIT);
        assert!(load(&paths).contains(&file));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_record_an_agent_page_once_when_its_md_and_meta_are_both_recorded() {
        let dir = scratch("one-key");
        let paths = paths(&dir);
        let md = agent_page(&paths, "claude-abc");
        record(&paths, &md).unwrap();
        record(&paths, &md.with_extension("meta.json")).unwrap();
        assert_eq!(load(&paths), vec![md.clone()]);
        assert_eq!(raw_paths(&pages_file(&paths).unwrap()), vec![md]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_a_file_named_like_an_agent_page_as_itself_when_it_is_outside_the_cache() {
        let dir = scratch("not-agent");
        let paths = paths(&dir);
        let markdown = page(&dir, "claude-notes.md");
        page(&dir, "claude-notes.meta.json");
        record(&paths, &markdown).unwrap();
        assert_eq!(load(&paths), vec![markdown.clone()]);
        assert_eq!(raw_paths(&recent_file(&paths).unwrap()), vec![markdown]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_key_any_agent_file_to_its_md_when_it_sits_in_the_cache() {
        let dir = scratch("key");
        let paths = paths(&dir);
        let cache = cache_dir(&paths).unwrap();
        for prefix in AGENT_PREFIXES {
            let md = cache.join(format!("{prefix}x.md"));
            for name in [format!("{prefix}x.md"), format!("{prefix}x.meta.json")] {
                assert_eq!(key(&paths, &cache.join(&name)), md, "{name}");
            }
        }
        for name in ["stdin-1.md", "claude-x-index.json", "page-1.md"] {
            assert_eq!(key(&paths, &cache.join(name)), cache.join(name), "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_not_write_when_touch_runs_before_enable_touch_and_after_a_record() {
        // The flag is process-wide; this runs in its own process via a child.
        if std::env::var_os("LIMPID_TOUCH_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "recent::tests::should_not_write_when_touch_runs_before_enable_touch_and_after_a_record", "--test-threads=1"])
                .env("LIMPID_TOUCH_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let dir = scratch("untouched");
        let paths = paths(&dir);
        let first = page(&dir, "first.md");
        let second = page(&dir, "second.md");
        record(&paths, &first).unwrap();
        record(&paths, &second).unwrap();
        touch(&paths, &first).unwrap();
        assert_eq!(load(&paths), vec![second, first]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_move_a_file_to_the_top_when_it_is_touched() {
        // Feedback saved, a buffer current again, a window closed: all `touch`.
        let dir = scratch("touch");
        let paths = paths(&dir);
        let old = page(&dir, "old.md");
        let md = agent_page(&paths, "claude-touch");
        let newer = page(&dir, "newer.md");
        enable_touch();
        record(&paths, &old).unwrap();
        record(&paths, &md).unwrap();
        record(&paths, &newer).unwrap();
        touch(&paths, &old).unwrap();
        assert_eq!(load(&paths)[0], old);
        touch(&paths, &md).unwrap();
        assert_eq!(load(&paths), vec![md, old, newer]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_an_entry_whose_file_is_briefly_missing_during_a_record() {
        let dir = scratch("briefly");
        let paths = paths(&dir);
        let edited = page(&dir, "edited.md");
        let other = page(&dir, "other.md");
        record(&paths, &edited).unwrap();
        std::fs::remove_file(&edited).unwrap();
        record(&paths, &other).unwrap();
        assert_eq!(load(&paths), vec![other.clone()]);
        std::fs::write(&edited, "back").unwrap();
        assert_eq!(load(&paths), vec![other, edited]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_hide_a_missing_file_from_the_picker_but_show_it_again_once_it_returns() {
        let dir = scratch("hide");
        let paths = paths(&dir);
        let file = page(&dir, "file.md");
        record(&paths, &file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(load(&paths).is_empty());
        std::fs::write(&file, "x").unwrap();
        assert_eq!(load(&paths), vec![file]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_drop_a_missing_entry_after_30_days() {
        let dir = scratch("expire");
        let paths = paths(&dir);
        let now = now_ms();
        let fresh_missing = dir.join("fresh.md");
        let stale_missing = dir.join("stale.md");
        let stale_present = page(&dir, "older.md");
        let present = page(&dir, "present.md");
        write_raw(
            &recent_file(&paths).unwrap(),
            &[
                format!("{}\t{}", now - 1000, fresh_missing.display()),
                format!(
                    "{}\t{}",
                    now - MISSING_KEEP_MS - 1000,
                    stale_missing.display()
                ),
                format!(
                    "{}\t{}",
                    now - MISSING_KEEP_MS - 2000,
                    stale_present.display()
                ),
            ],
        );
        record(&paths, &present).unwrap();
        assert_eq!(
            raw_paths(&recent_file(&paths).unwrap()),
            vec![present, fresh_missing, stale_present]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_both_entries_when_two_processes_record_different_files_at_once() {
        let dir = scratch("race");
        let mut files = Vec::new();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let workers: Vec<_> = (0..2)
            .map(|worker| {
                let names: Vec<PathBuf> = (0..50)
                    .map(|at| page(&dir, &format!("w{worker}-{at}.md")))
                    .collect();
                files.extend(names.clone());
                // Each worker has its own `Paths` and its own lock handle.
                let paths = paths(&dir);
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for name in names {
                        record(&paths, &name).unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let listed = load(&paths(&dir));
        assert_eq!(listed.len(), 100);
        for file in &files {
            assert!(listed.contains(file), "{}", file.display());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_not_collide_temp_files_when_one_process_records_twice_concurrently() {
        let dir = scratch("temporary");
        let paths = std::sync::Arc::new(paths(&dir));
        let first = page(&dir, "first.md");
        let second = page(&dir, "second.md");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let workers: Vec<_> = [first.clone(), second.clone()]
            .into_iter()
            .map(|file| {
                let paths = paths.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..20 {
                        record(&paths, &file).unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let mut listed = load(&paths);
        listed.sort();
        assert_eq!(listed, vec![first, second]);
        let leftovers: Vec<_> = std::fs::read_dir(paths.data_dir().unwrap())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(leftovers.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_load_the_old_bare_path_format_and_migrate_it_into_two_lists() {
        let dir = scratch("migrate");
        let paths = paths(&dir);
        let notes = page(&dir, "notes.md");
        let first = agent_page(&paths, "claude-first");
        let plan = page(&dir, "plan.md");
        let second = agent_page(&paths, "pi-second");
        let gone = dir.join("gone.md");
        let stdin = page(&paths.cache_dir().unwrap(), "stdin-1.md");
        // Newest first, as the old `record` wrote it, with one page twice.
        write_raw(
            &recent_file(&paths).unwrap(),
            &[
                first.with_extension("md").display().to_string(),
                notes.display().to_string(),
                first.display().to_string(),
                second.display().to_string(),
                gone.display().to_string(),
                plan.display().to_string(),
                stdin.display().to_string(),
            ],
        );
        let before = vec![
            first.clone(),
            notes.clone(),
            second.clone(),
            plan.clone(),
            stdin.clone(),
        ];
        assert_eq!(load(&paths), before);

        let other = page(&dir, "other.md");
        record(&paths, &other).unwrap();
        let mut after = vec![other.clone()];
        after.extend(before);
        assert_eq!(load(&paths), after);
        assert_eq!(
            raw_paths(&recent_file(&paths).unwrap()),
            vec![other, notes, gone, plan]
        );
        assert_eq!(
            raw_paths(&pages_file(&paths).unwrap()),
            vec![first, second, stdin]
        );
        assert!(
            raw(&recent_file(&paths).unwrap())
                .iter()
                .all(|entry| entry.at_ms > 0)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_skip_the_write_and_log_when_the_lock_is_held_past_the_timeout() {
        let dir = scratch("locked");
        let paths = paths(&dir);
        let first = page(&dir, "first.md");
        let second = page(&dir, "second.md");
        record(&paths, &first).unwrap();
        let held = File::create(lock_file(&paths).unwrap()).unwrap();
        held.lock().unwrap();
        let started = Instant::now();
        let written = use_now(&paths, &second, Duration::from_millis(100)).unwrap();
        assert_eq!(written, Written::LockTimeout);
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert_eq!(load(&paths), vec![first.clone()]);
        held.unlock().unwrap();
        assert_eq!(
            use_now(&paths, &second, Duration::from_millis(100)).unwrap(),
            Written::Yes
        );
        assert_eq!(load(&paths), vec![second, first]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_read_a_timed_line_and_treat_a_bare_or_malformed_line_as_a_path() {
        assert_eq!(
            parse_line("12\t/a.md"),
            Some(Entry {
                at_ms: 12,
                path: "/a.md".into()
            })
        );
        assert_eq!(
            parse_line("/a.md"),
            Some(Entry {
                at_ms: 0,
                path: "/a.md".into()
            })
        );
        assert_eq!(
            parse_line("x\t/a.md"),
            Some(Entry {
                at_ms: 0,
                path: "x\t/a.md".into()
            })
        );
        assert_eq!(parse_line(""), None);
    }
}
