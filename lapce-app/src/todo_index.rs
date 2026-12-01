//! "TODO / FIXME Comments" palette: every `TODO`, `FIXME`, `HACK` and `XXX`
//! written in a comment under the workspace, as `TAG text  path:line`. Pick one
//! to jump to it.
//!
//! Static text scan, nothing is executed. A tag counts only when a comment
//! marker for the file's language comes before it on the line, so a string such
//! as `"TODO"` or a variable named `$TODO` is not listed:
//! - C-family (`rs js jsx ts tsx java kt c h cpp cs go swift dart scss css`):
//!   `//`, `/*`, and `*` continuation lines;
//! - `php`: `//`, `#`, `/*` and `*` continuation lines;
//! - `py sh rb yaml yml toml`: `#`;
//! - `sql lua`: `--` (`sql` also `/*`);
//! - `html md vue svelte twig`: `<!--` (`vue` and `svelte` also `//` and `/*`;
//!   `twig` also `{#`).
//!
//! Limits, so a huge repository cannot stall the palette: depth 10, 5000 files,
//! 20000 directory entries visited, 33,554,432 bytes (32 MiB) of file text read
//! in total, 1,048,576 bytes per file, lines over 2000 characters skipped, 300 characters of text per hit,
//! 2000 hits, and a 150 ms deadline for the walk and another 150 ms for the reads. When any limit stops the scan the list is
//! partial and ends with a "list truncated" item. The scan runs on the thread
//! that opens the palette (like the route and Tailwind palettes), which the
//! deadline bounds rather than moves off it.
//!
//! Skipped: `.git`, `vendor`, `node_modules`, `target`, `storage`, `dist`,
//! `build`, `public/build`, `.next`, `.cache`, lockfiles, `*.min.*` files and
//! symlinks. A symlinked workspace root is resolved for the walk and hits are
//! mapped back onto the root as given.
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::route_index::RouteTarget;

const MAX_DEPTH: usize = 10;
const MAX_FILES: usize = 5000;
const MAX_ENTRIES: usize = 20_000;
const MAX_TOTAL_BYTES: u64 = 32 << 20;
const MAX_FILE: u64 = 1 << 20;
const MAX_LINE: usize = 2000;
const MAX_TEXT: usize = 300;
const MAX_LISTED: usize = 2000;
const DEADLINE: Duration = Duration::from_millis(150);
const TAGS: &[&str] = &["TODO", "FIXME", "HACK", "XXX"];
const SKIP_DIRS: &[&str] = &[
    ".git",
    "vendor",
    "node_modules",
    "target",
    "storage",
    "dist",
    "build",
    ".next",
    ".cache",
];
const SKIP_FILES: &[&str] = &["package-lock.json", "composer.lock", "yarn.lock"];
const EXTS: &[&str] = &[
    "php", "rs", "js", "jsx", "ts", "tsx", "vue", "svelte", "py", "go", "rb", "java",
    "kt", "c", "h", "cpp", "cs", "css", "scss", "html", "twig", "md", "toml", "yaml",
    "yml", "sh", "sql", "lua", "swift", "dart",
];

