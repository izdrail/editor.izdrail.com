//! Fallback hover for `$this->name` / `$this->name(...)` in a PHP file, used
//! only when the language server gives no answer (none installed, or it has
//! nothing). It finds the declaration of `name` in the same file:
//!
//! - a property (`public string $email`, `protected $x`, or a promoted
//!   constructor parameter), with any `#[Attribute]` lines directly above it
//!   (`#[Computed]`, `#[Url]`, `#[Locked]`...);
//! - a method (`public function save(...)`);
//! - for Eloquent models, where `name` appears in `$fillable`, `$guarded`,
//!   `$hidden`, `$visible`, `$appends`, `$dates` or `$casts` (with its cast).
//!
//! - a member documented in a class docblock (`@property`, `@property-read`,
//!   `@property-write`, `@method`), shown as documented. A real declaration
//!   with the same name wins.
//!
//! Inherited members and traits are not searched. Static text scan.

/// Only PHP syntax paths get same-file member fallback, never Blade templates.
pub(crate) fn supports_path(path: &std::path::Path) -> bool {
    matches!(
        lapce_core::language::LapceLanguage::from_path_raw(path),
        Some(lapce_core::language::LapceLanguage::Php)
    )
}

const MAX: usize = 1 << 20;
const MODEL_LISTS: &[&str] = &["fillable", "guarded", "hidden", "visible", "appends", "dates", "casts", "with"];

fn is_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The member name when `col` is on `$this->name` in `line`.
pub fn member_at(line: &str, col: usize) -> Option<&str> {
    let mut col = col.min(line.len());
    while !line.is_char_boundary(col) {
        col -= 1;
    }
    let mut s = col;
    while let Some(c) = line[..s].chars().next_back() {
        if is_name(c) { s -= c.len_utf8() } else { break }
    }
    let mut e = col;
    while let Some(c) = line[e..].chars().next() {
        if is_name(c) { e += c.len_utf8() } else { break }
    }
    let before = &line[..s];
    (s < e && (before.ends_with("$this->") || before.ends_with("$this?->"))).then(|| &line[s..e])
}

/// The function name when `col` is on the name of a plain global call such as
/// `helper(` (optional leading backslash, optional space before the paren).
/// Method and static calls, `new X(`, `function f(`, `fn(` and keywords give
/// None.
pub fn function_call_at(line: &str, col: usize) -> Option<&str> {
    let mut col = col.min(line.len());
    while !line.is_char_boundary(col) {
        col -= 1;
    }
    let part = |c: char| is_name(c) || c == '\\';
    let mut s = col;
    while let Some(c) = line[..s].chars().next_back() {
        if part(c) { s -= c.len_utf8() } else { break }
    }
    let mut e = col;
    while let Some(c) = line[e..].chars().next() {
        if part(c) { e += c.len_utf8() } else { break }
    }
    let word = &line[s..e];
    let bare = word.trim_start_matches('\\');
    if bare.is_empty()
        || bare.starts_with(|c: char| c.is_ascii_digit())
        || bare.ends_with('\\')
        || !line[e..].trim_start().starts_with('(')
    {
        return None;
    }
    let before = line[..s].trim_end();
    if before.chars().last().is_some_and(|c| is_name(c) || matches!(c, '>' | ':' | '$' | '\\')) {
        // `->name(`, `::name(`, or a keyword/word right before (`new X(`,
        // `function f(`), none of which is a plain function call.
        return None;
    }
    const KEYWORDS: &[&str] = &["function", "fn", "new", "if", "while", "for", "foreach", "switch", "match", "catch", "array", "list", "isset", "unset", "empty", "exit", "die", "print", "echo", "return", "and", "or", "use", "elseif"];
    if KEYWORDS.contains(&bare.to_ascii_lowercase().as_str()) {
        return None;
    }
    Some(bare)
}

