use std::{
    borrow::Cow,
    ffi::OsString,
    fs,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Result, anyhow};
use floem_editor_core::buffer::rope_text::CharIndicesJoin;
use lapce_core::encoding::offset_utf8_to_utf16;
use lapce_rpc::buffer::BufferId;
use lapce_xi_rope::{RopeDelta, interval::IntervalBounds, rope::Rope};
use lsp_types::*;

#[derive(Clone)]
pub struct Buffer {
    pub language_id: &'static str,
    pub read_only: bool,
    pub id: BufferId,
    pub rope: Rope,
    pub path: PathBuf,
    pub rev: u64,
    pub mod_time: Option<SystemTime>,
}

impl Buffer {
    pub fn new(id: BufferId, path: PathBuf) -> Buffer {
        let (s, read_only) = match load_file(&path) {
            Ok(s) => (s, false),
            Err(err) => {
                use std::io::ErrorKind;
                match err.downcast_ref::<std::io::Error>() {
                    Some(err) => match err.kind() {
                        ErrorKind::PermissionDenied => {
                            ("Permission Denied".to_string(), true)
                        }
                        ErrorKind::NotFound => ("".to_string(), false),
                        ErrorKind::OutOfMemory => {
                            ("File too big (out of memory)".to_string(), false)
                        }
                        _ => (format!("Not supported: {err}"), true),
                    },
                    None => (format!("Not supported: {err}"), true),
                }
            }
        };
        let rope = Rope::from(s);
        let rev = u64::from(!rope.is_empty());
        let language_id = language_id_from_path(&path).unwrap_or("");
        let mod_time = get_mod_time(&path);
        Buffer {
            id,
            rope,
            read_only,
            path,
            language_id,
            rev,
            mod_time,
        }
    }

    pub fn save(&mut self, rev: u64, create_parents: bool) -> Result<()> {
        if self.read_only {
            return Err(anyhow!("can't save to read only file"));
        }

        if self.rev != rev {
            return Err(anyhow!("not the right rev"));
        }
        let bak_extension = self.path.extension().map_or_else(
            || OsString::from("bak"),
            |ext| {
                let mut ext = ext.to_os_string();
                ext.push(".bak");
                ext
            },
        );
        let path = if self.path.is_symlink() {
            self.path.canonicalize()?
        } else {
            self.path.clone()
        };
        let new_file = !path.exists();

        let bak_file_path = &path.with_extension(bak_extension);
        if !new_file {
            fs::copy(&path, bak_file_path)?;
        }

        if create_parents {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
        }

        let mut f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)?;
        for chunk in self.rope.iter_chunks(..self.rope.len()) {
            f.write_all(chunk.as_bytes())?;
        }

        self.mod_time = get_mod_time(&path);
        if !new_file {
            fs::remove_file(bak_file_path)?;
        }

