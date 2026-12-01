//! Line bookmarks: toggle one at the cursor line, list them in the "Go to
//! Bookmark" palette, keep them per workspace across restarts.
//!
//! A bookmark is a file path and a 0-based line. Limits, stated plainly:
//! - Bookmarks do not follow edits. If lines are inserted or deleted above one,
//!   it still points at the old line number.
//! - At most [`MAX_BOOKMARKS`] are kept. Adding past the cap is refused
//!   ([`Toggle::Full`]) and the list is left as it was; removing still works.
//! - Persistence is one small JSON file per workspace, written synchronously on
//!   each toggle through a temp file and a rename, so a crash cannot leave a
//!   half-written file. A missing or unreadable file means no bookmarks.
//! - If a save fails, the in-memory list stays ahead of the file until the next
//!   successful save; the failure is logged, and a restart would lose the
//!   unsaved change.
//! - A bookmark whose line is past the end of the file (the file shrank) is
//!   shown and opened at the last line.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MAX_BOOKMARKS: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub path: PathBuf,
    /// 0-based line.
    pub line: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Added,
    Removed,
    /// The list is at [`MAX_BOOKMARKS`]; nothing changed.
    Full,
}

/// Add the bookmark if absent, remove it if present, refuse an add at the cap.
/// The list stays sorted by path, then line, so the palette order is stable.
pub fn toggle(bookmarks: &mut Vec<Bookmark>, path: PathBuf, line: usize) -> Toggle {
    let bookmark = Bookmark { path, line };
    if let Some(index) = bookmarks.iter().position(|b| b == &bookmark) {
        bookmarks.remove(index);
        return Toggle::Removed;
    }
    if bookmarks.len() >= MAX_BOOKMARKS {
        return Toggle::Full;
    }
    bookmarks.push(bookmark);
    bookmarks.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
    Toggle::Added
}

const MAX_PEEK_BYTES: u64 = 1 << 20;

/// The line to open and its trimmed text for a bookmark in a local file. The
/// line is clamped to the last line when the file is now shorter. `None` when
/// the file cannot be read or is over 1 MiB (the bookmark's own line is used).
pub fn peek_line(path: &Path, line: usize) -> Option<(usize, String)> {
    if std::fs::metadata(path).ok()?.len() > MAX_PEEK_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let last = text.lines().count().saturating_sub(1);
    let line = line.min(last);
    let content = text.lines().nth(line).unwrap_or_default().trim();
    let content: String = content.chars().take(100).collect();
    Some((line, content))
}

pub fn load(file: &Path) -> Vec<Bookmark> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let mut bookmarks: Vec<Bookmark> =
        serde_json::from_str(&text).unwrap_or_default();
    bookmarks.truncate(MAX_BOOKMARKS);
    bookmarks
}

pub fn save(file: &Path, bookmarks: &[Bookmark]) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(bookmarks)
        .map_err(std::io::Error::other)?;
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_adds_then_removes_and_keeps_order() {
        let mut list = Vec::new();
        assert_eq!(toggle(&mut list, "b.rs".into(), 4), Toggle::Added);
        assert_eq!(toggle(&mut list, "a.rs".into(), 9), Toggle::Added);
        assert_eq!(toggle(&mut list, "a.rs".into(), 2), Toggle::Added);
        assert_eq!(
            list.iter().map(|b| (b.path.to_str().unwrap(), b.line)).collect::<Vec<_>>(),
            vec![("a.rs", 2), ("a.rs", 9), ("b.rs", 4)]
        );
        assert_eq!(toggle(&mut list, "a.rs".into(), 9), Toggle::Removed);
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn add_at_the_cap_is_refused_and_remove_still_works() {
        let mut list = Vec::new();
        for line in 0..MAX_BOOKMARKS {
            assert_eq!(toggle(&mut list, "a.rs".into(), line), Toggle::Added);
        }
        let before = list.clone();
        assert_eq!(toggle(&mut list, "a.rs".into(), MAX_BOOKMARKS), Toggle::Full);
        assert_eq!(list, before);
        assert_eq!(toggle(&mut list, "a.rs".into(), 0), Toggle::Removed);
        assert_eq!(list.len(), MAX_BOOKMARKS - 1);
        assert_eq!(toggle(&mut list, "a.rs".into(), MAX_BOOKMARKS), Toggle::Added);
    }

    #[test]
    fn peek_line_reads_text_and_clamps_past_eof() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "one\n  two  \nthree\n").unwrap();
        assert_eq!(peek_line(&file, 1), Some((1, "two".to_string())));
        assert_eq!(peek_line(&file, 99), Some((2, "three".to_string())));
        assert_eq!(peek_line(&dir.path().join("missing"), 0), None);
    }

    #[test]
    fn save_then_load_round_trips_and_bad_files_are_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("nested/bookmarks.json");
        assert_eq!(load(&file), vec![]);
        let list = vec![Bookmark { path: "x/y.php".into(), line: 7 }];
        save(&file, &list).unwrap();
        assert_eq!(load(&file), list);
        assert!(!file.with_extension("json.tmp").exists());
        std::fs::write(&file, "not json").unwrap();
        assert_eq!(load(&file), vec![]);
    }
}
