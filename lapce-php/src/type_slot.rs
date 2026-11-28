//! Is the cursor in the type slot of a function/method/closure parameter?
//! Pure text scan over the bounded, comment/string-blanked prefix that
//! `Document::cursor_context` already builds. Used as a fallback for the
//! incomplete code a user types (`__construct(Us|`, `(private |`) where
//! tree-sitter yields ERROR/MISSING nodes instead of `named_type`.
//!
//! Conservative: unknown or ambiguous text returns false (falls back to the
//! existing `Expression` context), never a guessed Type.

const MODIFIERS: &[&str] = &["public", "protected", "private", "readonly", "final"];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `s` ends with the whole word `w`, not as the tail of `$w`, `x_w`, `->w`
/// or `::w`.
fn ends_with_word(s: &str, w: &str) -> bool {
    if !s.ends_with(w) {
        return false;
    }
    match s[..s.len() - w.len()].chars().next_back() {
        None => true,
        Some(c) => !(is_word(c) || matches!(c, '$' | '>' | ':' | '\\')),
    }
}

/// Text before the opening `(` introduces a function-like parameter list:
/// `function name`, `function &name`, `function` (closure), `fn` (arrow).
fn opens_parameters(before: &str) -> bool {
    let t = before.trim_end();
    let t = t.strip_suffix('&').map(str::trim_end).unwrap_or(t);
    if ends_with_word(t, "function") || ends_with_word(t, "fn") {
        return true;
    }
    let name_start = t
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map(|(i, _)| i)
        .unwrap_or(t.len());
    if name_start == t.len() {
        return false;
    }
    let head = t[..name_start].trim_end();
    let head = head.strip_suffix('&').map(str::trim_end).unwrap_or(head);
    ends_with_word(head, "function")
}

/// The text after the last comma that is not inside nested brackets.
fn last_parameter(segment: &str) -> &str {
    let mut depth = 0i32;
    let mut start = 0;
    for (i, b) in segment.bytes().enumerate() {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => start = i + 1,
            _ => {}
        }
    }
    &segment[start..]
}