        Ok(())
    }

    pub fn update(
        &mut self,
        delta: &RopeDelta,
        rev: u64,
    ) -> Option<TextDocumentContentChangeEvent> {
        if self.rev + 1 != rev {
            return None;
        }
        // A delta is only valid against the text it was built on. The editor
        // and proxy can disagree (an edit lost or reordered across the
        // channel, a reload from disk), and applying such a delta, or turning
        // its offsets into positions, indexes outside the rope and panics.
        if delta.base_len != self.rope.len() {
            tracing::warn!(
                "dropping update for {} rev {rev}: delta is for {} bytes, buffer has {}",
                self.path.display(),
                delta.base_len,
                self.rope.len()
            );
            return None;
        }
        self.rev += 1;
        let content_change = get_document_content_changes(delta, self);
        self.rope = delta.apply(&self.rope);
        Some(
            content_change.unwrap_or_else(|| TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: self.get_document(),
            }),
        )
    }

    pub fn get_document(&self) -> String {
        self.rope.to_string()
    }

    pub fn offset_of_line(&self, line: usize) -> usize {
        self.rope.offset_of_line(line)
    }

    /// Line of a byte offset. Offsets past the end clamp to the end and an
    /// offset inside a multibyte character moves back to its start, so a stale
    /// or foreign offset never reaches the rope's own bounds-panicking path.
    pub fn line_of_offset(&self, offset: usize) -> usize {
        self.rope.line_of_offset(self.clamp_offset(offset))
    }

    fn clamp_offset(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.rope.len());
        while offset > 0 && !self.rope.is_codepoint_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    pub fn offset_to_line_col(&self, offset: usize) -> (usize, usize) {
        let offset = self.clamp_offset(offset);
        let line = self.line_of_offset(offset);
        (line, offset - self.offset_of_line(line))
    }

    /// Converts a UTF8 offset to a UTF16 LSP position  
    pub fn offset_to_position(&self, offset: usize) -> Position {
        let (line, col) = self.offset_to_line_col(offset);
        // Get the offset of line to make the conversion cheaper, rather than working
        // from the very start of the document to `offset`
        let line_offset = self.offset_of_line(line);
        let utf16_col =
            offset_utf8_to_utf16(self.char_indices_iter(line_offset..), col);

        Position {
            line: line as u32,
            character: utf16_col as u32,
        }
    }

    pub fn slice_to_cow<T: IntervalBounds>(&self, range: T) -> Cow<'_, str> {
        self.rope.slice_to_cow(range)
    }

    pub fn line_to_cow(&self, line: usize) -> Cow<'_, str> {
        self.rope
            .slice_to_cow(self.offset_of_line(line)..self.offset_of_line(line + 1))
    }

    /// Iterate over (utf8_offset, char) values in the given range  
    /// This uses `iter_chunks` and so does not allocate, compared to `slice_to_cow` which can
    pub fn char_indices_iter<T: IntervalBounds>(
        &self,
        range: T,
    ) -> impl Iterator<Item = (usize, char)> + '_ {
        CharIndicesJoin::new(self.rope.iter_chunks(range).map(str::char_indices))
    }

    pub fn len(&self) -> usize {
        self.rope.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

pub fn load_file(path: &Path) -> Result<String> {
    read_path_to_string(path)
}

pub fn read_path_to_string<P: AsRef<Path>>(path: P) -> Result<String> {
    let path = path.as_ref();

    let mut file = File::open(path)?;
    // Read the file in as bytes
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer)?;

    // Parse the file contents as utf8
    let contents = String::from_utf8(buffer)?;

    Ok(contents.to_string())
}

