//! Class-name import planning for completion. Std only, pure.
//!
//! `ImportContext::parse` scans the file header ONCE (open tag, `declare`,
//! `namespace`, top-level `use` lines, plus the class-like names declared in
//! the file). `plan(fqcn)` is then O(imports), so a popup with 1000
//! candidates never rescans the source.
//!
//! Safety rule: any doubt (braced or repeated namespace, group `use`, HTML
//! before the tag, same short name already taken, no anchor) produces the
//! absolute name `\Fqcn` and NO edit. A wrong `use` is never emitted.
//! Edits are byte offsets in the exact `source` that was parsed; the caller
//! must apply them only to the same buffer revision.

const SCAN_LIMIT: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionImport {
    /// Text to put at the cursor in place of the typed token.
    pub insert_text: String,
    /// Zero-width insertion `(byte_offset, text)` for the `use` line.
    pub edit: Option<(usize, String)>,
}

#[derive(Clone, Debug)]
struct Use {
    full: String,
    short: String,
    line_start: usize,
    line_end: usize,
}

#[derive(Clone, Debug, Default)]
pub struct ImportContext {
    namespace: Option<String>,
    uses: Vec<Use>,
    /// Lowercased names of classes/interfaces/traits/enums declared here.
    declared: Vec<String>,
    /// Byte offsets just after the namespace line / last `declare` line /
    /// open tag line. Insertion anchors when there are no imports.
    ns_end: Option<usize>,
    decl_end: Option<usize>,
    open_end: Option<usize>,
    crlf: bool,
    ambiguous: bool,
    source_len: usize,
    ends_with_newline: bool,
    /// Whether the line after the chosen anchor is non-blank (cached by
    /// `parse` for the no-import case).
    next_after_anchor_nonblank: bool,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn strip_line_comment(s: &str) -> &str {
    match s.find("//") {
        Some(i) => s[..i].trim_end(),
        None => s,
    }
}

fn keyword_rest<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
    line.get(..kw.len()).filter(|h| h.eq_ignore_ascii_case(kw))?;
    let tail = &line[kw.len()..];
    tail.chars()
        .next()
        .filter(|c| c.is_whitespace())
        .map(|_| tail.trim_start())
}

fn declared_name(line: &str) -> Option<String> {
    let mut t = line.trim_start();
    if t.starts_with("//") || t.starts_with('*') || t.starts_with('#') || t.starts_with("/*") {
        return None;
    }
    loop {
        let before = t;
        for m in ["final", "abstract", "readonly"] {
            if let Some(r) = keyword_rest(t, m) {
                t = r;
            }
        }
        if std::ptr::eq(before, t) {
            break;
        }
    }
    for kw in ["class", "interface", "trait", "enum"] {
        if let Some(r) = keyword_rest(t, kw) {
            let name: String = r.chars().take_while(|c| is_word(*c)).collect();
            if !name.is_empty() {
                return Some(name.to_lowercase());
            }
        }
    }
    None
}

