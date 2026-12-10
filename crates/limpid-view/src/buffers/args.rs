//! The window's argument list: the files named on the command line, walked
//! with `:next` and `:prev`. An entry is only a path until it is opened, which
//! makes (or reuses) a buffer.

use crate::nav::command::ArgMove;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ArgList {
    paths: Vec<PathBuf>,
    at: usize,
}

/// Two names for the same file compare equal.
fn same_file(left: &Path, right: &Path) -> bool {
    let canonical = |path: &Path| {
        limpid_platform::files::canonical(path).unwrap_or_else(|_| path.to_path_buf())
    };
    left == right || canonical(left) == canonical(right)
}

impl ArgList {
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths, at: 0 }
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn at(&self) -> usize {
        self.at
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// `[2/5]` for the status bar, while the list has entries.
    pub fn position(&self) -> Option<(usize, usize)> {
        (!self.paths.is_empty()).then(|| (self.at + 1, self.paths.len()))
    }

    /// The entry `motion` leads to, without moving there; vim's message when
    /// there is none.
    pub fn target(&self, motion: ArgMove) -> Result<usize, String> {
        if self.paths.len() <= 1 {
            return Err("E163: There is only one file to edit".into());
        }
        let last = self.paths.len() - 1;
        match motion {
            ArgMove::Next if self.at >= last => Err("E165: Cannot go beyond last file".into()),
            ArgMove::Next => Ok(self.at + 1),
            ArgMove::Previous if self.at == 0 => Err("E164: Cannot go before first file".into()),
            ArgMove::Previous => Ok(self.at - 1),
            ArgMove::First => Ok(0),
            ArgMove::Last => Ok(last),
        }
    }

    pub fn path(&self, index: usize) -> Option<&Path> {
        self.paths.get(index).map(PathBuf::as_path)
    }

    pub fn set_at(&mut self, index: usize) {
        if index < self.paths.len() {
            self.at = index;
        }
    }

    /// `:argadd`: put `path` after the current entry. A list that was empty
    /// starts with `current`, the file shown, so the new entry follows it.
    pub fn add(&mut self, path: PathBuf, current: Option<&Path>) {
        if self.paths.is_empty()
            && let Some(current) = current
        {
            self.paths.push(current.to_path_buf());
            self.at = 0;
        }
        let after = if self.paths.is_empty() {
            0
        } else {
            self.at + 1
        };
        self.paths.insert(after, path);
    }

    /// `:argdelete`: drop the entry for `path`.
    pub fn delete(&mut self, path: &Path) -> Result<(), String> {
        let index = self
            .paths
            .iter()
            .position(|entry| same_file(entry, path))
            .ok_or_else(|| format!("E480: No match: {}", path.display()))?;
        self.paths.remove(index);
        if index < self.at {
            self.at -= 1;
        }
        self.at = self.at.min(self.paths.len().saturating_sub(1));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(names: &[&str]) -> ArgList {
        ArgList::new(names.iter().map(|name| PathBuf::from(*name)).collect())
    }

    #[test]
    fn should_stop_at_the_ends_with_vims_messages() {
        let mut args = list(&["/a", "/b", "/c"]);
        assert_eq!(
            args.target(ArgMove::Previous),
            Err("E164: Cannot go before first file".into())
        );
        args.set_at(2);
        assert_eq!(
            args.target(ArgMove::Next),
            Err("E165: Cannot go beyond last file".into())
        );
        assert_eq!(args.target(ArgMove::First), Ok(0));
        assert_eq!(args.target(ArgMove::Previous), Ok(1));
    }

    #[test]
    fn should_say_there_is_one_file_when_the_list_is_short() {
        for args in [list(&[]), list(&["/a"])] {
            assert_eq!(
                args.target(ArgMove::Next),
                Err("E163: There is only one file to edit".into())
            );
        }
    }

    #[test]
    fn should_add_after_the_current_entry() {
        let mut args = list(&["/a", "/c"]);
        args.add("/b".into(), None);
        assert_eq!(args.paths(), list(&["/a", "/b", "/c"]).paths());
    }

    #[test]
    fn should_start_an_empty_list_with_the_file_shown_when_adding() {
        let mut args = ArgList::default();
        args.add("/b".into(), Some(Path::new("/a")));
        assert_eq!(args.paths(), list(&["/a", "/b"]).paths());
        assert_eq!(args.position(), Some((1, 2)));
    }

    #[test]
    fn should_keep_the_current_entry_when_an_earlier_one_is_deleted() {
        let mut args = list(&["/a", "/b", "/c"]);
        args.set_at(2);
        args.delete(Path::new("/a")).unwrap();
        assert_eq!(args.at(), 1);
        assert_eq!(args.path(args.at()), Some(Path::new("/c")));
        args.delete(Path::new("/c")).unwrap();
        assert_eq!(args.at(), 0, "the last entry went: stand on the new last");
        assert_eq!(
            args.delete(Path::new("/zzz")),
            Err("E480: No match: /zzz".into())
        );
    }

    #[test]
    fn should_show_no_position_once_the_list_is_empty() {
        let mut args = list(&["/a"]);
        args.delete(Path::new("/a")).unwrap();
        assert!(args.is_empty());
        assert_eq!(args.position(), None);
    }
}
