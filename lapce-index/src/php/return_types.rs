//! Declared return types of global functions (helpers). A function whose
//! declared return type is a single class gets the attribute
//! `php:return:<FQCN>`. Unions, intersections, builtin types, `self`,
//! `static`, `void` and missing return types record nothing. Docblock
//! `@return` is not read here. Methods are not covered. No source execution.
use super::{
    laravel::resolve,
    scanner::{FileSymbols, Kind},
};
use std::sync::atomic::{AtomicBool, Ordering};
use tree_sitter::Node;

pub const RETURN_ATTRIBUTE: &str = "php:return:";
const MAX_FUNCTIONS: usize = 4096;
const BUILTIN: &[&str] = &[
    "string", "int", "float", "bool", "array", "mixed", "object", "callable",
    "iterable", "null", "false", "true", "void", "never", "self", "static",
    "parent",
];

pub fn enrich(root: Node, s: &str, out: &mut FileSymbols, cancel: &AtomicBool) {
    // Cheap prefilter: a typed function has `)` then `:` somewhere.
    if !s.contains("function") || !s.contains(':') {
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
            if let (Some(name), Some(ty)) = (
                n.child_by_field_name("name"),
                n.child_by_field_name("return_type"),
            ) {
                let text = s.get(ty.byte_range()).unwrap_or("").trim().trim_start_matches('?');
                let single = !text.is_empty()
                    && !text.contains(['|', '&', '(', ' ', '?'])
                    && !BUILTIN.contains(&text.to_ascii_lowercase().as_str());
                if single {
                    let at = name.start_byte();
                    let found = out
                        .symbols
                        .iter()
                        .position(|sym| sym.kind == Kind::Function && sym.byte == at);
                    if let Some(i) = found {
                        let ns = out.symbols[i].namespace.clone();
                        let class = resolve(text, &ns, &out.symbols);
                        out.symbols[i].attributes.push(format!("{RETURN_ATTRIBUTE}{class}"));
                        recorded += 1;
                    }
                }
            }
        }
        let mut c = n.walk();
        pending.extend(n.named_children(&mut c));
    }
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
}
