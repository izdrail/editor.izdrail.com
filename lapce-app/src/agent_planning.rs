//! Workspace-local planning records. Notes are data, never agent instructions.

use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;
const MAX_ENTRIES: usize = 500;
const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TASK: usize = 96;
const MAX_TITLE: usize = 240;
const MAX_BODY: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Goal,
    Intent,
    Issue,
    Hint,
    Digest,
}

impl Kind {
    pub const ALL: [Self; 5] = [
        Self::Goal,
        Self::Intent,
        Self::Issue,
        Self::Hint,
        Self::Digest,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Goal => "Goal",
            Self::Intent => "Intent",
            Self::Issue => "Issue",
            Self::Hint => "Hint",
            Self::Digest => "Digest",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Planned,
    InProgress,
    Blocked,
    Done,
}

impl Status {
    pub const ALL: [Self; 4] =
        [Self::Planned, Self::InProgress, Self::Blocked, Self::Done];

    pub fn label(self) -> &'static str {
        match self {
            Self::Planned => "Planned",
            Self::InProgress => "In progress",
            Self::Blocked => "Blocked",
            Self::Done => "Done",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub kind: Kind,
    pub status: Status,
    pub task: String,
    pub title: String,
    pub body: String,
    pub created_at_unix_ms: i64,
    #[serde(default)]
    pub revision: u64,
}

pub struct Draft {
    pub kind: Kind,
    pub status: Status,
    pub task: String,
    pub title: String,
    pub body: String,
}

#[derive(Clone)]
pub struct PlanningStore {
    directory: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    version: u32,
    entries: Vec<Entry>,
}

fn field(
    value: String,
    max: usize,
    label: &str,
    required: bool,
    single_line: bool,
) -> Result<String> {
    let value = value.trim();
    if required && value.is_empty() {
        bail!("{label} is required.");
    }
    if value.len() > max {
        bail!("{label} must be at most {max} bytes.");
    }
    if value
        .chars()
        .any(|c| c.is_control() && (single_line || !matches!(c, '\n' | '\r' | '\t')))
    {
        bail!("{label} contains unsupported control characters.");
    }
    Ok(value.to_owned())
}

impl PlanningStore {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn file_path(&self) -> PathBuf {
        self.directory.join("planning.json")
    }

    /// Read an atomic snapshot. An invalid store is an error, not an empty feed.
    pub fn load(&self) -> Result<Vec<Entry>> {
        let file = match File::open(self.file_path()) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(error) => {
                return Err(error).context("Could not open agent planning feed");
            }
        };
        let mut bytes = Vec::new();
        file.take(MAX_STORE_BYTES + 1)
            .read_to_end(&mut bytes)
            .context("Could not read agent planning feed")?;
        if bytes.len() as u64 > MAX_STORE_BYTES {
            bail!("Agent planning feed is too large to read safely.");
        }
        let saved: Saved = serde_json::from_slice(&bytes)
            .context("Invalid agent planning file; original left unchanged")?;
        if saved.version != VERSION {
            bail!(
                "Agent planning file version is not supported; original left unchanged."
            );
        }
        if saved.entries.len() > MAX_ENTRIES
            || saved.entries.first().is_some_and(|entry| entry.id == 0)
            || saved
                .entries
                .windows(2)
                .any(|pair| pair[0].id >= pair[1].id)
        {
            bail!(
                "Invalid agent planning entry IDs or count; original left unchanged."
            );
        }
        Ok(saved.entries)
    }

    fn edit(
        &self,
        apply: impl FnOnce(&mut Vec<Entry>) -> Result<()>,
    ) -> Result<Vec<Entry>> {
        fs::create_dir_all(&self.directory)
            .context("Could not create agent planning folder")?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.directory.join("planning.lock"))
            .context("Could not open agent planning lock")?;
        lock.try_lock().map_err(|_| {
            anyhow!("Agent planning is busy or could not be locked. Try again.")
        })?;
        let mut entries = self.load()?;
        apply(&mut entries)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.directory)
            .context("Could not prepare agent planning save")?;
        let saved = Saved {
            version: VERSION,
            entries,
        };
        let bytes = serde_json::to_vec(&saved)?;
        if bytes.len() as u64 > MAX_STORE_BYTES {
            bail!("Agent planning feed is too large to save safely.");
        }
        temp.write_all(&bytes)
            .context("Could not write agent planning save")?;
        temp.as_file()
            .sync_all()
            .context("Could not sync agent planning save")?;
        temp.persist(self.file_path())
            .context("Could not replace agent planning file")?;
        Ok(saved.entries)
    }

    pub fn create(&self, draft: Draft) -> Result<Vec<Entry>> {
        let task = field(draft.task, MAX_TASK, "Task", true, true)?;
        let title = field(draft.title, MAX_TITLE, "Title", true, true)?;
        let body = field(draft.body, MAX_BODY, "Details", false, false)?;
        self.edit(move |entries| {
            if entries.len() >= MAX_ENTRIES {
                bail!("This workspace has reached its {MAX_ENTRIES}-entry planning limit.");
            }
            let id = entries.last().map_or(Some(1), |last| last.id.checked_add(1))
                .context("No more planning entry IDs are available")?;
            entries.push(Entry { id, kind: draft.kind, status: draft.status, task, title, body, created_at_unix_ms: Utc::now().timestamp_millis(), revision: 0 });
            Ok(())
        })
    }

    pub fn update(&self, expected: &Entry, draft: Draft) -> Result<Vec<Entry>> {
        let task = field(draft.task, MAX_TASK, "Task", true, true)?;
        let title = field(draft.title, MAX_TITLE, "Title", true, true)?;
        let body = field(draft.body, MAX_BODY, "Details", false, false)?;
        self.edit(move |entries| {
            let entry = entries.iter_mut().find(|entry| entry.id == expected.id)
                .context("Planning entry no longer exists")?;
            if entry != expected {
                bail!("This entry changed in another window. Refresh before updating it.");
            }
            entry.revision = entry.revision.checked_add(1).context("Entry revision limit reached")?;
            entry.kind = draft.kind;
            entry.status = draft.status;
            entry.task = task;
            entry.title = title;
            entry.body = body;
            Ok(())
        })
    }

    pub fn set_status(
        &self,
        id: u64,
        expected: Status,
        status: Status,
    ) -> Result<Vec<Entry>> {
        self.edit(|entries| {
            let entry = entries.iter_mut().find(|entry| entry.id == id).context("Planning entry no longer exists")?;
            if entry.status != expected {
                bail!("This entry changed in another window. Refresh before updating it.");
            }
            entry.revision = entry.revision.checked_add(1).context("Entry revision limit reached")?;
            entry.status = status;
            Ok(())
        })
    }
}