pub fn language_id_from_path(path: &Path) -> Option<&'static str> {
    // Keep diagnostics/completion mode aligned with the editor's exact-path
    // JSONC routing. Sending json here would reject valid config comments.
    if lapce_core::language::LapceLanguage::from_path_raw(path)
        == Some(lapce_core::language::LapceLanguage::Jsonc)
    {
        return Some("jsonc");
    }
    // recommended language_id values
    // https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocumentItem
    // Extensionless framework entry scripts use the same bounded exact-path
    // routing as syntax highlighting. Do not send unknown/empty language IDs.
    if path.extension().is_none()
        && lapce_core::language::LapceLanguage::from_path_raw(path)
            == Some(lapce_core::language::LapceLanguage::Php)
    {
        return Some("php");
    }
    Some(match path.extension() {
        Some(ext) => {
            match ext.to_str()? {
                "C" | "H" => "cpp",
                "M" => "objective-c",
                // stop case-sensitive matching
                ext => match ext.to_lowercase().as_str() {
                    "bat" => "bat",
                    // spellchecker:ignore-next-line
                    "clj" | "cljs" | "cljc" | "edn" => "clojure",
                    "coffee" => "coffeescript",
                    "c" | "h" => "c",
                    "cpp" | "hpp" | "cxx" | "hxx" | "c++" | "h++" | "cc" | "hh" => {
                        "cpp"
                    }
                    "cs" | "csx" => "csharp",
                    "css" => "css",
                    "twig" => "twig",
                    "d" | "di" | "dlang" => "dlang",
                    "diff" | "patch" => "diff",
                    "dart" => "dart",
                    "dockerfile" => "dockerfile",
                    "elm" => "elm",
                    "ex" | "exs" => "elixir",
                    "erl" | "hrl" => "erlang",
                    "fs" | "fsi" | "fsx" | "fsscript" => "fsharp",
                    "git-commit" | "git-rebase" => "git",
                    "go" => "go",
                    "groovy" | "gvy" | "gy" | "gsh" => "groovy",
                    "hbs" => "handlebars",
                    "htm" | "html" | "xhtml" => "html",
                    "ini" => "ini",
                    "java" | "class" => "java",
                    "js" => "javascript",
                    "jsx" => "javascriptreact",
                    "json" => "json",
                    "jl" => "julia",
                    "kt" => "kotlin",
                    "kts" => "kotlinbuildscript",
                    "less" => "less",
                    "lua" => "lua",
                    "makefile" | "gnumakefile" => "makefile",
                    "md" | "markdown" => "markdown",
                    "m" => "objective-c",
                    "mm" => "objective-cpp",
                    "plx" | "pl" | "pm" | "xs" | "t" | "pod" | "cgi" => "perl",
                    "p6" | "pm6" | "pod6" | "t6" | "raku" | "rakumod"
                    | "rakudoc" | "rakutest" => "perl6",
                    "php" | "phtml" | "pht" | "phps" => "php",
                    "proto" => "proto",
                    "ps1" | "ps1xml" | "psc1" | "psm1" | "psd1" | "pssc"
                    | "psrc" => "powershell",
                    "py" | "pyi" | "pyc" | "pyd" | "pyw" => "python",
                    "r" => "r",
                    "rb" => "ruby",
                    "rs" => "rust",
                    "scss" | "sass" => "scss",
                    "sc" | "scala" => "scala",
                    "sh" | "bash" | "zsh" => "shellscript",
                    "sql" => "sql",
                    "swift" => "swift",
                    "svelte" => "svelte",
                    "thrift" => "thrift",
                    "toml" => "toml",
                    "ts" => "typescript",
                    "tsx" => "typescriptreact",
                    "tex" => "tex",
                    "vb" => "vb",
                    "xml" | "csproj" => "xml",
                    "xsl" => "xsl",
                    "yml" | "yaml" => "yaml",
                    "zig" => "zig",
                    "vue" => "vue",
                    _ => return None,
                },
            }
        }
        // Handle paths without extension
        #[allow(clippy::match_single_binding)]
        None => match path.file_name()?.to_str()? {
            // case-insensitive matching
            filename => match filename.to_lowercase().as_str() {
                "dockerfile" => "dockerfile",
                "makefile" | "gnumakefile" => "makefile",
                _ => return None,
            },
        },
    })
}

fn get_document_content_changes(
    delta: &RopeDelta,
    buffer: &Buffer,
) -> Option<TextDocumentContentChangeEvent> {
    let (interval, _) = delta.summary();
    let (start, end) = interval.start_end();

    // TODO: Handle more trivial cases like typing when there's a selection or transpose
    if let Some(node) = delta.as_simple_insert() {
        let (start, end) = interval.start_end();
        let start = buffer.offset_to_position(start);

        let end = buffer.offset_to_position(end);

        Some(TextDocumentContentChangeEvent {
            range: Some(Range { start, end }),
            range_length: None,
            text: String::from(node),
        })
    }
    // Or a simple delete
    else if delta.is_simple_delete() {
        let end_position = buffer.offset_to_position(end);

        let start = buffer.offset_to_position(start);

        Some(TextDocumentContentChangeEvent {
            range: Some(Range {
                start,
                end: end_position,
            }),
            range_length: None,
            text: String::new(),
        })
    } else {
        None
    }
}

/// Returns the modification timestamp for the file at a given path,
/// if present.
pub fn get_mod_time<P: AsRef<Path>>(path: P) -> Option<SystemTime> {
    File::open(path)
        .and_then(|f| f.metadata())
        .and_then(|meta| meta.modified())
        .ok()
}

