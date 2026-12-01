//! Built-in PHP formatter backed by the Mago library (`mago-formatter`).
//!
//! No process, server or PHP install is involved: the buffer text is formatted
//! in this process, so unsaved edits are what gets formatted and nothing is read
//! from or written to disk (the caller passes the buffer snapshot).
//!
//! Mago is the default formatter for every PHP file (see
//! `external_format::resolve`), except where the project configures Pint or
//! php-cs-fixer, which keep precedence. A `mago.toml` is not required; when one
//! exists in the file's directory or an ancestor, its `[formatter]` table is
//! honoured for `preset` (`default`, `psr-12`, `laravel`, `drupal`),
//! `print-width`, `tab-width`, `use-tabs` and `end-of-line`; other keys are
//! ignored. The target PHP version is Mago's default (latest).
//!
//! Limits: invalid PHP is not formatted (a parse error, reported as `Err`);
//! Blade templates (`*.blade.php`) are not PHP and are skipped by the caller;
//! the whole document is formatted (no range formatting in this Mago version).
use std::{borrow::Cow, path::Path};

use mago_allocator::LocalArena;
use mago_formatter::{
    Formatter,
    presets::FormatterPreset,
    settings::{EndOfLine, FormatSettings},
};
use mago_php_version::PHPVersion;
use mago_span::HasSpan;

/// The Mago project file; optional, it only supplies formatter settings.
pub const CONFIG_FILE: &str = "mago.toml";

/// Largest `mago.toml` that is read.
const MAX_CONFIG_BYTES: u64 = 256 * 1024;

/// Format PHP source with `settings`. `Err` carries the parse error text; the
/// source is never modified in that case.
pub fn format_php(source: &str, settings: FormatSettings) -> Result<String, String> {
    let arena = LocalArena::new();
    let formatter = Formatter::new(&arena, PHPVersion::default(), settings);
    let formatted = formatter
        .format_code(
            Cow::Borrowed(b"buffer.php"),
            Cow::Owned(source.as_bytes().to_vec()),
        )
        .map_err(|error| {
            let (line, column) = line_column(source, error.span().start.offset as usize);
            format!("{error} (line {line}, column {column})")
        })?;
    String::from_utf8(formatted.to_vec()).map_err(|error| error.to_string())
}

/// 1-based line and column (in characters) of a byte `offset` in `source`.
/// An offset past the end, or inside a character, is clamped.
pub fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let mut end = offset.min(source.len());
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    let before = &source[..end];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, column)
}

/// Format the buffer text of `file` the way the default path does: settings from
/// the nearest `mago.toml` (else defaults). `Err` is a message for the user,
/// including the parse error's line and column. Blade templates are refused.
pub fn format_buffer(file: &Path, text: &str) -> Result<String, String> {
    if file.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".blade.php")) {
        return Err("Blade templates are not PHP; Mago cannot format them.".into());
    }
    if file.extension().and_then(|e| e.to_str()) != Some("php") {
        return Err("Mago formats .php files only.".into());
    }
    let settings = match project_root(file) {
        Some(root) => settings_from_file(&root.join(CONFIG_FILE)),
        None => FormatterPreset::Default.settings(),
    };
    format_php(text, settings)
}

/// Settings from the `[formatter]` table of the `mago.toml` text `config`, on top
/// of the named preset (default when absent or unknown). Unreadable TOML gives the
/// defaults.
pub fn settings_from_config(config: &str) -> FormatSettings {
    let table = config
        .parse::<toml::Table>()
        .ok()
        .and_then(|root| root.get("formatter").and_then(|v| v.as_table().cloned()))
        .unwrap_or_default();
    let preset = match table.get("preset").and_then(|v| v.as_str()) {
        Some(name) => match name.split('@').next().unwrap_or("") {
            "psr-12" => FormatterPreset::Psr12,
            "laravel" => FormatterPreset::Pint,
            "drupal" => FormatterPreset::Drupal,
            _ => FormatterPreset::Default,
        },
        None => FormatterPreset::Default,
    };
    let mut settings = preset.settings();
    if let Some(width) = table.get("print-width").and_then(|v| v.as_integer()) {
        if (20..=1000).contains(&width) {
            settings.print_width = width as usize;
        }
    }
    if let Some(width) = table.get("tab-width").and_then(|v| v.as_integer()) {
        if (1..=16).contains(&width) {
            settings.tab_width = width as usize;
        }
    }
    if let Some(tabs) = table.get("use-tabs").and_then(|v| v.as_bool()) {
        settings.use_tabs = tabs;
    }
    if let Some(eol) = table.get("end-of-line").and_then(|v| v.as_str()) {
        settings.end_of_line = match eol {
            "auto" => EndOfLine::Auto,
            "crlf" => EndOfLine::Crlf,
            "cr" => EndOfLine::Cr,
            _ => EndOfLine::Lf,
        };
    }
    settings
}

