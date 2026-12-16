use crate::{doc::Mode, paths::Paths, recent};
use std::{
    io,
    path::{Path, PathBuf},
};

pub const MIN: f32 = 0.5;
pub const MAX: f32 = 3.0;

const DEFAULT_KEY: &str = "default";
const FILE_KEY: &str = "file";

fn usable(zoom: f32) -> bool {
    zoom.is_finite() && (MIN..=MAX).contains(&zoom)
}

pub fn zoom_file(paths: &Paths) -> Option<PathBuf> {
    Some(paths.data_dir()?.join("zoom"))
}

/// The key a page's zoom is remembered under, or `None` when it only shares
/// the default. Agent pages and anything under the cache directory are
/// throwaway per-session files, and a path with a tab or newline can't be
/// written to the state file.
pub fn file_key(paths: &Paths, path: &Path, mode: Mode) -> Option<PathBuf> {
    if mode != Mode::File {
        return None;
    }
    let canonical = limpid_platform::files::canonical(path).ok()?;
    let text = canonical.to_str()?;
    if text.contains(['\t', '\n', '\r']) {
        return None;
    }
    if let Some(cache) = paths.cache_dir() {
        let cache = limpid_platform::files::canonical(&cache).unwrap_or(cache);
        if canonical.starts_with(cache) {
            return None;
        }
    }
    Some(canonical)
}

/// Remembered zooms: a default for pages with no entry of their own, and
/// per-file entries kept most recently changed first.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ZoomState {
    pub default: Option<f32>,
    pub files: Vec<(PathBuf, f32)>,
}

impl ZoomState {
    /// Reads the state file; a missing file, malformed or unusable lines,
    /// duplicate files (the first wins) and entries past the cap are ignored.
    pub fn load(paths: &Paths) -> Self {
        Self::read(paths).unwrap_or_default()
    }

    /// [`ZoomState::load`], but a file that exists and cannot be read is an
    /// error, so a save never replaces state it could not see.
    pub fn read(paths: &Paths) -> io::Result<Self> {
        let Some(file) = zoom_file(paths) else {
            return Ok(Self::default());
        };
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let mut state = Self::default();
        for line in text.lines() {
            let mut fields = line.splitn(3, '\t');
            match (fields.next(), fields.next(), fields.next()) {
                (Some(DEFAULT_KEY), Some(value), None) => {
                    if state.default.is_none() {
                        state.default = parse(value);
                    }
                }
                (Some(FILE_KEY), Some(value), Some(path)) => {
                    let Some(zoom) = parse(value) else {
                        continue;
                    };
                    let path = PathBuf::from(path);
                    if path.as_os_str().is_empty()
                        || state.files.len() >= recent::LIMIT
                        || state.files.iter().any(|(known, _)| *known == path)
                    {
                        continue;
                    }
                    state.files.push((path, zoom));
                }
                _ => {}
            }
        }
        Ok(state)
    }

    /// The file's own zoom, else the default.
    pub fn zoom_for(&self, path: Option<&Path>) -> Option<f32> {
        let own = path.and_then(|path| {
            self.files
                .iter()
                .find(|(known, _)| known == path)
                .map(|(_, zoom)| *zoom)
        });
        own.or(self.default)
    }

    /// Sets the default and, given a file, moves its entry to the front.
    pub fn set(&mut self, path: Option<&Path>, zoom: f32) {
        self.default = Some(zoom);
        let Some(path) = path else {
            return;
        };
        self.files.retain(|(known, _)| known != path);
        self.files.insert(0, (path.to_path_buf(), zoom));
        self.files.truncate(recent::LIMIT);
    }

    fn render(&self) -> String {
        let mut text = String::new();
        if let Some(zoom) = self.default {
            text.push_str(&format!("{DEFAULT_KEY}\t{zoom:.2}\n"));
        }
        for (path, zoom) in &self.files {
            if let Some(path) = path.to_str() {
                text.push_str(&format!("{FILE_KEY}\t{zoom:.2}\t{path}\n"));
            }
        }
        text
    }
}

fn parse(value: &str) -> Option<f32> {
    value
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|zoom| usable(*zoom))
}