/// Markdown for a global function from index symbols: the one function named
/// `name`, looked up as `namespace\name` first, then global. Several distinct
/// definitions at the deciding level give None.
pub fn function_help(
    name: &str,
    namespace: &str,
    symbols: &[lapce_rpc::proxy::PhpIndexSymbol],
) -> Option<String> {
    let at = |q: &str| {
        let mut hits = symbols
            .iter()
            .filter(|s| s.kind == "function" && s.qualified.eq_ignore_ascii_case(q))
            .collect::<Vec<_>>();
        hits.sort_by_key(|s| (s.path.clone(), s.byte));
        hits.dedup_by(|a, b| a.path == b.path && a.byte == b.byte);
        hits
    };
    let mut hits = Vec::new();
    if !name.contains('\\') && !namespace.is_empty() {
        hits = at(&format!("{}\\{name}", namespace.trim_matches('\\')));
    }
    if hits.is_empty() {
        hits = at(name);
    }
    let [s] = hits.as_slice() else {
        return None;
    };
    let sig = s
        .attributes
        .iter()
        .find_map(|a| a.strip_prefix("php:sig:"))
        .map(|sig| format!("\n\n```php\nfunction {}{sig}\n```", s.name))
        .unwrap_or_default();
    Some(format!("**function** `{}`{sig}\n\n{}:{}", s.qualified, s.path.display(), s.line + 1))
}

/// `(property, member)` when `col` is on `member` in `$this->property->member`
/// (or `?->`). Exactly one property hop on `$this`; deeper chains and other
/// receivers give None.
pub fn property_member_at(line: &str, col: usize) -> Option<(&str, &str)> {
    let mut col = col.min(line.len());
    while !line.is_char_boundary(col) {
        col -= 1;
    }
    let mut s = col;
    while let Some(c) = line[..s].chars().next_back() {
        if is_name(c) { s -= c.len_utf8() } else { break }
    }
    let mut e = col;
    while let Some(c) = line[e..].chars().next() {
        if is_name(c) { e += c.len_utf8() } else { break }
    }
    if s >= e {
        return None;
    }
    let member = &line[s..e];
    let before = line[..s].strip_suffix("?->").or_else(|| line[..s].strip_suffix("->"))?;
    let mut ps = before.len();
    while let Some(c) = before[..ps].chars().next_back() {
        if is_name(c) { ps -= c.len_utf8() } else { break }
    }
    let property = &before[ps..];
    if property.is_empty() || property.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let head = before[..ps].strip_suffix("?->").or_else(|| before[..ps].strip_suffix("->"))?;
    let rest = head.strip_suffix("$this")?;
    if rest.chars().last().is_some_and(|c| is_name(c) || matches!(c, '$' | '>' | ':' | '\\')) {
        return None;
    }
    Some((property, member))
}

fn model_notes(text: &str, name: &str) -> Vec<String> {
    let mut notes = Vec::new();
    let mut list: Option<&str> = None;
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if let Some(l) = MODEL_LISTS.iter().find(|l| {
            line.contains(&format!("${} ", l)) || line.contains(&format!("${}=", l))
        }) {
            if line.starts_with("protected") || line.starts_with("public") || line.starts_with("private") {
                list = Some(l);
            }
        }
        let Some(l) = list else { continue };
        for q in ['\'', '"'] {
            let key = format!("{q}{name}{q}");
            if let Some(p) = line.find(&key) {
                let rest = line[p + key.len()..].trim_start();
                if l == "casts" {
                    if let Some(v) = rest.strip_prefix("=>") {
                        let v = v.trim().trim_end_matches([',', ']', ';']).trim();
                        if !v.is_empty() && v.len() <= 80 {
                            notes.push(format!("`$casts`: {v} (line {})", i + 1));
                            continue;
                        }
                    }
                }
                notes.push(format!("in `${l}` (line {})", i + 1));
            }
        }
        if line.ends_with("];") || line.ends_with(");") {
            list = None;
        }
    }
    notes
}