impl ImportContext {
    pub fn parse(source: &str) -> Self {
        let mut limit = source.len().min(SCAN_LIMIT);
        while !source.is_char_boundary(limit) {
            limit -= 1;
        }
        let mut cx = ImportContext {
            source_len: source.len(),
            ends_with_newline: source.ends_with('\n'),
            crlf: source
                .find('\n')
                .is_some_and(|i| i > 0 && source.as_bytes()[i - 1] == b'\r'),
            ambiguous: source.len() > SCAN_LIMIT,
            ..Default::default()
        };
        let mut in_block = false;
        let mut header_done = false;
        let mut saw_open = false;
        let mut offset = 0;
        for raw in source[..limit].split_inclusive('\n') {
            let line_start = offset;
            let line_end = offset + raw.len();
            offset = line_end;
            let t = raw.trim();
            if !in_block {
                if let Some(name) = declared_name(raw) {
                    cx.declared.push(name);
                }
            }
            if header_done {
                // A later namespace changes the import scope. Be conservative
                // even if recovering source places it after a class/body.
                if keyword_rest(t, "namespace").is_some() {
                    cx.ambiguous = true;
                }
                continue;
            }
            if in_block {
                if t.contains("*/") {
                    in_block = false;
                }
                continue;
            }
            if t.is_empty() || t.starts_with("//") || (t.starts_with('#') && !t.starts_with("#[")) {
                continue;
            }
            if t.starts_with("/*") {
                in_block = !t.contains("*/");
                continue;
            }
            if t.starts_with("<?php") {
                if saw_open || !t[5..].trim().is_empty() {
                    cx.ambiguous = true;
                    header_done = true;
                } else {
                    saw_open = true;
                    cx.open_end = Some(line_end);
                }
                continue;
            }
            if !saw_open {
                cx.ambiguous = true;
                header_done = true;
                continue;
            }
            if let Some(rest) = keyword_rest(t, "namespace") {
                let rest = strip_line_comment(rest);
                if cx.namespace.is_some()
                    || !cx.uses.is_empty()
                    || rest.contains('{')
                    || !rest.ends_with(';')
                {
                    cx.ambiguous = true;
                    header_done = true;
                } else {
                    cx.namespace = Some(rest.trim_end_matches(';').trim().trim_matches('\\').to_owned());
                    cx.ns_end = Some(line_end);
                }
                continue;
            }
            if t.starts_with("declare") && t.contains(';') && !t.contains('{') {
                cx.decl_end = Some(line_end);
                continue;
            }
            if let Some(rest) = keyword_rest(t, "use") {
                let body = strip_line_comment(rest);
                let Some(body) = body.strip_suffix(';') else {
                    cx.ambiguous = true;
                    header_done = true;
                    continue;
                };
                if body.contains('{') {
                    cx.ambiguous = true;
                    header_done = true;
                    continue;
                }
                let lower = body.trim_start().to_ascii_lowercase();
                if lower.starts_with("function ") || lower.starts_with("const ") {
                    continue;
                }
                for clause in body.split(',') {
                    let tokens: Vec<&str> = clause.split_whitespace().collect();
                    let (full, short) = match tokens.as_slice() {
                        [full] => (
                            full.trim_start_matches('\\'),
                            full.rsplit('\\').next().unwrap_or(full),
                        ),
                        [full, kw, alias] if kw.eq_ignore_ascii_case("as") => {
                            (full.trim_start_matches('\\'), *alias)
                        }
                        _ => {
                            cx.ambiguous = true;
                            header_done = true;
                            break;
                        }
                    };
                    if short.is_empty() || full.is_empty() {
                        cx.ambiguous = true;
                        header_done = true;
                        break;
                    }
                    cx.uses.push(Use {
                        full: full.to_owned(),
                        short: short.to_owned(),
                        line_start,
                        line_end,
                    });
                }
                continue;
            }
            // First line that is not header material: the header is over.
            header_done = true;
        }
        if cx.open_end.is_none() {
            cx.ambiguous = true;
        }
        let anchor = cx.ns_end.or(cx.decl_end).or(cx.open_end);
        cx.next_after_anchor_nonblank = anchor.is_some_and(|a| {
            source[a..]
                .lines()
                .next()
                .is_some_and(|l| !l.trim().is_empty())
        });
        cx
    }

    /// Whether the header had anything the parser does not model (braced or
    /// repeated namespace, group `use`, ...). Callers must fall back safe.
    pub fn is_ambiguous(&self) -> bool {
        self.ambiguous
    }

    /// The alias this file already binds to `fqcn` (case-insensitive), when
    /// it imports that class.
    pub fn bound_alias(&self, fqcn: &str) -> Option<&str> {
        let fq = fqcn.trim().trim_start_matches('\\');
        if fq.is_empty() {
            return None;
        }
        self.uses
            .iter()
            .find(|u| u.full.eq_ignore_ascii_case(fq))
            .map(|u| u.short.as_str())
    }

    /// Whether `short` is already owned by an import or a class-like
    /// declared in this file (case-insensitive).
    pub fn name_taken(&self, short: &str) -> bool {
        self.taken(&short.to_lowercase())
    }

    /// What a bare or leading-backslash class-like name resolves to in this
    /// file (an FQCN without a leading backslash), or None when the header
    /// is ambiguous. `extra_import` is a `(fqcn, alias)` pair a completion
    /// edit is about to add, counted as if already present.
    pub fn resolve(
        &self,
        name: &str,
        extra_import: Option<(&str, &str)>,
    ) -> Option<String> {
        if self.ambiguous {
            return None;
        }
        let n = name.trim();
        if n.is_empty() {
            return None;
        }
        if let Some(abs) = n.strip_prefix('\\') {
            return if abs.is_empty() { None } else { Some(abs.to_owned()) };
        }
        if let Some((fq, alias)) = extra_import {
            if alias.eq_ignore_ascii_case(n) {
                return Some(fq.trim_start_matches('\\').to_owned());
            }
        }
        if let Some(u) = self.uses.iter().find(|u| u.short.eq_ignore_ascii_case(n)) {
            return Some(u.full.clone());
        }
        Some(match self.namespace.as_deref() {
            Some(ns) if !ns.is_empty() => format!("{ns}\\{n}"),
            _ => n.to_owned(),
        })
    }