pub fn save(paths: &Paths, state: &ZoomState) -> io::Result<()> {
    let Some(file) = zoom_file(paths) else {
        return Ok(());
    };
    let Some(dir) = file.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(dir)?;
    // The thread id keeps saves from different threads of one process apart.
    let temporary = dir.join(format!(
        ".zoom-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&temporary, state.render())?;
    std::fs::rename(temporary, file)
}

/// Records a zoom change for a page: read the current file, apply the change
/// and write it back. An exclusive lock on `zoom.lock` beside the state file
/// holds for the whole read-modify-write, so two windows (in one process or
/// several) zooming at once both keep their entries.
pub fn remember(paths: &Paths, path: Option<&Path>, zoom: f32) -> io::Result<()> {
    let Some(file) = zoom_file(paths) else {
        return Ok(());
    };
    let Some(dir) = file.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(dir)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("zoom.lock"))?;
    lock.lock()?;
    let mut state = ZoomState::read(paths)?;
    state.set(path, zoom);
    save(paths, &state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("limpid-zoom-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn paths(dir: &Path) -> Paths {
        Paths {
            data: Some(dir.to_path_buf()),
            ..Paths::default()
        }
    }

    fn write_state(paths: &Paths, text: &str) {
        let file = zoom_file(paths).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    fn state_text(paths: &Paths) -> String {
        std::fs::read_to_string(zoom_file(paths).unwrap()).unwrap()
    }

    #[test]
    fn should_start_a_file_at_its_own_zoom_when_it_has_one() {
        let state = ZoomState {
            default: Some(1.2),
            files: vec![(PathBuf::from("/a.md"), 1.8)],
        };
        assert_eq!(state.zoom_for(Some(Path::new("/a.md"))), Some(1.8));
    }

    #[test]
    fn should_fall_back_to_the_default_when_the_file_has_no_entry() {
        let state = ZoomState {
            default: Some(1.2),
            files: vec![(PathBuf::from("/a.md"), 1.8)],
        };
        assert_eq!(state.zoom_for(Some(Path::new("/b.md"))), Some(1.2));
        assert_eq!(state.zoom_for(None), Some(1.2));
    }

    #[test]
    fn should_find_no_zoom_when_there_is_neither_entry_nor_default() {
        let state = ZoomState::default();
        assert_eq!(state.zoom_for(Some(Path::new("/a.md"))), None);
        assert_eq!(state.zoom_for(None), None);
    }

    #[test]
    fn should_update_both_default_and_file_entry_when_setting_a_files_zoom() {
        let mut state = ZoomState::default();
        state.set(Some(Path::new("/a.md")), 1.5);
        assert_eq!(state.default, Some(1.5));
        assert_eq!(state.files, vec![(PathBuf::from("/a.md"), 1.5)]);
    }

    #[test]
    fn should_update_only_the_default_when_path_is_none() {
        let mut state = ZoomState {
            default: Some(1.0),
            files: vec![(PathBuf::from("/a.md"), 1.8)],
        };
        state.set(None, 0.7);
        assert_eq!(state.default, Some(0.7));
        assert_eq!(state.files, vec![(PathBuf::from("/a.md"), 1.8)]);
    }

    #[test]
    fn should_move_a_re_zoomed_file_to_the_front_when_set() {
        let mut state = ZoomState::default();
        state.set(Some(Path::new("/a.md")), 1.1);
        state.set(Some(Path::new("/b.md")), 1.2);
        state.set(Some(Path::new("/a.md")), 1.3);
        assert_eq!(
            state.files,
            vec![(PathBuf::from("/a.md"), 1.3), (PathBuf::from("/b.md"), 1.2)]
        );
    }

    #[test]
    fn should_drop_the_oldest_entries_when_past_the_cap() {
        let mut state = ZoomState::default();
        for at in 0..(recent::LIMIT + 5) {
            state.set(Some(Path::new(&format!("/{at}.md"))), 1.5);
        }
        assert_eq!(state.files.len(), recent::LIMIT);
        assert_eq!(
            state.files[0].0,
            PathBuf::from(format!("/{}.md", recent::LIMIT + 4))
        );
        for at in 0..5 {
            assert_eq!(
                state.zoom_for(Some(Path::new(&format!("/{at}.md")))),
                Some(1.5)
            );
        }
        state.default = None;
        for at in 0..5 {
            assert_eq!(state.zoom_for(Some(Path::new(&format!("/{at}.md")))), None);
        }
    }

    #[test]
    fn should_ignore_malformed_lines_bad_values_and_duplicates_when_loading() {
        let dir = scratch("ignore");
        let paths = paths(&dir);
        write_state(
            &paths,
            "future\t3\nnonsense\nfile\t1.8\nfile\tabc\t/bad.md\nfile\t9\t/big.md\n\
             file\tNaN\t/nan.md\nfile\t1.6\t\nfile\t1.7\t/a b.md\nfile\t0.8\t/a b.md\n\
             default\tabc\ndefault\t1.25\ndefault\t1.5\nfile\t1.1\t/c.md\n",
        );
        let state = ZoomState::load(&paths);
        assert_eq!(state.default, Some(1.25));
        assert_eq!(
            state.files,
            vec![
                (PathBuf::from("/a b.md"), 1.7),
                (PathBuf::from("/c.md"), 1.1)
            ]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_ignore_entries_past_the_cap_when_loading() {
        let dir = scratch("overcap");
        let paths = paths(&dir);
        let mut text = String::new();
        for at in 0..(recent::LIMIT + 5) {
            text.push_str(&format!("file\t1.50\t/{at}.md\n"));
        }
        write_state(&paths, &text);
        let state = ZoomState::load(&paths);
        assert_eq!(state.files.len(), recent::LIMIT);
        assert_eq!(state.files[0].0, PathBuf::from("/0.md"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_preserve_order_and_values_when_round_tripping() {
        let dir = scratch("round");
        let paths = paths(&dir);
        let mut state = ZoomState::default();
        state.set(Some(Path::new("/a b.md")), 1.4);
        state.set(Some(Path::new("/c.md")), 0.7);
        save(&paths, &state).unwrap();
        assert_eq!(
            state_text(&paths),
            "default\t0.70\nfile\t0.70\t/c.md\nfile\t1.40\t/a b.md\n"
        );
        assert_eq!(ZoomState::load(&paths), state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_load_a_file_written_by_the_default_only_format() {
        let dir = scratch("legacy");
        let paths = paths(&dir);
        write_state(&paths, "default\t1.40\n");
        let state = ZoomState::load(&paths);
        assert_eq!(state.default, Some(1.4));
        assert!(state.files.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_load_nothing_when_the_file_is_missing() {
        let dir = scratch("missing");
        assert_eq!(ZoomState::load(&paths(&dir)), ZoomState::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_file_entries_when_remembering_a_default_only_change() {
        let dir = scratch("remember");
        let paths = paths(&dir);
        write_state(&paths, "default\t1.00\nfile\t1.80\t/a.md\n");
        remember(&paths, None, 1.5).unwrap();
        assert_eq!(state_text(&paths), "default\t1.50\nfile\t1.80\t/a.md\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_do_nothing_when_there_is_no_data_dir() {
        let paths = Paths::default();
        assert_eq!(ZoomState::load(&paths), ZoomState::default());
        assert!(remember(&paths, Some(Path::new("/a.md")), 1.5).is_ok());
    }

    fn keyed(name: &str) -> (PathBuf, Paths, PathBuf) {
        let dir = scratch(name);
        let cache = dir.join("cache");
        std::fs::create_dir_all(cache.join("limpid")).unwrap();
        let paths = Paths {
            cache: Some(cache),
            ..paths(&dir)
        };
        let page = dir.join("page.md");
        std::fs::write(&page, "# hi\n").unwrap();
        (dir, paths, page)
    }

    #[test]
    fn should_key_the_canonical_path_when_a_normal_file_is_opened() {
        let (dir, paths, page) = keyed("key");
        let key = file_key(&paths, &page, Mode::File);
        assert_eq!(key, Some(limpid_platform::files::canonical(&page).unwrap()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_not_key_when_the_mode_is_agent() {
        let (dir, paths, page) = keyed("agent");
        assert_eq!(file_key(&paths, &page, Mode::Agent), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_not_key_when_the_path_is_under_the_cache_dir() {
        let (dir, paths, _) = keyed("cache");
        let cached = paths.cache_dir().unwrap().join("session.md");
        std::fs::write(&cached, "x").unwrap();
        assert_eq!(file_key(&paths, &cached, Mode::File), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_not_key_when_the_path_does_not_exist() {
        let (dir, paths, _) = keyed("nonexistent");
        assert_eq!(file_key(&paths, &dir.join("nope.md"), Mode::File), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_not_key_when_the_path_contains_a_tab_or_newline() {
        let (dir, paths, _) = keyed("tab");
        for name in ["a\tb.md", "a\nb.md"] {
            let odd = dir.join(name);
            if cfg!(windows) {
                // Windows cannot hold such a name, so there is no file to key.
                eprintln!("skipped {name:?}: Windows file names cannot hold control characters");
                assert_eq!(file_key(&paths, &odd, Mode::File), None, "{name:?}");
                continue;
            }
            std::fs::write(&odd, "x").unwrap();
            assert_eq!(file_key(&paths, &odd, Mode::File), None, "{name:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_refuse_to_save_when_the_state_file_exists_but_cannot_be_read() {
        let dir = scratch("unreadable");
        let paths = paths(&dir);
        let file = zoom_file(&paths).unwrap();
        std::fs::create_dir_all(&file).unwrap();
        assert!(ZoomState::read(&paths).is_err());
        assert_eq!(ZoomState::load(&paths), ZoomState::default());
        assert!(remember(&paths, None, 1.4).is_err());
        assert!(file.is_dir());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_keep_every_files_entry_when_many_windows_zoom_at_once() {
        let dir = scratch("concurrent");
        let paths = paths(&dir);
        let workers: Vec<_> = (0..16)
            .map(|at| {
                let paths = paths.clone();
                let page = dir.join(format!("{at}.md"));
                std::thread::spawn(move || {
                    for _ in 0..10 {
                        remember(&paths, Some(&page), 1.5).unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let state = ZoomState::load(&paths);
        assert_eq!(state.files.len(), 16);
        assert_eq!(state.default, Some(1.5));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