/// The class-docblock member called `name`: properties match exactly, methods
/// ignore case. The first docblock in the file that documents it wins.
fn documented_member(text: &str, name: &str) -> Option<String> {
    use lapce_php::phpdoc::{MemberKind, class_members};
    let mut rest = text;
    let mut blocks = 0;
    while let Some(start) = rest.find("/**") {
        blocks += 1;
        if blocks > 2000 {
            break;
        }
        let tail = &rest[start..];
        let end = tail.find("*/").map(|e| e + 2).unwrap_or(tail.len());
        for m in class_members(&tail[..end]) {
            let hit = match m.kind {
                MemberKind::Property => m.name == name,
                MemberKind::Method => m.name.eq_ignore_ascii_case(name),
            };
            if !hit {
                continue;
            }
            let (kind, shown) = match m.kind {
                MemberKind::Property => ("property", format!("${}", m.name)),
                MemberKind::Method => ("method", format!("{}()", m.name)),
            };
            let ty = m.ty.as_deref().map(|t| format!(": {t}")).unwrap_or_default();
            let mode = match (m.kind, m.is_static, m.readable, m.writable) {
                (MemberKind::Method, true, ..) => " (static)",
                (MemberKind::Property, _, true, false) => " (read-only)",
                (MemberKind::Property, _, false, true) => " (write-only)",
                _ => "",
            };
            return Some(format!(
                "**documented {kind}** `{shown}`{ty}{mode}\n\nDeclared in a class docblock (`@property` / `@method`), not in code."
            ));
        }
        rest = &tail[end.min(tail.len())..];
    }
    None
}

/// Hover for `$this->name` from project-index symbols of the owner and its
/// ancestors (inherited, trait and docblock members). Exact name only:
/// methods ignore case, properties do not. A real member wins over a
/// documented one; the first match in index order wins otherwise.
pub fn index_help(name: &str, symbols: &[lapce_rpc::proxy::PhpIndexSymbol]) -> Option<String> {
    let hit = |s: &&lapce_rpc::proxy::PhpIndexSymbol| match s.kind.as_str() {
        "method" => s.name.eq_ignore_ascii_case(name),
        "property" => s.name.trim_start_matches('$') == name,
        _ => false,
    };
    let documented = |s: &lapce_rpc::proxy::PhpIndexSymbol| s.attributes.iter().any(|a| a == "phpdoc:member");
    let s = symbols
        .iter()
        .filter(hit)
        .min_by_key(|s| documented(s))?;
    let owner = s.container.as_deref().unwrap_or("");
    let vis = s.visibility.as_deref().unwrap_or("public");
    let stat = if s.is_static { " static" } else { "" };
    let what = if documented(s) { "documented " } else { "" };
    // Set by the proxy when the property's type came from a container binding.
    let via = s
        .attributes
        .iter()
        .find_map(|a| a.strip_prefix("php:via-binding:"))
        .map(|b| format!("\n\nvia binding: {}", b.replace('>', " -> ")))
        .unwrap_or_default();
    let via = if s.attributes.iter().any(|a| a == "php:via-constructor") {
        format!("{via}\n\ntype inferred from constructor injection")
    } else {
        via
    };
    Some(format!(
        "**{what}{vis}{stat} {}** `{owner}::{}`{via}\n\n{}:{}",
        s.kind,
        s.name,
        s.path.display(),
        s.line + 1
    ))
}