    fn nl(&self) -> &'static str {
        if self.crlf { "\r\n" } else { "\n" }
    }

    fn taken(&self, short_lower: &str) -> bool {
        self.uses
            .iter()
            .any(|u| u.short.to_lowercase() == short_lower)
            || self.declared.iter().any(|d| d == short_lower)
    }

    pub fn plan(&self, fqcn: &str) -> CompletionImport {
        let fq = fqcn.trim().trim_start_matches('\\');
        if fq.is_empty() {
            return CompletionImport {
                insert_text: String::new(),
                edit: None,
            };
        }
        let absolute = || CompletionImport {
            insert_text: format!("\\{fq}"),
            edit: None,
        };
        let plain = |s: &str| CompletionImport {
            insert_text: s.to_owned(),
            edit: None,
        };
        if self.ambiguous {
            return absolute();
        }
        let (ns_part, short) = match fq.rsplit_once('\\') {
            Some((n, s)) => (n, s),
            None => ("", fq),
        };
        let short_lower = short.to_lowercase();
        // Already imported (possibly under an alias): use that name.
        if let Some(u) = self.uses.iter().find(|u| u.full.eq_ignore_ascii_case(fq)) {
            return plain(&u.short);
        }
        let own_ns = self.namespace.as_deref().unwrap_or("");
        if ns_part.is_empty() {
            // Global class: bare name only in a non-namespaced file and only
            // when nothing else owns that short name.
            return if own_ns.is_empty() && !self.taken(&short_lower) {
                plain(short)
            } else {
                absolute()
            };
        }
        if ns_part.eq_ignore_ascii_case(own_ns) {
            // Same namespace: no import. A different class with this short
            // name imported here would shadow it, so that is a conflict.
            let shadowed = self
                .uses
                .iter()
                .any(|u| u.short.to_lowercase() == short_lower);
            return if shadowed { absolute() } else { plain(short) };
        }
        if self.taken(&short_lower) {
            return absolute();
        }
        let Some(edit) = self.insertion(fq) else {
            return absolute();
        };
        CompletionImport {
            insert_text: short.to_owned(),
            edit: Some(edit),
        }
    }

    fn insertion(&self, fq: &str) -> Option<(usize, String)> {
        let nl = self.nl();
        let key = fq.to_lowercase();
        if let Some(u) = self.uses.iter().find(|u| u.full.to_lowercase() > key) {
            return Some((u.line_start, format!("use {fq};{nl}")));
        }
        if let Some(last) = self.uses.last() {
            return Some(if last.line_end == self.source_len && !self.ends_with_newline {
                (last.line_end, format!("{nl}use {fq};"))
            } else {
                (last.line_end, format!("use {fq};{nl}"))
            });
        }
        let anchor = self.ns_end.or(self.decl_end).or(self.open_end)?;
        let mut text = String::new();
        if anchor == self.source_len && !self.ends_with_newline {
            text.push_str(nl);
        }
        text.push_str(nl);
        text.push_str(&format!("use {fq};{nl}"));
        if self.next_after_anchor_nonblank {
            text.push_str(nl);
        }
        Some((anchor, text))
    }
}