#[cfg(test)]
mod jsonc_language_tests {
    use super::*;
    #[test]
    fn jsonc_lsp_mode_matches_editor_paths_without_changing_strict_json() {
        for p in [".vscode/settings.json", "tsconfig.json", ".devcontainer/devcontainer.json", "demo.code-workspace"] {
            assert_eq!(language_id_from_path(Path::new(p)), Some("jsonc"));
        }
        for p in ["package.json", "composer.json", "config/settings.json"] {
            assert_eq!(language_id_from_path(Path::new(p)), Some("json"));
        }
    }
}

#[cfg(test)]
mod php_cli_language_tests {
    use super::*;
    #[test]
    fn framework_entry_scripts_have_php_lsp_ids_but_other_consoles_do_not() {
        for p in ["artisan", "project/artisan", "bin/console", "project/bin/console"] {
            assert_eq!(language_id_from_path(Path::new(p)), Some("php"));
        }
        assert_ne!(language_id_from_path(Path::new("console")), Some("php"));
        assert_ne!(language_id_from_path(Path::new("scripts/console")), Some("php"));
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;
    use lapce_xi_rope::{delta::Builder, interval::Interval};

    fn buffer(text: &str) -> (tempfile::TempDir, Buffer) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, text).unwrap();
        (dir, Buffer::new(BufferId::next(), path))
    }
    fn insert(len: usize, at: usize, text: &str) -> RopeDelta {
        let mut b = Builder::new(len);
        b.replace(Interval::new(at, at), Rope::from(text));
        b.build()
    }
    fn delete(len: usize, from: usize, to: usize) -> RopeDelta {
        let mut b = Builder::new(len);
        b.delete(Interval::new(from, to));
        b.build()
    }

    #[test]
    fn matching_delta_applies_and_reports_a_range() {
        let (_d, mut b) = buffer("héllo\nwörld");
        let len = b.len();
        let change = b.update(&insert(len, 3, "X"), 2).unwrap();
        assert_eq!(b.get_document(), "héXllo\nwörld");
        let range = change.range.unwrap();
        // UTF-16 columns: "é" is one unit.
        assert_eq!((range.start.line, range.start.character), (0, 2));
    }

    #[test]
    fn delta_for_other_text_is_refused_not_a_panic() {
        // The proxy copy is 5 bytes, the delta was built for 40.
        let (_d, mut b) = buffer("short");
        let before = b.get_document();
        assert!(b.update(&insert(40, 28, "x"), 2).is_none());
        assert!(b.update(&delete(40, 28, 33), 2).is_none());
        assert_eq!(b.get_document(), before);
        assert_eq!(b.rev, 1, "a refused update does not advance the revision");
        // The next correct delta still applies.
        assert!(b.update(&insert(5, 5, "!"), 2).is_some());
        assert_eq!(b.get_document(), "short!");
    }

    #[test]
    fn stale_or_future_revision_is_refused() {
        let (_d, mut b) = buffer("abc");
        assert!(b.update(&insert(3, 0, "x"), 1).is_none());
        assert!(b.update(&insert(3, 0, "x"), 5).is_none());
        assert_eq!(b.get_document(), "abc");
    }

    #[test]
    fn empty_document_accepts_its_first_edit() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = Buffer::new(BufferId::next(), dir.path().join("missing.txt"));
        assert!(b.is_empty());
        let rev = b.rev + 1;
        assert!(b.update(&insert(0, 0, "hi"), rev).is_some());
        assert_eq!(b.get_document(), "hi");
        assert!(b.update(&insert(0, 0, "no"), rev + 1).is_none());
    }

    #[test]
    fn offsets_are_clamped_and_never_split_a_character() {
        let (_d, b) = buffer("aé\nb");
        let len = b.len();
        assert_eq!(b.line_of_offset(len + 100), 1);
        assert_eq!(b.offset_to_line_col(len + 100), (1, 1));
        // Byte 2 is inside "é" (bytes 1..3): it maps to the start of "é".
        assert_eq!(b.offset_to_line_col(2), (0, 1));
        let p = b.offset_to_position(2);
        assert_eq!((p.line, p.character), (0, 1));
        let p = b.offset_to_position(usize::MAX);
        assert_eq!((p.line, p.character), (1, 1));
        let (_d, e) = buffer("");
        assert_eq!(e.offset_to_line_col(7), (0, 0));
    }
}