pub fn matches_entry(
    entry: &Entry,
    query: &str,
    kind: Option<Kind>,
    task: Option<&str>,
) -> bool {
    if kind.is_some_and(|kind| kind != entry.kind)
        || task.is_some_and(|task| task != entry.task)
    {
        return false;
    }
    let query = query.trim().to_lowercase();
    let id = entry.id.to_string();
    query.is_empty()
        || query.strip_prefix('#').is_some_and(|query| query == id)
        || query == id
        || [&entry.task, &entry.title, &entry.body]
            .iter()
            .any(|value| value.to_lowercase().contains(&query))
        || entry.kind.label().to_lowercase().contains(&query)
        || entry.status.label().to_lowercase().contains(&query)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> Draft {
        Draft {
            kind: Kind::Goal,
            status: Status::Planned,
            task: "Ship feed".into(),
            title: "Retest UI".into(),
            body: "Record focus behavior".into(),
        }
    }

    #[test]
    fn reopens_and_filters_without_crossing_workspaces() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PlanningStore::new(tmp.path().join("a"));
        assert!(store.load().unwrap().is_empty());
        let saved = store.create(draft()).unwrap();
        let reopened = PlanningStore::new(tmp.path().join("a")).load().unwrap();
        assert_eq!(saved, reopened);
        let entry = &reopened[0];
        assert!(matches_entry(
            entry,
            "FOCUS",
            Some(Kind::Goal),
            Some("Ship feed")
        ));
        assert!(matches_entry(entry, "#1", None, None));
        assert!(!matches_entry(entry, "", Some(Kind::Issue), None));
        assert!(!matches_entry(entry, "", None, Some("Another task")));
        assert!(
            PlanningStore::new(tmp.path().join("b"))
                .load()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn status_update_does_not_overwrite_a_stale_view() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PlanningStore::new(tmp.path().to_path_buf());
        store.create(draft()).unwrap();
        store
            .set_status(1, Status::Planned, Status::Blocked)
            .unwrap();
        assert!(store.set_status(1, Status::Planned, Status::Done).is_err());
        assert_eq!(store.load().unwrap()[0].status, Status::Blocked);
        assert_eq!(store.create(draft()).unwrap()[1].id, 2);
    }

    #[test]
    fn edit_preserves_identity_and_rejects_a_stale_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PlanningStore::new(tmp.path().to_path_buf());
        let original = store.create(draft()).unwrap().remove(0);
        let mut edit = draft();
        edit.title = "Updated title".into();
        edit.task = "New stream".into();
        edit.kind = Kind::Intent;
        let saved = store.update(&original, edit).unwrap().remove(0);
        assert_eq!(saved.id, original.id);
        assert_eq!(saved.created_at_unix_ms, original.created_at_unix_ms);
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.title, "Updated title");
        assert_eq!(saved.task, "New stream");
        assert_eq!(saved.kind, Kind::Intent);
        assert!(store.update(&original, draft()).is_err());
        assert_eq!(store.load().unwrap(), vec![saved]);
    }

    #[test]
    fn refuses_invalid_input_without_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PlanningStore::new(tmp.path().to_path_buf());
        let mut value = draft();
        value.title = " \t ".into();
        assert!(store.create(value).is_err());
        let mut value = draft();
        value.task = "a\nb".into();
        assert!(store.create(value).is_err());
        let mut value = draft();
        value.body = "é".repeat(MAX_BODY);
        assert!(store.create(value).is_err());
        assert!(!store.file_path().exists());
    }

    #[test]
    fn malformed_store_is_never_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PlanningStore::new(tmp.path().to_path_buf());
        fs::write(store.file_path(), b"not valid").unwrap();
        assert!(store.create(draft()).is_err());
        assert_eq!(fs::read(store.file_path()).unwrap(), b"not valid");
        fs::write(store.file_path(), br#"{"version":2,"entries":[]}"#).unwrap();
        assert!(store.create(draft()).is_err());
    }

    #[test]
    fn lock_contention_fails_without_losing_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PlanningStore::new(tmp.path().to_path_buf());
        store.create(draft()).unwrap();
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(tmp.path().join("planning.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        assert!(store.create(draft()).is_err());
        drop(lock);
        assert_eq!(store.create(draft()).unwrap().len(), 2);
    }
}
