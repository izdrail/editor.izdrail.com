//! Extra read-only roots for agent projects (parity row 18, v1).
//!
//! The owner lists extra folders in a per-user file under the config
//! directory, keyed by the primary root. It is never inside a project, so
//! cloning a repository cannot add roots, and the model cannot write it
//! (Act writes only go to the primary root). The agent sees an extra
//! root as `@name/relative/path` in read_file and search. Everything
//! else (Act proposals, run_command, checkpoints, AGENTS.md) stays on
//! the primary root only.

use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

pub const MAX_EXTRA_ROOTS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraRoot {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectRoots {
    pub extra: Vec<ExtraRoot>,
}

/// Where the owner's roots file for this primary root lives.
pub fn config_file(config_dir: &Path, primary: &Path) -> PathBuf {
    let digest = Sha256::digest(primary.to_string_lossy().as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    config_dir.join("agent-projects").join(format!("{hex}.toml"))
}

fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

impl ProjectRoots {
    /// Parse the owner's file. Bad entries are skipped with a note, never
    /// fatal. `primary` must already be canonical. Entry paths are
    /// canonicalised here: they must exist, be directories and not be
    /// `/`, the primary root, or inside or around another root.
    pub fn parse(primary: &Path, text: &str) -> (Self, Vec<String>) {
        let mut notes = Vec::new();
        let mut out = ProjectRoots::default();
        // from_str parses a whole document; str::parse::<Value> would
        // parse a single value and reject the [[root]] header.
        let value: toml::Value = match toml::from_str(text) {
            Ok(v) => v,
            Err(e) => {
                notes.push(format!("Project roots file ignored: {e}"));
                return (out, notes);
            }
        };
        let Some(entries) = value.get("root").and_then(|r| r.as_array()) else {
            return (out, notes);
        };
        for entry in entries {
            let name = entry.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let path = entry.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if out.extra.len() >= MAX_EXTRA_ROOTS {
                notes.push(format!(
                    "Project roots: only the first {MAX_EXTRA_ROOTS} extra roots are used."
                ));
                break;
            }
            if !valid_name(name) {
                notes.push(format!(
                    "Project root name {name:?} skipped: use 1 to 32 characters of a-z, 0-9, - or _."
                ));
                continue;
            }
            if out.extra.iter().any(|r| r.name == name) {
                notes.push(format!("Project root @{name} skipped: duplicate name."));
                continue;
            }
            let given = Path::new(path);
            if !given.is_absolute() {
                notes.push(format!("Project root @{name} skipped: path must be absolute."));
                continue;
            }
            let canonical = match given.canonicalize() {
                Ok(p) if p.is_dir() => p,
                _ => {
                    notes.push(format!("Project root @{name} skipped: not a folder."));
                    continue;
                }
            };
            if canonical.parent().is_none()
                || overlaps(&canonical, primary)
                || out.extra.iter().any(|r| overlaps(&canonical, &r.path))
            {
                notes.push(format!(
                    "Project root @{name} skipped: it is the filesystem root or overlaps another root."
                ));
                continue;
            }
            out.extra.push(ExtraRoot { name: name.to_string(), path: canonical });
        }
        (out, notes)
    }

    /// Load for a primary root from the config directory. A missing file
    /// means no extra roots.
    pub fn load(config_dir: &Path, primary: &Path) -> (Self, Vec<String>) {
        let Ok(primary) = primary.canonicalize() else {
            return (Self::default(), Vec::new());
        };
        match std::fs::read_to_string(config_file(config_dir, &primary)) {
            Ok(text) => Self::parse(&primary, &text),
            Err(_) => (Self::default(), Vec::new()),
        }
    }

    /// Which root a model-supplied path addresses: `None` is the primary
    /// root with the path unchanged, `Some(i)` is extra root `i` with the
    /// path relative to it. A first component starting with `@` always
    /// names an extra root: an unknown name is refused, never treated as
    /// a primary-root folder. An absolute path under an extra root maps to
    /// that root, like workspace_relative does for the primary.
    pub fn resolve(&self, path: &Path) -> Result<(Option<usize>, PathBuf), String> {
        if path.is_absolute() {
            for (i, r) in self.extra.iter().enumerate() {
                if let Ok(rel) = path.strip_prefix(&r.path) {
                    return Ok((Some(i), rel.to_path_buf()));
                }
            }
            return Ok((None, path.to_path_buf()));
        }
        let mut comps = path.components();
        let first = comps.next();
        let name = match first {
            Some(Component::Normal(n)) => n.to_str().and_then(|s| s.strip_prefix('@')),
            _ => None,
        };
        let Some(name) = name else {
            return Ok((None, path.to_path_buf()));
        };
        let Some(i) = self.extra.iter().position(|r| r.name == name) else {
            return Err(format!(
                "Unknown project root @{name}. Known extra roots: {}",
                self.names()
            ));
        };
        let rel: PathBuf = comps.collect();
        if rel.as_os_str().is_empty() {
            return Err(format!("Give a file path inside @{name}, for example @{name}/README.md"));
        }
        Ok((Some(i), rel))
    }

    pub fn names(&self) -> String {
        if self.extra.is_empty() {
            return "none".into();
        }
        self.extra
            .iter()
            .map(|r| format!("@{}", r.name))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Display form of a path in extra root `i`.
    pub fn display(&self, i: usize, rel: &str) -> String {
        format!("@{}/{rel}", self.extra[i].name)
    }

    /// Text added to the agent prompt. None without extra roots.
    pub fn prompt_note(&self) -> Option<String> {
        if self.extra.is_empty() {
            return None;
        }
        Some(format!(
            "\n\nAdditional read-only project roots: {}. read_file, search and regex_search can read them; write the path as @name/relative/path (for example @{}/README.md). Search results from them carry the same prefix. You cannot propose changes to, or run commands in, these roots: file changes and run_command apply only to the main project root.",
            self.names(),
            self.extra[0].name
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let primary = base.join("app");
        let docs = base.join("docs");
        let api = base.join("api");
        for d in [&primary, &docs, &api] {
            std::fs::create_dir_all(d).unwrap();
        }
        (dir, primary, docs, api)
    }

    fn toml_for(entries: &[(&str, &Path)]) -> String {
        entries
            .iter()
            .map(|(n, p)| format!("[[root]]\nname = \"{n}\"\npath = \"{}\"\n", p.display()))
            .collect()
    }

    #[test]
    fn parses_valid_roots_and_resolves_prefixed_paths() {
        let (_d, primary, docs, api) = setup();
        let (roots, notes) =
            ProjectRoots::parse(&primary, &toml_for(&[("docs", &docs), ("api", &api)]));
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(roots.extra.len(), 2);
        assert_eq!(
            roots.resolve(Path::new("@docs/guide/a.md")).unwrap(),
            (Some(0), PathBuf::from("guide/a.md"))
        );
        assert_eq!(
            roots.resolve(Path::new("src/main.rs")).unwrap(),
            (None, PathBuf::from("src/main.rs"))
        );
        let abs = docs.join("x.md");
        assert_eq!(roots.resolve(&abs).unwrap(), (Some(0), PathBuf::from("x.md")));
        assert_eq!(roots.display(1, "b.rs"), "@api/b.rs");
    }

    #[test]
    fn unknown_prefix_and_bare_root_are_refused() {
        let (_d, primary, docs, _) = setup();
        let (roots, _) = ProjectRoots::parse(&primary, &toml_for(&[("docs", &docs)]));
        assert!(roots.resolve(Path::new("@other/a.md")).unwrap_err().contains("Unknown"));
        assert!(roots.resolve(Path::new("@docs")).is_err());
        // With no roots configured an @ path is still refused, not read
        // from the primary root.
        let none = ProjectRoots::default();
        assert!(none.resolve(Path::new("@docs/a.md")).is_err());
    }

    #[test]
    fn traversal_stays_for_the_reader_to_refuse() {
        let (_d, primary, docs, _) = setup();
        let (roots, _) = ProjectRoots::parse(&primary, &toml_for(&[("docs", &docs)]));
        // resolve only splits the prefix; the ".." survives so ReadRoot's
        // path check rejects it.
        let (i, rel) = roots.resolve(Path::new("@docs/../app/secret")).unwrap();
        assert_eq!(i, Some(0));
        assert!(rel.components().any(|c| matches!(c, Component::ParentDir)));
    }

    #[test]
    fn bad_entries_are_skipped_with_notes() {
        let (_d, primary, docs, api) = setup();
        let nested = docs.join("inner");
        std::fs::create_dir_all(&nested).unwrap();
        let text = format!(
            "{}{}{}{}{}{}",
            toml_for(&[("Docs", &docs)]),
            toml_for(&[("docs", &docs)]),
            toml_for(&[("docs", &api)]),
            toml_for(&[("inner", &nested)]),
            toml_for(&[("self", &primary)]),
            toml_for(&[("gone", &primary.join("missing"))]),
        );
        let (roots, notes) = ProjectRoots::parse(&primary, &text);
        assert_eq!(roots.extra.len(), 1);
        assert_eq!(roots.extra[0].name, "docs");
        assert_eq!(notes.len(), 5, "{notes:?}");
        let rel = ProjectRoots::parse(&primary, "[[root]]\nname=\"r\"\npath=\"rel/x\"\n");
        assert!(rel.0.extra.is_empty());
    }

    #[test]
    fn caps_the_number_of_roots_and_ignores_broken_toml() {
        let (_d, primary, _, _) = setup();
        let base = primary.parent().unwrap().to_path_buf();
        let mut text = String::new();
        for i in 0..6 {
            let p = base.join(format!("r{i}"));
            std::fs::create_dir_all(&p).unwrap();
            text.push_str(&toml_for(&[(&format!("r{i}"), &p)]));
        }
        let (roots, notes) = ProjectRoots::parse(&primary, &text);
        assert_eq!(roots.extra.len(), MAX_EXTRA_ROOTS);
        assert_eq!(notes.len(), 1);
        let (none, notes) = ProjectRoots::parse(&primary, "[[root");
        assert!(none.extra.is_empty() && notes.len() == 1);
    }

    #[test]
    fn config_file_is_outside_the_project_and_keyed_by_it() {
        let a = config_file(Path::new("/cfg"), Path::new("/p/a"));
        let b = config_file(Path::new("/cfg"), Path::new("/p/b"));
        assert_ne!(a, b);
        assert!(a.starts_with("/cfg/agent-projects"));
    }

    #[test]
    fn prompt_note_names_roots_and_the_write_limit() {
        assert!(ProjectRoots::default().prompt_note().is_none());
        let roots = ProjectRoots {
            extra: vec![ExtraRoot { name: "docs".into(), path: "/x/docs".into() }],
        };
        let note = roots.prompt_note().unwrap();
        assert!(note.contains("@docs") && note.contains("cannot propose changes"));
    }
}
