//! Declared return types and signatures of global functions (helpers). Every
//! function whose parameter list fits in 200 bytes gets `php:sig:(params): Ret`.
//! A function whose
//! declared return type is a single class gets the attribute
//! `php:return:<FQCN>`. Unions, intersections, builtin types, `self`,
//! `static`, `void` and missing return types record nothing; without a declared
//! type a docblock `@return` naming one class is used. Methods are not covered. No source execution.
use super::{
    laravel::resolve,
    scanner::{FileSymbols, Kind},
};
use std::sync::atomic::{AtomicBool, Ordering};
use tree_sitter::Node;

pub const RETURN_ATTRIBUTE: &str = "php:return:";
pub const SIGNATURE_ATTRIBUTE: &str = "php:sig:";
const MAX_SIGNATURE: usize = 200;
const MAX_FUNCTIONS: usize = 4096;
const BUILTIN: &[&str] = &[
    "string", "int", "float", "bool", "array", "mixed", "object", "callable",
    "iterable", "null", "false", "true", "void", "never", "self", "static",
    "parent",
];

pub fn enrich(root: Node, s: &str, out: &mut FileSymbols, cancel: &AtomicBool) {
    // Cheap prefilter: nothing to record without a function.
    if !s.contains("function") {
        return;
    }
    let mut pending = vec![root];
    let mut visited = 0;
    let mut recorded = 0;
    while let Some(n) = pending.pop() {
        visited += 1;
        if visited > 50_000 || recorded >= MAX_FUNCTIONS || cancel.load(Ordering::Relaxed) {
            break;
        }
        if n.kind() == "function_definition" {
            if let Some(name) = n.child_by_field_name("name") {
                let at = name.start_byte();
                let found = out
                    .symbols
                    .iter()
                    .position(|sym| sym.kind == Kind::Function && sym.byte == at);
                if let Some(i) = found {
                    let ret = n
                        .child_by_field_name("return_type")
                        .map(|ty| s.get(ty.byte_range()).unwrap_or("").trim());
                    if let Some(sig) = signature(n, s, ret) {
                        out.symbols[i].attributes.push(format!("{SIGNATURE_ATTRIBUTE}{sig}"));
                    }
                    let single = ret
                        .map(|t| t.trim_start_matches('?'))
                        .filter(|text| {
                            !text.is_empty()
                                && !text.contains(['|', '&', '(', ' ', '?'])
                                && !BUILTIN.contains(&text.to_ascii_lowercase().as_str())
                        });
                    // A declared type wins. Without one, a docblock `@return`
                    // naming a single class is used (never a union, array,
                    // template name, conditional or builtin).
                    let documented = if ret.is_none() {
                        n.prev_named_sibling()
                            .filter(|p| p.kind() == "comment")
                            .and_then(|p| s.get(p.byte_range()))
                            .and_then(doc_return_class)
                    } else {
                        None
                    };
                    if let Some(text) = single.or(documented) {
                        let ns = out.symbols[i].namespace.clone();
                        let class = resolve(text, &ns, &out.symbols);
                        out.symbols[i].attributes.push(format!("{RETURN_ATTRIBUTE}{class}"));
                    }
                    recorded += 1;
                }
            }
        }
        let mut c = n.walk();
        pending.extend(n.named_children(&mut c));
    }
}

/// The class named by the first `@return` of a `/** */` docblock, as written.
/// `Foo`, `\\App\\Foo`, `?Foo` and `Foo<int, Bar>` (generic arguments dropped)
/// qualify. Unions, intersections, arrays (`Foo[]`), conditionals, builtin and
/// self/static names, and names declared by `@template` in the same docblock
/// give None.
fn doc_return_class(comment: &str) -> Option<&str> {
    if !comment.starts_with("/**") {
        return None;
    }
    let tag = comment.find("@return")?;
    let rest = comment[tag + 7..].trim_start();
    // `@returns` and other tags starting with the same letters are not it.
    if comment[tag + 7..].starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    let mut ty = &rest[..end];
    // Generic arguments may contain spaces; only the head matters.
    if let Some(lt) = ty.find('<') {
        ty = &ty[..lt];
    } else if rest[end..].trim_start().starts_with('<') {
        return None;
    }
    let ty = ty.trim_start_matches('?');
    if ty.is_empty()
        || !ty.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '\\'))
        || ty.starts_with(|c: char| c.is_ascii_digit())
        || BUILTIN.contains(&ty.to_ascii_lowercase().as_str())
    {
        return None;
    }
    let templated = comment.match_indices("@template").any(|(i, _)| {
        comment[i + 9..]
            .split_whitespace()
            .next()
            .is_some_and(|name| name == ty)
    });
    (!templated).then_some(ty)
}