/// Comment openers for a file extension, and whether a line starting with `*`
/// is a block-comment continuation there.
fn comment_syntax(ext: &str) -> (&'static [&'static str], bool) {
    match ext {
        "rs" | "js" | "jsx" | "ts" | "tsx" | "java" | "kt" | "c" | "h" | "cpp"
        | "cs" | "go" | "swift" | "dart" | "scss" | "css" => (&["//", "/*"], true),
        "php" => (&["//", "#", "/*"], true),
        "py" | "sh" | "rb" | "yaml" | "yml" | "toml" => (&["#"], false),
        "sql" => (&["--", "/*"], true),
        "lua" => (&["--"], false),
        "html" | "md" => (&["<!--"], false),
        "vue" | "svelte" => (&["<!--", "//", "/*"], true),
        "twig" => (&["<!--", "{#"], false),
        _ => (&[], false),
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

/// `(0-based line, tag, text after the tag)` for each tag written in a comment
/// of a file with extension `ext`. An author tag such as `(sam)` stays in the
/// text.
pub fn todos_in(text: &str, ext: &str) -> Vec<(usize, &'static str, String)> {
    let (markers, star_continuation) = comment_syntax(ext);
    let mut out = Vec::new();
    for (line, content) in text.lines().enumerate() {
        if content.len() > MAX_LINE {
            continue;
        }
        let marker = markers
            .iter()
            .filter_map(|marker| content.find(marker))
            .min()
            .or_else(|| {
                (star_continuation && content.trim_start().starts_with('*'))
                    .then_some(0)
            });
        let Some(marker) = marker else { continue };
        let comment = &content[marker..];
        let mut best: Option<(usize, &'static str)> = None;
        for tag in TAGS {
            let mut from = 0;
            while let Some(found) = comment[from..].find(tag) {
                let start = from + found;
                let end = start + tag.len();
                let before_ok = comment[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|ch| !is_word_char(ch));
                let after_ok =
                    comment[end..].chars().next().is_none_or(|ch| !is_word_char(ch));
                if before_ok && after_ok {
                    if best.is_none_or(|(at, _)| start < at) {
                        best = Some((start, tag));
                    }
                    break;
                }
                from = end;
            }
        }
        let Some((start, tag)) = best else { continue };
        let mut rest = comment[start + tag.len()..]
            .trim_start_matches([':', ' ', '\t', '-'])
            .trim();
        while let Some(stripped) = rest
            .strip_suffix("*/")
            .or_else(|| rest.strip_suffix("-->"))
            .or_else(|| rest.strip_suffix("#}"))
        {
            rest = stripped.trim_end();
        }
        let mut text = rest.to_string();
        if text.len() > MAX_TEXT {
            let mut cut = MAX_TEXT;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        out.push((line, tag, text));
    }
    out
}

/// Scan limits. `discover` uses `Limits::default()`; tests pass smaller ones.
#[derive(Clone, Copy)]
pub struct Limits {
    pub max_depth: usize,
    pub max_files: usize,
    pub max_entries: usize,
    pub max_total_bytes: u64,
    pub max_hits: usize,
    /// Applies to the directory walk and, separately, to the file reads.
    pub deadline: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: MAX_DEPTH,
            max_files: MAX_FILES,
            max_entries: MAX_ENTRIES,
            max_total_bytes: MAX_TOTAL_BYTES,
            max_hits: MAX_LISTED,
            deadline: DEADLINE,
        }
    }
}

/// Directory-walk state. `truncated` only records that a limit stopped the
/// walk: the files found so far are still read.
struct Walk {
    started: Instant,
    entries: usize,
    truncated: bool,
}

impl Walk {
    fn stop(&mut self, limits: &Limits, files: usize) -> bool {
        if self.truncated {
            return true;
        }
        if self.entries >= limits.max_entries
            || files >= limits.max_files
            || self.started.elapsed() >= limits.deadline
        {
            self.truncated = true;
        }
        self.truncated
    }
}

fn skipped_file(name: &str) -> bool {
    SKIP_FILES.contains(&name) || name.contains(".min.")
}

fn walk(
    dir: &Path,
    depth: usize,
    out: &mut Vec<PathBuf>,
    state: &mut Walk,
    limits: &Limits,
    relative: &Path,
) {
    if depth > limits.max_depth {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = read.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        state.entries += 1;
        if state.stop(limits, out.len()) {
            return;
        }
        let Ok(file_type) = entry.file_type() else { continue };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if file_type.is_dir() {
            let nested = relative.join(&name);
            if SKIP_DIRS.contains(&name.as_str()) || nested == Path::new("public/build")
            {
                continue;
            }
            walk(&path, depth + 1, out, state, limits, &nested);
        } else if file_type.is_file()
            && !skipped_file(&name)
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| EXTS.contains(&ext))
        {
            out.push(path);
        }
    }
}

pub fn discover(root: &Path) -> Vec<RouteTarget> {
    discover_with(root, &Limits::default())
}

pub fn discover_with(root: &Path, limits: &Limits) -> Vec<RouteTarget> {
    // The walk runs on the resolved root so that it can refuse every symlink
    // below it; hits are mapped back onto the root as given, so a symlinked
    // workspace opens the same documents as the file explorer does.
    let Ok(canonical) = std::fs::canonicalize(root) else {
        return Vec::new();
    };
    let mut state = Walk {
        started: Instant::now(),
        entries: 0,
        truncated: false,
    };
    let mut files = Vec::new();
    walk(&canonical, 0, &mut files, &mut state, limits, Path::new(""));
    let mut truncated = state.truncated;

    // Read phase: its own byte budget and its own clock.
    let read_started = Instant::now();
    let mut bytes = 0u64;
    let mut hits: Vec<RouteTarget> = Vec::new();
    let mut first_file: Option<PathBuf> = None;
    'files: for file in files {
        if bytes >= limits.max_total_bytes || read_started.elapsed() >= limits.deadline
        {
            truncated = true;
            break;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&file) else {
            continue;
        };
        if !metadata.is_file() || metadata.len() > MAX_FILE {
            continue;
        }
        bytes += metadata.len();
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let ext = file
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        let relative = file.strip_prefix(&canonical).unwrap_or(&file);
        let shown = relative.display().to_string();
        let original = root.join(relative);
        first_file.get_or_insert_with(|| original.clone());
        for (line, tag, text) in todos_in(&text, ext) {
            hits.push(RouteTarget {
                label: format!("{tag}  {text}  {shown}:{}", line + 1),
                path: original.clone(),
                line,
            });
            if hits.len() >= limits.max_hits {
                truncated = true;
                break 'files;
            }
        }
    }
    if truncated {
        // Selecting the notice opens the first hit, else the first file read,
        // else the workspace root (which opens nothing useful).
        let (path, line) = match (hits.first(), first_file) {
            (Some(first), _) => (first.path.clone(), first.line),
            (None, Some(file)) => (file, 0),
            (None, None) => (root.to_path_buf(), 0),
        };
        hits.push(RouteTarget {
            label: "list truncated: scan limit reached, results are partial"
                .to_string(),
            path,
            line,
        });
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_tags_in_comments_with_their_text_and_line() {
        let text = "<?php\n// TODO: handle null\n$x = 1; # FIXME(sam) retry\n/* HACK - temp */\n * XXX: doc line\n";
        assert_eq!(
            todos_in(text, "php"),
            vec![
                (1, "TODO", "handle null".to_string()),
                (2, "FIXME", "(sam) retry".to_string()),
                (3, "HACK", "temp".to_string()),
                (4, "XXX", "doc line".to_string()),
            ]
        );
    }

    #[test]
    fn strings_variables_and_longer_words_are_not_tags() {
        let text = "$a = \"TODO\";\n$TODO = 1;\n// TODOS later\n// see MYTODO and TODO_LIST\nlet x = 1;\n";
        assert_eq!(todos_in(text, "php"), vec![]);
    }

    #[test]
    fn first_tag_on_a_line_wins() {
        assert_eq!(
            todos_in("// FIXME before TODO\n", "rs"),
            vec![(0, "FIXME", "before TODO".to_string())]
        );
    }

    #[test]
    fn markers_depend_on_the_file_language() {
        // "#" is a comment in Python but not in Rust (attributes, raw strings).
        assert_eq!(todos_in("# TODO: py\n", "py").len(), 1);
        assert_eq!(todos_in("# TODO: rust attr\n", "rs"), vec![]);
        // "--" is SQL/Lua only, ";" is no comment marker anywhere.
        assert_eq!(todos_in("-- TODO: sql\n", "sql").len(), 1);
        assert_eq!(todos_in("-- TODO: not php\n", "php"), vec![]);
        assert_eq!(todos_in("x = 1; TODO later\n", "rs"), vec![]);
        // HTML-style comments, and an unknown extension finds nothing.
        assert_eq!(
            todos_in("<!-- FIXME: markup -->\n", "html"),
            vec![(0, "FIXME", "markup".to_string())]
        );
        assert_eq!(todos_in("// TODO: x\n", "txt"), vec![]);
        // A leading "*" is a continuation only where block comments exist.
        assert_eq!(todos_in(" * TODO: doc\n", "rs").len(), 1);
        assert_eq!(todos_in(" * TODO: list item\n", "md"), vec![]);
    }

    #[test]
    fn very_long_lines_are_skipped() {
        let long = format!("// TODO: {}\n", "x".repeat(MAX_LINE + 1));
        assert_eq!(todos_in(&long, "rs"), vec![]);
    }

    #[test]
    fn discover_skips_vendor_minified_and_build_output_and_reports_lines() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for sub in ["app", "vendor/pkg", "public/build", ".next"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        std::fs::write(root.join("app/a.php"), "<?php\n\n// TODO: real\n").unwrap();
        std::fs::write(root.join("app/a.min.js"), "// TODO: minified\n").unwrap();
        std::fs::write(root.join("vendor/pkg/b.php"), "// TODO: vendored\n").unwrap();
        std::fs::write(root.join("public/build/c.js"), "// TODO: built\n").unwrap();
        std::fs::write(root.join(".next/d.js"), "// TODO: next\n").unwrap();
        std::fs::write(root.join("notes.bin"), "// TODO: binary-ish\n").unwrap();
        let found = discover(root);
        assert_eq!(found.len(), 1, "{:?}", found.iter().map(|f| &f.label).collect::<Vec<_>>());
        assert_eq!(found[0].line, 2);
        assert!(found[0].label.starts_with("TODO  real  "), "{}", found[0].label);
        assert!(found[0].label.ends_with("a.php:3"), "{}", found[0].label);
    }

    #[test]
    fn symlinked_root_is_resolved_and_symlinks_inside_are_not_followed() {
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let real = dir.path().join("real");
            std::fs::create_dir_all(&real).unwrap();
            std::fs::write(real.join("a.rs"), "// TODO: via link\n").unwrap();
            let outside = dir.path().join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("o.rs"), "// TODO: outside\n").unwrap();
            std::os::unix::fs::symlink(&outside, real.join("link")).unwrap();
            let link = dir.path().join("link_root");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let found = discover(&link);
            assert_eq!(found.len(), 1);
            assert!(found[0].label.ends_with("a.rs:1"), "{}", found[0].label);
            assert_eq!(found[0].path, link.join("a.rs"));
        }
    }

    #[test]
    fn max_files_keeps_the_first_files_hits_and_adds_the_notice() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["a", "b", "c", "d", "e"] {
            std::fs::write(
                root.join(format!("{name}.rs")),
                format!("// TODO: in {name}\n"),
            )
            .unwrap();
        }
        let limits = Limits {
            max_files: 2,
            ..Limits::default()
        };
        let found = discover_with(root, &limits);
        let labels: Vec<_> = found.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(found.len(), 3, "{labels:?}");
        assert!(labels[0].starts_with("TODO  in a  "), "{labels:?}");
        assert!(labels[1].starts_with("TODO  in b  "), "{labels:?}");
        assert!(labels[2].starts_with("list truncated"), "{labels:?}");
    }

    #[test]
    fn notice_is_shown_even_with_zero_hits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(root.join("b.rs"), "fn b() {}\n").unwrap();
        let limits = Limits {
            max_files: 1,
            ..Limits::default()
        };
        let found = discover_with(root, &limits);
        assert_eq!(found.len(), 1);
        assert!(found[0].label.starts_with("list truncated"));
    }

    #[test]
    fn byte_budget_truncates_the_read_phase_but_keeps_earlier_hits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.rs"), "// TODO: first\n").unwrap();
        std::fs::write(root.join("b.rs"), "// TODO: second\n").unwrap();
        let limits = Limits {
            max_total_bytes: 1,
            ..Limits::default()
        };
        let found = discover_with(root, &limits);
        assert_eq!(found.len(), 2);
        assert!(found[0].label.starts_with("TODO  first  "));
        assert!(found[1].label.starts_with("list truncated"));
    }
}