/// Markdown for the hover on `$this->name`, from the file's own text.
pub fn help(text: &str, line: &str, col: usize) -> Option<String> {
    if text.len() > MAX {
        return None;
    }
    let name = member_at(line, col)?;
    let lines: Vec<&str> = text.lines().collect();
    let prop = format!("${name}");
    let mut found: Option<(usize, bool)> = None;
    for (i, raw) in lines.iter().enumerate() {
        let l = raw.trim();
        if let Some(p) = l.find("function ") {
            let rest = &l[p + 9..];
            let end = rest.find(|c: char| !is_name(c)).unwrap_or(rest.len());
            let before = &l[..p];
            let vis_ok = before.split_whitespace().all(|w| matches!(w, "public" | "protected" | "private" | "static" | "final" | "abstract"));
            if vis_ok && &rest[..end] == name {
                found = Some((i, true));
                break;
            }
            // Promoted constructor parameters, possibly on following lines.
            continue;
        }
        let declares = l.starts_with("public ") || l.starts_with("protected ") || l.starts_with("private ") || l.starts_with("var ")
            || l.starts_with("readonly ") || l.starts_with("final public");
        if declares {
            if let Some(p) = l.find(&prop) {
                if !l[p + prop.len()..].chars().next().is_some_and(is_name) {
                    found = Some((i, false));
                    break;
                }
            }
        }
    }
    let notes = model_notes(text, name);
    let (n, method) = match found {
        Some(f) => f,
        None => {
            let documented = documented_member(text, name);
            return match (documented, notes.is_empty()) {
                (Some(d), true) => Some(d),
                (Some(d), false) => Some(format!("{d}\n\n{}", notes.join("\n"))),
                (None, true) => None,
                (None, false) => Some(format!("`$this->{name}`\n\n{}", notes.join("\n"))),
            };
        }
    };
    // Attribute lines directly above (`#[Computed]`).
    let mut start = n;
    while start > 0 && lines[start - 1].trim().starts_with("#[") {
        start -= 1;
    }
    let decl: Vec<&str> = lines[start..=n].iter().map(|l| l.trim()).collect();
    let kind = if method { "method" } else { "property" };
    let mut out = format!("**{kind}** `{name}`\n```php\n{}\n```\nline {}", decl.join("\n"), n + 1);
    if !notes.is_empty() {
        out.push_str("\n\n");
        out.push_str(&notes.join("\n"));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn function_call_names() {
        let at = |line: &str, needle: &str| super::function_call_at(line, line.find(needle).unwrap() + 1).map(str::to_owned);
        assert_eq!(at("  $x = helper($a);", "helper").as_deref(), Some("helper"));
        assert_eq!(at("\\App\\helper ($a)", "helper").as_deref(), Some("App\\helper"));
        assert_eq!(at("return a(1) + b(2);", "b(").as_deref(), Some("b"));
        for (line, needle) in [
            ("$x->helper($a);", "helper"),
            ("A::helper($a);", "helper"),
            ("new Helper($a);", "Helper"),
            ("function helper($a) {}", "helper"),
            ("$f = fn($a) => $a;", "fn"),
            ("if ($a) {}", "if"),
            ("$helper($a);", "helper"),
            ("helper;", "helper"),
        ] {
            assert_eq!(at(line, needle), None, "{line}");
        }
    }
    #[test]
    fn function_help_prefers_namespace_and_needs_one_definition() {
        let sym = |q: &str, path: &str, sig: Option<&str>| lapce_rpc::proxy::PhpIndexSymbol {
            path: path.into(),
            name: q.rsplit('\\').next().unwrap().into(),
            qualified: q.into(),
            kind: "function".into(),
            namespace: String::new(),
            container: None,
            visibility: None,
            is_static: false,
            alias: None,
            target: None,
            attributes: sig.map(|s| format!("php:sig:{s}")).into_iter().collect(),
            byte: 0,
            end: 1,
            line: 6,
            column: 0,
        };
        let all = [sym("helper", "g.php", Some("(int $a): Foo")), sym("App\\helper", "n.php", Some("(): Bar"))];
        let md = super::function_help("helper", "App", &all).unwrap();
        assert!(md.contains("function helper(): Bar") && md.contains("n.php:7") && !md.contains("Foo"), "{md}");
        let md = super::function_help("helper", "Other", &all).unwrap();
        assert!(md.contains("function helper(int $a): Foo"), "{md}");
        let md = super::function_help("helper", "", &[sym("helper", "g.php", None)]).unwrap();
        assert!(!md.contains("```"), "{md}");
        assert!(super::function_help("helper", "", &[sym("helper", "a.php", None), sym("helper", "b.php", None)]).is_none());
        assert!(super::function_help("nope", "", &all).is_none());
    }

    #[test]
    fn index_help_matches_the_exact_name_and_labels_bindings() {
        let sym = |name: &str, attrs: &[&str]| lapce_rpc::proxy::PhpIndexSymbol {
            path: "A.php".into(),
            name: name.into(),
            qualified: format!("App\\Repo::{name}"),
            kind: "method".into(),
            namespace: "App".into(),
            container: Some("App\\Repo".into()),
            visibility: Some("public".into()),
            is_static: false,
            alias: None,
            target: None,
            attributes: attrs.iter().map(|a| a.to_string()).collect(),
            byte: 0,
            end: 1,
            line: 0,
            column: 0,
        };
        // A prefix query also returns findOrFail; hover must pick `find`.
        let md = super::index_help("find", &[sym("findOrFail", &[]), sym("find", &[])]).unwrap();
        assert!(md.contains("App\\Repo::find`") && !md.contains("findOrFail"), "{md}");
        assert!(super::index_help("fin", &[sym("find", &[])]).is_none());
        assert!(!md.contains("via binding"));
        let md = super::index_help("find", &[sym("find", &["php:via-binding:App\\Repo>App\\SqlRepo"])]).unwrap();
        assert!(md.contains("via binding: App\\Repo -> App\\SqlRepo"), "{md}");
        assert!(!md.contains("constructor injection"));
        let md = super::index_help("find", &[sym("find", &["php:via-constructor"])]).unwrap();
        assert!(md.contains("type inferred from constructor injection"), "{md}");
    }

    #[test]
    fn property_member_exact_shapes() {
        fn at<'a>(line: &'a str, needle: &str) -> Option<(&'a str, &'a str)> {
            super::property_member_at(line, line.find(needle).unwrap() + 1)
        }
        assert_eq!(at("        $this->repo->find($id);", "find"), Some(("repo", "find")));
        assert_eq!(at("$this?->repo?->find()", "find"), Some(("repo", "find")));
        assert_eq!(at("x($this->r2->count)", "count"), Some(("r2", "count")));
        for (line, needle) in [
            ("$this->a->b->c()", "c()"),
            ("$other->repo->find()", "find"),
            ("$thisx->repo->find()", "find"),
            ("A::$this->repo->find()", "find"),
            ("$this->repo()->find()", "find"),
            ("$this->repo->", "repo"),
        ] {
            assert_eq!(at(line, needle), None, "{line}");
        }
    }

    #[test]
    fn fallback_paths_follow_php_syntax_but_exclude_blade() {
        use std::path::Path;
        for name in ["Model.php", "Model.PHP", "artisan", "bin/console"] {
            assert!(super::supports_path(Path::new(name)), "{name}");
        }
        for name in ["view.blade.php", "VIEW.BLADE.PHP", "view.Blade.Php", "Model.php.bak", "console", "ARTISAN", "bin/Console", "view.twig", "view.js"] {
            assert!(!super::supports_path(Path::new(name)), "{name}");
        }
    }

    use super::*;

    const MODEL: &str = "<?php\nclass User extends Model\n{\n    protected $fillable = ['name', 'email'];\n    protected $hidden = [\n        'password',\n    ];\n    protected $casts = [\n        'email_verified_at' => 'datetime',\n        'is_admin' => 'boolean',\n    ];\n\n    #[Url]\n    #[Locked]\n    public string $email = '';\n\n    public function __construct(private int $id) {}\n\n    public function save(): void\n    {\n        $this->email = 'x';\n    }\n}\n";

    fn at(l: &str, m: &str) -> usize {
        l.find(m).unwrap() + 1
    }

    #[test]
    fn member_detection() {
        let l = "$this->email = $this?->save() . $other->x;";
        assert_eq!(member_at(l, at(l, "email")), Some("email"));
        assert_eq!(member_at(l, at(l, "save")), Some("save"));
        assert_eq!(member_at(l, at(l, "other")), None);
        assert_eq!(member_at(l, at(l, "x;")), None);
        assert_eq!(member_at("$this->", 7), None);
        assert_eq!(member_at("é$this->é", 11), None);
    }

    #[test]
    fn property_with_attributes_and_method() {
        let l = "$this->email = 1; $this->save();";
        let h = help(MODEL, l, at(l, "email")).unwrap();
        assert!(h.contains("#[Url]") && h.contains("#[Locked]") && h.contains("public string $email"), "{h}");
        assert!(h.contains("line 15"), "{h}");
        let h = help(MODEL, l, at(l, "save")).unwrap();
        assert!(h.contains("**method**") && h.contains("public function save"), "{h}");
    }

    #[test]
    fn model_lists_and_casts() {
        let h = help(MODEL, "$this->is_admin", 9).unwrap();
        assert!(h.contains("`$casts`: 'boolean'"), "{h}");
        let h = help(MODEL, "$this->password", 9).unwrap();
        assert!(h.contains("in `$hidden`"), "{h}");
        let h = help(MODEL, "$this->name", 9).unwrap();
        assert!(h.contains("in `$fillable`"), "{h}");
        assert!(help(MODEL, "$this->nothing", 9).is_none());
    }

    #[test]
    fn documented_members_hover_and_real_declarations_win() {
        let text = "<?php\n/**\n * @property int $score\n * @property-read string $tag\n * @method static self make()\n * @method string Label()\n * @property string $email\n */\nclass P\n{\n    public string $email = '';\n}\n";
        let h = help(text, "$this->score", 9).unwrap();
        assert!(h.contains("documented property") && h.contains("`$score`: int"), "{h}");
        let h = help(text, "$this->tag", 9).unwrap();
        assert!(h.contains("(read-only)"), "{h}");
        let h = help(text, "$this->label", 9).unwrap();
        assert!(h.contains("documented method") && h.contains("`Label()`: string"), "{h}");
        let h = help(text, "$this->make", 9).unwrap();
        assert!(h.contains("(static)"), "{h}");
        let h = help(text, "$this->email", 9).unwrap();
        assert!(h.contains("**property** `email`") && !h.contains("documented"), "{h}");
        assert!(help(text, "$this->nothing", 9).is_none());
        assert!(help("<?php /* @property int $a */ class A {}", "$this->a", 9).is_none());
    }

    #[test]
    fn index_hover_prefers_real_members_and_matches_exactly() {
        let sym = |name: &str, kind: &str, container: &str, attrs: &[&str]| lapce_rpc::proxy::PhpIndexSymbol {
            path: "src/Base.php".into(),
            name: name.into(),
            qualified: format!("{container}::{name}"),
            kind: kind.into(),
            namespace: "App".into(),
            container: Some(container.into()),
            visibility: Some("protected".into()),
            is_static: false,
            alias: None,
            target: None,
            attributes: attrs.iter().map(|a| a.to_string()).collect(),
            byte: 0,
            end: 0,
            line: 11,
            column: 0,
        };
        let symbols = vec![
            sym("helper", "method", "App\\Child", &["phpdoc:member"]),
            sym("Helper", "method", "App\\Base", &[]),
            sym("$id", "property", "App\\Base", &[]),
            sym("identity", "method", "App\\Base", &[]),
        ];
        let h = index_help("helper", &symbols).unwrap();
        assert!(h.contains("protected method") && h.contains("App\\Base::Helper") && !h.contains("documented"), "{h}");
        assert!(h.contains("src/Base.php:12"), "{h}");
        assert!(index_help("id", &symbols).unwrap().contains("property"));
        assert!(index_help("ident", &symbols).is_none(), "exact match only");
        let only_doc = vec![sym("score", "property", "App\\C", &["phpdoc:member"])];
        assert!(index_help("score", &only_doc).unwrap().contains("documented"));
    }

    #[test]
    fn never_panics() {
        for t in ["é", "$this->é", "public function", "#[", "protected $casts = ['a' =>", "function ("] {
            for c in 0..t.len() + 2 {
                let _ = help(t, t, c);
                let _ = help(MODEL, t, c);
            }
        }
        let big = "public $a;\n".repeat(90_000);
        let start = std::time::Instant::now();
        let _ = help(&big, "$this->zzz", 8);
        assert!(start.elapsed().as_secs() < 5);
        assert!(help(&"x".repeat(MAX + 1), "$this->a", 8).is_none());
    }
}