/// `(params): Return` with whitespace collapsed, or None when the parameter
/// list is missing or the text is longer than MAX_SIGNATURE bytes (long
/// default values): no truncated signature is ever stored.
fn signature(function: Node, s: &str, ret: Option<&str>) -> Option<String> {
    let params = function.child_by_field_name("parameters")?;
    let params = s.get(params.byte_range())?;
    let mut text = params
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("( ", "(")
        .replace(" )", ")");
    if let Some(ret) = ret.filter(|r| !r.is_empty()) {
        text.push_str(": ");
        text.push_str(&ret.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    (text.len() <= MAX_SIGNATURE).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::scanner::Symbol;
    fn scan(text: &str) -> FileSymbols {
        super::super::scanner::scan(text, &AtomicBool::new(false)).unwrap()
    }
    fn returns(out: &FileSymbols, name: &str) -> Vec<String> {
        out.symbols
            .iter()
            .filter(|s: &&Symbol| s.kind == Kind::Function && s.name == name)
            .flat_map(|s| s.attributes.iter())
            .filter_map(|a| a.strip_prefix(RETURN_ATTRIBUTE).map(str::to_owned))
            .collect()
    }
    const HEAD: &str = "<?php namespace App\\Support; use App\\Repo\\UserRepo; use App\\Contracts\\Mailer as Mail;\n";
    #[test]
    fn single_class_return_types_are_recorded() {
        let out = scan(&format!(
            "{HEAD}function repo(): UserRepo {{}} function mail(): ?Mail {{}} function full(): \\Other\\Thing {{}} function local(): Local {{}}\nif (! function_exists('wrapped')) {{ function wrapped(): UserRepo {{}} }}"
        ));
        assert_eq!(returns(&out, "repo"), ["App\\Repo\\UserRepo"]);
        assert_eq!(returns(&out, "mail"), ["App\\Contracts\\Mailer"]);
        assert_eq!(returns(&out, "full"), ["Other\\Thing"]);
        assert_eq!(returns(&out, "local"), ["App\\Support\\Local"]);
        assert_eq!(returns(&out, "wrapped"), ["App\\Repo\\UserRepo"]);
    }
    #[test]
    fn builtin_union_and_missing_types_record_nothing() {
        let out = scan(&format!(
            "{HEAD}function a(): string {{}} function b(): A|B {{}} function c(): A&B {{}} function d(): void {{}} function e() {{}} function f(): static {{}} function g(): array {{}}"
        ));
        for n in ["a", "b", "c", "d", "e", "f", "g"] {
            assert!(returns(&out, n).is_empty(), "{n}");
        }
        // Methods are not functions.
        let out = scan(&format!("{HEAD}class C {{ public function m(): UserRepo {{}} }}"));
        assert!(out.symbols.iter().all(|s| !s.attributes.iter().any(|a| a.starts_with(RETURN_ATTRIBUTE))));
    }
    #[test]
    fn signatures_are_recorded_whole_or_not_at_all() {
        let long = "x".repeat(300);
        let out = scan(&format!(
            "{HEAD}function a(UserRepo $r, int $n = 5): ?Mail {{}} function b() {{}} function c(\n  string $s,\n  array $o = []\n): void {{}} function d($v = '{long}') {{}}"
        ));
        let sig = |n: &str| {
            out.symbols
                .iter()
                .filter(|s| s.kind == Kind::Function && s.name == n)
                .flat_map(|s| s.attributes.iter())
                .find_map(|a| a.strip_prefix(SIGNATURE_ATTRIBUTE).map(str::to_owned))
        };
        assert_eq!(sig("a").as_deref(), Some("(UserRepo $r, int $n = 5): ?Mail"));
        assert_eq!(sig("b").as_deref(), Some("()"));
        assert_eq!(sig("c").as_deref(), Some("(string $s, array $o = []): void"));
        assert_eq!(sig("d"), None);
        // Methods get no signature attribute.
        let out = scan(&format!("{HEAD}class C {{ public function m(int $a) {{}} }}"));
        assert!(out.symbols.iter().all(|s| !s.attributes.iter().any(|a| a.starts_with(SIGNATURE_ATTRIBUTE))));
    }
    #[test]
    fn docblock_return_is_a_fallback_for_single_classes_only() {
        let out = scan(&format!(
            "{HEAD}/** @return UserRepo */ function a() {{}}\n/** @return \\Other\\Thing */ function b() {{}}\n/** @return ?Mail */ function c() {{}}\n/** @return Collection<int, UserRepo> */ function d() {{}}\n/** @return UserRepo|null */ function e() {{}}\n/** @return UserRepo[] */ function f() {{}}\n/** @return string */ function g() {{}}\n/** @return ($x is null ? A : B) */ function h($x) {{}}\n/**\n * @template T\n * @return T\n */ function i() {{}}\n/** @return UserRepo */ function j(): Mail {{}}\n/* @return UserRepo */ function k() {{}}\n/** @returns UserRepo */ function l() {{}}\nif (! function_exists('w')) {{\n    /** @return UserRepo */\n    function w() {{}}\n}}"
        ));
        assert_eq!(returns(&out, "a"), ["App\\Repo\\UserRepo"]);
        assert_eq!(returns(&out, "b"), ["Other\\Thing"]);
        assert_eq!(returns(&out, "c"), ["App\\Contracts\\Mailer"]);
        assert_eq!(returns(&out, "d"), ["App\\Support\\Collection"]);
        assert_eq!(returns(&out, "w"), ["App\\Repo\\UserRepo"]);
        // A declared type wins over the docblock.
        assert_eq!(returns(&out, "j"), ["App\\Contracts\\Mailer"]);
        for n in ["e", "f", "g", "h", "i", "k", "l"] {
            assert!(returns(&out, n).is_empty(), "{n}");
        }
    }
}