/// Remove leading `#[...]` attribute groups. `None` when one is unterminated
/// (the cursor is inside the attribute, not in a type slot).
fn skip_attributes(mut s: &str) -> Option<&str> {
    s = s.trim_start();
    while s.starts_with("#[") {
        let mut depth = 0i32;
        let mut end = None;
        for (i, b) in s.bytes().enumerate() {
            match b {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        s = s[end?..].trim_start();
    }
    Some(s)
}

const MEMBER_MODIFIERS: &[&str] = &[
    "public",
    "protected",
    "private",
    "readonly",
    "static",
    "var",
    "final",
];
/// Lowercase keywords that start something other than a type.
const NOT_TYPES: &[&str] = &[
    "function", "const", "use", "case", "fn", "abstract", "class", "interface", "trait",
    "enum", "namespace", "return", "new", "echo", "if", "else",
];

/// Shared tail: `text` is what follows the slot opener (modifiers, then a
/// partial type). `ends_ws` says whether the original text ended in
/// whitespace. With `require_modifier` at least one modifier must be present.
fn type_text(text: &str, ends_ws: bool, mods: &[&str], require_modifier: bool) -> bool {
    if text.contains('=') || text.contains('$') {
        return false;
    }
    let mut words: Vec<&str> = text.split_whitespace().collect();
    let mut seen_modifier = false;
    while words
        .first()
        .is_some_and(|w| mods.contains(&w.to_ascii_lowercase().as_str()))
    {
        words.remove(0);
        seen_modifier = true;
    }
    if require_modifier && !seen_modifier {
        return false;
    }
    if words.is_empty() {
        return true;
    }
    if NOT_TYPES.contains(&words[0]) {
        return false;
    }
    let joined: String = words.concat();
    if !joined
        .chars()
        .all(|c| is_word(c) || matches!(c, '\\' | '?' | '|' | '&' | '(' | ')'))
    {
        return false;
    }
    if joined.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    // `Foo ` is a complete type: the name position follows. `Foo |` and `?`
    // continue the type.
    if ends_ws && !matches!(joined.chars().next_back(), Some('|' | '?' | '(')) {
        return false;
    }
    true
}

fn slot_text(param: &str) -> bool {
    let Some(rest) = skip_attributes(param) else {
        return false;
    };
    type_text(rest, param.ends_with(char::is_whitespace), MODIFIERS, false)
}

pub fn parameter_type_slot(prefix: &str) -> bool {
    let mut stack: Vec<(u8, usize)> = Vec::new();
    for (i, b) in prefix.bytes().enumerate() {
        match b {
            b'(' | b'[' | b'{' => stack.push((b, i)),
            b')' | b']' | b'}' => {
                stack.pop();
            }
            _ => {}
        }
    }
    let Some(&(open, at)) = stack.last() else {
        return false;
    };
    if open != b'(' || !opens_parameters(&prefix[..at]) {
        return false;
    }
    slot_text(last_parameter(&prefix[at + 1..]))
}

/// Innermost unclosed bracket of `prefix`, as `(byte, index)`.
fn innermost_open(prefix: &str) -> Option<(u8, usize)> {
    let mut stack: Vec<(u8, usize)> = Vec::new();
    for (i, b) in prefix.bytes().enumerate() {
        match b {
            b'(' | b'[' | b'{' => stack.push((b, i)),
            b')' | b']' | b'}' => {
                stack.pop();
            }
            _ => {}
        }
    }
    stack.last().copied()
}

/// Byte index of the `(` matching the `)` that ends `s`.
fn matching_open(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (i, b) in s.bytes().enumerate().rev() {
        match b {
            b')' => depth += 1,
            b'(' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `function f(...): |`, `fn(...): ?|`, `function () use ($a): |`.
pub fn return_type_slot(prefix: &str) -> bool {
    let Some(colon) = prefix.rfind(':') else {
        return false;
    };
    let before = prefix[..colon].trim_end();
    // `::` is a static access, not a return-type colon.
    if prefix[..colon].ends_with(':') || !before.ends_with(')') {
        return false;
    }
    let after = &prefix[colon + 1..];
    if !type_text(after, after.ends_with(char::is_whitespace), &[], false) {
        return false;
    }
    let Some(open) = matching_open(before) else {
        return false;
    };
    let head = before[..open].trim_end();
    if opens_parameters(head) {
        return true;
    }
    // Closure with a use clause: `function () use ($a): T`.
    if let Some(rest) = head.strip_suffix("use") {
        let rest = rest.trim_end();
        if ends_with_word(head, "use") && rest.ends_with(')') {
            if let Some(open) = matching_open(rest) {
                return opens_parameters(&rest[..open]);
            }
        }
    }
    false
}

/// `public Foo|`, `private ?Us|`, `protected static readonly Us|` directly in
/// a class-like body. At least one modifier is required so that a statement
/// start is never mistaken for a type.
pub fn property_type_slot(prefix: &str) -> bool {
    let Some((b'{', at)) = innermost_open(prefix) else {
        return false;
    };
    let header = prefix[..at].rsplit([';', '{', '}']).next().unwrap_or("");
    if !header
        .split(|c: char| !is_word(c))
        .any(|w| matches!(w, "class" | "trait" | "enum" | "interface"))
    {
        return false;
    }
    let body = &prefix[at + 1..];
    let start = body.rfind([';', '{', '}']).map(|i| i + 1).unwrap_or(0);
    let stmt = &body[start..];
    let Some(rest) = skip_attributes(stmt) else {
        return false;
    };
    type_text(
        rest,
        stmt.ends_with(char::is_whitespace),
        MEMBER_MODIFIERS,
        true,
    )
}

/// `catch (Foo|`, `catch (Foo | Ba`.
pub fn catch_type_slot(prefix: &str) -> bool {
    let Some((b'(', at)) = innermost_open(prefix) else {
        return false;
    };
    if !ends_with_word(prefix[..at].trim_end(), "catch") {
        return false;
    }
    let seg = &prefix[at + 1..];
    type_text(seg, seg.ends_with(char::is_whitespace), &[], false)
}

/// `$x instanceof Us|`.
pub fn instanceof_slot(prefix: &str) -> bool {
    let t = prefix.trim_end_matches(|c: char| is_word(c) || c == '\\');
    t.ends_with(char::is_whitespace) && ends_with_word(t.trim_end(), "instanceof")
}

/// Any type position this module can recognise from text.
pub fn type_slot(prefix: &str) -> bool {
    parameter_type_slot(prefix)
        || return_type_slot(prefix)
        || property_type_slot(prefix)
        || catch_type_slot(prefix)
        || instanceof_slot(prefix)
}

#[cfg(test)]
mod tests {
    use super::parameter_type_slot as slot;

    #[test]
    fn constructor_and_method_slots() {
        for p in [
            "public function __construct(",
            "public function __construct(Us",
            "public function __construct(\\App\\Mo",
            "public function __construct(private ",
            "public function __construct(private readonly ",
            "public function __construct(private readonly Us",
            "public function __construct(?Us",
            "public function __construct(Foo|",
            "public function __construct(Foo | Ba",
            "public function __construct(Foo $a, ",
            "public function __construct(Foo $a, Ba",
            "public function __construct(\n    Foo $a,\n    private ",
            "public function __construct(#[SensitiveParameter] ",
            "function (",
            "function &name(Us",
            "$f = fn(Us",
            "static function (A $a, B",
            "function foo(array $x = [1, 2], Ba",
            "function foo(Foo $a = new Foo(1, 2), Ba",
        ] {
            assert!(slot(p), "{p:?}");
        }
    }

    #[test]
    fn not_a_slot() {
        for p in [
            "",
            "public function __construct(Foo ",
            "public function __construct(Foo $",
            "public function __construct(Foo $a",
            "public function __construct(Foo $a = ",
            "public function __construct(Foo $a = new Ba",
            "public function __construct(Foo ...",
            "public function __construct(#[Attr(",
            "public function __construct(private readonly Foo ",
            "foo(Us",
            "$this->foo(Us",
            "new Foo(Us",
            "if (Us",
            "while (",
            "function foo() { bar(Us",
            "public function __construct(Foo $a) { Us",
            "function foo(array $x = [Us",
            "$x->function(Us",
            "Foo::fn(Us",
            "my_function(Us",
        ] {
            assert!(!slot(p), "{p:?}");
        }
    }

    #[test]
    fn unicode_and_digits() {
        assert!(slot("function f(Ünï"));
        assert!(!slot("function f(1x"));
    }
    use super::{catch_type_slot, instanceof_slot, property_type_slot, return_type_slot, type_slot};

    #[test]
    fn return_types() {
        for p in [
            "function f(): ",
            "function f(): Us",
            "public function f(int $a, array $b = [1, 2]): ?Us",
            "$f = fn($x): Us",
            "function () use ($a, $b): Us",
            "public function f(): Foo|",
            "abstract protected function f(\\Foo $a): \\App\\Mo",
        ] {
            assert!(return_type_slot(p), "{p:?}");
            assert!(type_slot(p), "{p:?}");
        }
        for p in [
            "function f()",
            "function f(): Foo ",
            "$a ? foo() : Ba",
            "$a ? $b : Ba",
            "Foo::bar(): Us",
            "if (x()): Us",
            "match ($x) { 1: Us",
            "function f($a) { return g(): Us",
            "switch ($a) { case 1: Us",
        ] {
            assert!(!return_type_slot(p), "{p:?}");
        }
    }

    #[test]
    fn property_types() {
        for p in [
            "class A {\n    public Us",
            "class A {\n    private ?Us",
            "class A {\n    protected static readonly Us",
            "final class A extends B implements C {\n    public function f() {}\n    public Us",
            "trait T { var Us",
            "enum E { public const X = 1; private Us",
            "$o = new class { public Us",
            "class A { #[Col(1)] public Us",
        ] {
            assert!(property_type_slot(p), "{p:?}");
            assert!(type_slot(p), "{p:?}");
        }
        for p in [
            "class A {\n    Us",
            "class A {\n    public function ",
            "class A {\n    public function f",
            "class A {\n    public const ",
            "class A {\n    public Foo ",
            "class A {\n    public Foo $a",
            "class A {\n    public Foo $a = ",
            "class A {\n    use Us",
            "class A {\n    public function f() { public Us",
            "function f() { private Us",
            "if ($a) { public Us",
        ] {
            assert!(!property_type_slot(p), "{p:?}");
        }
    }

    #[test]
    fn catch_and_instanceof() {
        for p in ["try {} catch (", "try {} catch (Us", "catch (Foo|Ba", "catch (Foo | Ba"] {
            assert!(catch_type_slot(p), "{p:?}");
        }
        for p in ["catch (Foo $e", "catch (Foo ", "foo(Us", "} catch"] {
            assert!(!catch_type_slot(p), "{p:?}");
        }
        for p in ["$x instanceof ", "$x instanceof Us", "if ($a instanceof \\App\\Mo"] {
            assert!(instanceof_slot(p), "{p:?}");
        }
        for p in ["$x instanceof", "$x instanceof $y", "xinstanceof Us", "$x->instanceof Us", "instanceof_ Us"] {
            assert!(!instanceof_slot(p), "{p:?}");
        }
    }
}