/// Settings for the project whose `mago.toml` is `config_file`.
pub fn settings_from_file(config_file: &Path) -> FormatSettings {
    match std::fs::metadata(config_file) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_CONFIG_BYTES => {
            std::fs::read_to_string(config_file)
                .map(|text| settings_from_config(&text))
                .unwrap_or_else(|_| FormatterPreset::Default.settings())
        }
        _ => FormatterPreset::Default.settings(),
    }
}

/// The directory (the file's directory or an ancestor) holding a `mago.toml`.
pub fn project_root(file: &Path) -> Option<std::path::PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|dir| dir.join(CONFIG_FILE).is_file())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UGLY: &str = "<?php\nfunction foo( $a,$b ){return $a+$b;}\n$x=[1,2,   3];\n";

    fn default_settings() -> FormatSettings {
        FormatterPreset::Default.settings()
    }

    #[test]
    fn formats_unsaved_text_and_is_idempotent() {
        let once = format_php(UGLY, default_settings()).unwrap();
        assert_ne!(once, UGLY);
        assert!(once.contains("function foo($a, $b)"), "{once}");
        assert!(once.contains("return $a + $b;"), "{once}");
        assert!(once.contains("[1, 2, 3]"), "{once}");
        let twice = format_php(&once, default_settings()).unwrap();
        assert_eq!(once, twice);
    }

    #[test]
    fn already_formatted_text_is_unchanged() {
        let once = format_php(UGLY, default_settings()).unwrap();
        assert_eq!(format_php(&once, default_settings()).unwrap(), once);
    }

    #[test]
    fn invalid_php_is_an_error_not_a_rewrite() {
        assert!(format_php("<?php\nfunction (((( {\n", default_settings()).is_err());
        assert!(format_php("<?php\n$a = ;\n", default_settings()).is_err());
    }

    #[test]
    fn non_php_text_around_php_is_kept() {
        let html = "<h1>Title</h1>\n<?php echo  $a ;?>\n<p>end</p>\n";
        let out = format_php(html, default_settings()).unwrap();
        assert!(out.contains("<h1>Title</h1>"), "{out}");
        assert!(out.contains("<p>end</p>"), "{out}");
    }

    #[test]
    fn config_sets_width_tabs_and_preset() {
        let settings = settings_from_config(
            "[formatter]\npreset = \"psr-12@latest\"\nprint-width = 80\ntab-width = 2\nuse-tabs = true\nend-of-line = \"crlf\"\n",
        );
        assert_eq!(settings.print_width, 80);
        assert_eq!(settings.tab_width, 2);
        assert!(settings.use_tabs);
        assert!(matches!(settings.end_of_line, EndOfLine::Crlf));
    }

    #[test]
    fn bad_or_missing_config_gives_defaults() {
        let defaults = default_settings();
        for text in ["", "not = [toml", "[formatter]\nprint-width = 5\ntab-width = 99\n"] {
            let settings = settings_from_config(text);
            assert_eq!(settings.print_width, defaults.print_width, "{text}");
            assert_eq!(settings.tab_width, defaults.tab_width, "{text}");
        }
    }

    #[test]
    fn use_tabs_changes_the_output() {
        let src = "<?php\nif ($a) {\n$b = 1;\n}\n";
        let mut tabs = default_settings();
        tabs.use_tabs = true;
        let out = format_php(src, tabs).unwrap();
        assert!(out.contains("\t$b = 1;"), "{out}");
        let spaces = format_php(src, default_settings()).unwrap();
        assert!(spaces.contains("    $b = 1;"), "{spaces}");
    }

    #[test]
    fn line_column_counts_lines_and_chars() {
        assert_eq!(line_column("abc", 0), (1, 1));
        assert_eq!(line_column("ab\ncd", 4), (2, 2));
        assert_eq!(line_column("é\nxé", 5), (2, 2));
        assert_eq!(line_column("é", 1), (1, 1));
        assert_eq!(line_column("ab", 99), (1, 3));
    }

    #[test]
    fn format_buffer_reports_line_and_column_for_invalid_php() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.php");
        let err = format_buffer(&file, "<?php\n\n$a = ;\n").unwrap_err();
        assert!(err.contains("line 3"), "{err}");
        assert!(err.contains("column"), "{err}");
        let ok = format_buffer(&file, "<?php\n$x=[1,2,   3];\n").unwrap();
        assert!(ok.contains("[1, 2, 3]"), "{ok}");
    }

    #[test]
    fn format_buffer_refuses_blade_and_non_php() {
        let dir = tempfile::tempdir().unwrap();
        assert!(format_buffer(&dir.path().join("a.blade.php"), "<?php\n").is_err());
        assert!(format_buffer(&dir.path().join("a.rs"), "<?php\n").is_err());
    }

    #[test]
    fn project_root_finds_mago_toml_in_an_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("app/Http")).unwrap();
        let file = dir.path().join("app/Http/C.php");
        std::fs::write(&file, "<?php\n").unwrap();
        assert_eq!(project_root(&file), None);
        std::fs::write(dir.path().join(CONFIG_FILE), "[formatter]\n").unwrap();
        assert_eq!(project_root(&file).as_deref(), Some(dir.path()));
    }
}
