//! Writes a source replacement into the file, with a journal of it beside the
//! page.

use super::*;
use std::ops::Range;

/// Journal a source replacement before writing it, so an edit-only page is
/// feedback even when the user closes and reopens the viewer before submitting.
pub fn replace_block_with_feedback(
    request: &super::FeedbackPage,
    source: &str,
    range: Range<usize>,
    text: &str,
) -> Result<(String, usize), Box<dyn std::error::Error>> {
    let path = request.source.as_ref().unwrap_or(&request.path);
    let revision = FileRevision::open_checked(path, &source_hash(source.as_bytes()))?;
    let original = source
        .get(range.clone())
        .ok_or("block source range is invalid")?;
    let journal_path = sidecar_path(&request.path);
    let saved = AgentReplies::load(&journal_path)?;
    let mut journal = saved.clone();
    let changed = original != text;
    if changed {
        let edit = BlockEdit::from_replacement(source, range.clone(), text);
        if let Some(last) = journal.edits.last_mut()
            && last.start_line == edit.start_line
            && last.after == edit.before
        {
            last.after = edit.after;
            if last.before == last.after {
                journal.edits.pop();
            }
        } else {
            journal.edits.push(edit);
        }
        journal.save(&journal_path)?;
    }
    let updated = match revision.replace_range(range, text) {
        Ok(updated) => updated,
        Err(error) => {
            if changed && let Err(restore) = saved.save(&journal_path) {
                return Err(format!("{error}; could not restore edit journal: {restore}").into());
            }
            return Err(error);
        }
    };
    Ok((
        updated,
        journal
            .edits
            .iter()
            .filter(|edit| edit.before != edit.after)
            .count(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn scratch() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "limpid-edits-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn feedback_page(path: &Path) -> FeedbackPage {
        FeedbackPage {
            path: path.into(),
            source: Some(path.into()),
            source_hash: None,
        }
    }

    #[test]
    fn edits_are_saved_reopened_coalesced_and_removed_when_reverted() {
        let dir = scratch();
        let path = dir.join("page.md");
        let request = feedback_page(&path);
        fs::write(&path, "before\n").unwrap();
        let (next, count) =
            replace_block_with_feedback(&request, "before\n", 0..7, "middle\n").unwrap();
        assert_eq!(count, 1);
        assert!(has_feedback(&request).unwrap());
        let saved = saved_replies(&request).unwrap();
        assert_eq!(saved.edits[0].before, "before\n");
        assert_eq!(saved.edits[0].after, "middle\n");
        let (next, count) =
            replace_block_with_feedback(&request, &next, 0..next.len(), "after\n").unwrap();
        assert_eq!(count, 1);
        let saved = saved_replies(&request).unwrap();
        assert_eq!(saved.edits[0].before, "before\n");
        assert_eq!(saved.edits[0].after, "after\n");
        assert!(
            compose_review(&request, "page")
                .unwrap()
                .contains("-before\n+after\n")
        );
        let (_, count) =
            replace_block_with_feedback(&request, &next, 0..next.len(), "before\n").unwrap();
        assert_eq!(count, 0);
        assert!(!has_feedback(&request).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn noops_and_stale_files_do_not_create_edit_feedback() {
        let dir = scratch();
        let path = dir.join("page.md");
        let request = feedback_page(&path);
        fs::write(&path, "before\n").unwrap();
        assert_eq!(
            replace_block_with_feedback(&request, "before\n", 0..7, "before\n")
                .unwrap()
                .1,
            0
        );
        assert!(!sidecar_path(&path).exists());
        fs::write(&path, "elsewhere\n").unwrap();
        assert!(replace_block_with_feedback(&request, "before\n", 0..7, "after\n").is_err());
        assert!(!sidecar_path(&path).exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), "elsewhere\n");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unwritable_journal_prevents_the_source_edit() {
        let dir = scratch();
        let path = dir.join("page.md");
        let request = feedback_page(&path);
        fs::write(&path, "before\n").unwrap();
        fs::create_dir(sidecar_path(&path)).unwrap();
        assert!(replace_block_with_feedback(&request, "before\n", 0..7, "after\n").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "before\n");
        fs::remove_dir_all(dir).unwrap();
    }
}