/// Thin one-shot API. For many candidates build `ImportContext` once.
pub fn completion_import(source: &str, fqcn: &str) -> CompletionImport {
    ImportContext::parse(source).plan(fqcn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(source: &str, fq: &str) -> (String, String) {
        let r = completion_import(source, fq);
        let mut out = source.to_owned();
        if let Some((at, text)) = &r.edit {
            out.insert_str(*at, text);
        }
        (r.insert_text, out)
    }

    #[test]
    fn first_import_after_namespace_blank_use_blank_class() {
        let src = "<?php\n\nnamespace App\\Http;\n\nclass A {}\n";
        let (ins, out) = apply(src, "App\\Services\\Invoice");
        assert_eq!(ins, "Invoice");
        assert_eq!(
            out,
            "<?php\n\nnamespace App\\Http;\n\nuse App\\Services\\Invoice;\n\nclass A {}\n"
        );
    }

    #[test]
    fn first_import_without_blank_line_adds_one() {
        let src = "<?php\nnamespace App;\nclass A {}\n";
        let (_, out) = apply(src, "Lib\\X");
        assert_eq!(out, "<?php\nnamespace App;\n\nuse Lib\\X;\n\nclass A {}\n");
    }

    #[test]
    fn no_namespace_goes_after_open_tag() {
        let src = "<?php\n\nclass A {}\n";
        let (ins, out) = apply(src, "\\Lib\\X");
        assert_eq!(ins, "X");
        assert_eq!(out, "<?php\n\nuse Lib\\X;\n\nclass A {}\n");
    }

    #[test]
    fn declare_strict_types_is_respected() {
        let src = "<?php\n\ndeclare(strict_types=1);\n\nnamespace App;\n\nclass A {}\n";
        let (_, out) = apply(src, "Lib\\X");
        assert!(out.contains("namespace App;\n\nuse Lib\\X;\n\nclass A"));
        let src = "<?php\ndeclare(strict_types=1);\n\nclass A {}\n";
        let (_, out) = apply(src, "Lib\\X");
        assert_eq!(out, "<?php\ndeclare(strict_types=1);\n\nuse Lib\\X;\n\nclass A {}\n");
    }

    #[test]
    fn sorted_between_and_after_existing_imports() {
        let src = "<?php\nnamespace App;\n\nuse A\\One;\nuse C\\Three;\n\nclass A {}\n";
        let (_, out) = apply(src, "B\\Two");
        assert!(out.contains("use A\\One;\nuse B\\Two;\nuse C\\Three;\n"));
        let (_, out) = apply(src, "D\\Four");
        assert!(out.contains("use C\\Three;\nuse D\\Four;\n\nclass"));
    }

    #[test]
    fn crlf_is_kept() {
        let src = "<?php\r\n\r\nnamespace App;\r\n\r\nclass A {}\r\n";
        let (_, out) = apply(src, "Lib\\X");
        assert_eq!(
            out,
            "<?php\r\n\r\nnamespace App;\r\n\r\nuse Lib\\X;\r\n\r\nclass A {}\r\n"
        );
    }

    #[test]
    fn already_imported_or_aliased_adds_nothing() {
        let src = "<?php\nnamespace App;\n\nuse Lib\\X;\nuse Lib\\Y as Why;\n\nclass A {}\n";
        let r = completion_import(src, "Lib\\X");
        assert_eq!((r.insert_text.as_str(), r.edit), ("X", None));
        let r = completion_import(src, "\\Lib\\Y");
        assert_eq!((r.insert_text.as_str(), r.edit), ("Why", None));
    }

    #[test]
    fn same_namespace_needs_no_import_unless_shadowed() {
        let src = "<?php\nnamespace App\\Models;\n\nclass A {}\n";
        let r = completion_import(src, "App\\Models\\User");
        assert_eq!((r.insert_text.as_str(), r.edit), ("User", None));
        let src = "<?php\nnamespace App\\Models;\n\nuse Other\\User;\n\nclass A {}\n";
        let r = completion_import(src, "App\\Models\\User");
        assert_eq!((r.insert_text.as_str(), r.edit), ("\\App\\Models\\User", None));
    }

    #[test]
    fn short_name_collisions_fall_back_to_absolute() {
        let src = "<?php\nnamespace App;\n\nuse Lib\\User;\n\nclass A {}\n";
        let r = completion_import(src, "Other\\User");
        assert_eq!((r.insert_text.as_str(), r.edit), ("\\Other\\User", None));
        // A class declared in this file with the same short name.
        let src = "<?php\nnamespace App;\n\nfinal class User {}\n";
        let r = completion_import(src, "Other\\User");
        assert_eq!((r.insert_text.as_str(), r.edit), ("\\Other\\User", None));
        // Case-insensitive.
        let src = "<?php\nnamespace App;\n\nuse Lib\\USER;\n\nclass A {}\n";
        let r = completion_import(src, "Other\\user");
        assert!(r.edit.is_none());
    }

    #[test]
    fn global_classes() {
        let r = completion_import("<?php\n\nclass A {}\n", "\\DateTime");
        assert_eq!((r.insert_text.as_str(), r.edit), ("DateTime", None));
        let r = completion_import("<?php\nnamespace App;\n\nclass A {}\n", "DateTime");
        assert_eq!((r.insert_text.as_str(), r.edit), ("\\DateTime", None));
    }

    #[test]
    fn ambiguous_headers_never_edit() {
        for src in [
            "<?php\nnamespace A { class X {} }\nnamespace B { }\n",
            "<?php\nnamespace A;\nnamespace B;\nclass X {}\n",
            "<?php\nnamespace A;\n\nuse Lib\\{One, Two};\n\nclass X {}\n",
            "<html>\n<?php\nnamespace A;\n",
            "<?php namespace A;\nclass X {}\n",
            "no open tag at all\n",
            "<?php\nnamespace A;\nuse Lib\\One as ;\n",
        ] {
            let r = completion_import(src, "Lib\\Thing");
            assert_eq!(r.insert_text, "\\Lib\\Thing", "{src:?}");
            assert!(r.edit.is_none(), "{src:?}");
        }
    }

    #[test]
    fn trait_and_closure_use_are_not_header_imports() {
        let src = "<?php\nnamespace App;\n\nclass A {\n    use Lib\\Thing;\n    function f() { return function () use ($x) {}; }\n}\n";
        let ctx = ImportContext::parse(src);
        assert!(ctx.uses.is_empty());
        let (_, out) = apply(src, "Lib\\Thing");
        assert!(out.starts_with("<?php\nnamespace App;\n\nuse Lib\\Thing;\n\nclass A"));
    }

    #[test]
    fn comments_and_function_const_imports_are_skipped() {
        let src = "<?php\n/**\n * class Fake\n */\nnamespace App;\n\n// use Nope\\Thing;\nuse function Lib\\helper;\nuse const Lib\\C;\nuse Lib\\Real; // note\n\nclass A {}\n";
        let ctx = ImportContext::parse(src);
        assert_eq!(ctx.uses.len(), 1);
        assert!(!ctx.declared.contains(&"fake".to_owned()));
        let r = ctx.plan("Lib\\Real");
        assert_eq!((r.insert_text.as_str(), r.edit), ("Real", None));
    }

    #[test]
    fn eof_without_newline_and_unicode_are_safe() {
        let src = "<?php\nnamespace App;\n\nuse Lib\\One;";
        let (_, out) = apply(src, "Lib\\Two");
        assert_eq!(out, "<?php\nnamespace App;\n\nuse Lib\\One;\nuse Lib\\Two;");
        let src = "<?php\nnamespace Ünï;";
        let (_, out) = apply(src, "Lib\\X");
        assert_eq!(out, "<?php\nnamespace Ünï;\n\nuse Lib\\X;\n");
    }

    #[test]
    fn resolve_and_bound_alias_for_the_apply_time_guard() {
        let src = "<?php\nnamespace App;\n\nuse Lib\\User;\nuse Lib\\Thing as Th;\n\nclass A {}\n";
        let ctx = ImportContext::parse(src);
        assert!(!ctx.is_ambiguous());
        assert_eq!(ctx.bound_alias("Lib\\User"), Some("User"));
        assert_eq!(ctx.bound_alias("lib\\thing"), Some("Th"));
        assert_eq!(ctx.bound_alias("Other\\User"), None);
        assert!(ctx.name_taken("user"));
        assert!(ctx.name_taken("th"));
        assert!(ctx.name_taken("a"));
        assert!(!ctx.name_taken("free"));
        assert_eq!(ctx.resolve("User", None).as_deref(), Some("Lib\\User"));
        assert_eq!(ctx.resolve("Th", None).as_deref(), Some("Lib\\Thing"));
        assert_eq!(ctx.resolve("\\Lib\\User", None).as_deref(), Some("Lib\\User"));
        assert_eq!(ctx.resolve("Local", None).as_deref(), Some("App\\Local"));
        assert_eq!(
            ctx.resolve("SupportStr", Some(("Lib\\Str", "SupportStr"))).as_deref(),
            Some("Lib\\Str")
        );
        let amb = ImportContext::parse("<?php\nnamespace A;\nnamespace B;\n");
        assert!(amb.is_ambiguous());
        assert_eq!(amb.resolve("User", None), None);
        // function/const imports neither bind nor block a class name.
        let fns = ImportContext::parse("<?php\nnamespace App;\nuse function Lib\\helper;\n");
        assert!(!fns.name_taken("helper"));
        assert_eq!(fns.resolve("helper", None).as_deref(), Some("App\\helper"));
    }

    #[test]
    fn one_parse_serves_many_candidates() {
        let src = "<?php\nnamespace App;\n\nclass A {}\n";
        let ctx = ImportContext::parse(src);
        for i in 0..1000 {
            let r = ctx.plan(&format!("Lib\\C{i}"));
            assert!(r.edit.is_some());
        }
    }
    #[test]
    fn repeated_namespace_after_class_and_scan_limit_fall_back_absolute() {
        let source = "<?php\nnamespace A;\nclass X {}\nnamespace B;\nclass Y {}\n";
        assert_eq!(completion_import(source, "Lib\\Invoice").insert_text, "\\Lib\\Invoice");
        assert!(completion_import(source, "Lib\\Invoice").edit.is_none());
        let source = format!("<?php\nnamespace A;\nclass X {{}}\n{}", " ".repeat(SCAN_LIMIT));
        assert!(completion_import(&source, "Lib\\Invoice").edit.is_none());
    }

}
