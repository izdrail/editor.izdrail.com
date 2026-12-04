//! `@property`, `@property-read`, `@property-write` and `@method` docblock
//! members, added to the symbol graph as members of the documented class.
//!
//! Real members win: a documented member is skipped when the same class
//! already declares that name, and the completion layer drops it when an
//! inherited real member has the same name. Documented members carry the
//! `phpdoc:member` attribute so completion can label them "documented".
//! Only `@method static ...` yields a static member. Parsing lives in
//! `lapce_php::phpdoc::class_members`, the single parser for these tags.
//! Method names fold case (PHP methods are case-insensitive); property
//! names are case-sensitive.
use super::scanner::{FileSymbols, Kind, Symbol};
use lapce_php::phpdoc::{class_members, MemberKind};
use std::sync::atomic::{AtomicBool, Ordering};
use tree_sitter::Node;

pub const ATTRIBUTE: &str = "phpdoc:member";
const MAX_PER_CLASS: usize = 512;

fn source<'a>(n: Node, s: &'a str) -> &'a str {
    s.get(n.byte_range()).unwrap_or("")
}
fn doc<'a>(n: Node<'a>, s: &'a str) -> Option<(Node<'a>, &'a str)> {
    let p = n.prev_named_sibling()?;
    (p.kind() == "comment" && source(p, s).starts_with("/**"))
        .then(|| (p, source(p, s)))
}

pub fn enrich(root: Node, text: &str, out: &mut FileSymbols, cancel: &AtomicBool) {
    let mut added = Vec::<Symbol>::new();
    let mut pending = vec![root];
    while let Some(n) = pending.pop() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if matches!(
            n.kind(),
            "class_declaration"
                | "interface_declaration"
                | "trait_declaration"
                | "enum_declaration"
        ) {
            if let Some((comment, body)) = doc(n, text) {
                let name = n
                    .child_by_field_name("name")
                    .map(|c| source(c, text))
                    .unwrap_or("");
                let class = out.symbols.iter().find(|s| {
                    s.container.is_none()
                        && s.name == name
                        && matches!(
                            s.kind,
                            Kind::Class | Kind::Interface | Kind::Trait | Kind::Enum
                        )
                        && s.byte >= n.start_byte()
                        && s.byte < n.end_byte()
                });
                if let Some(class) = class.cloned() {
                    let mut count = 0;
                    for doc_member in class_members(body) {
                        let method = doc_member.kind == MemberKind::Method;
                        let is_static = doc_member.is_static;
                        let member = if method {
                            doc_member.name.clone()
                        } else {
                            format!("${}", doc_member.name)
                        };
                        let same = |s: &Symbol| {
                            s.container.as_deref() == Some(&class.qualified)
                                && (s.kind == Kind::Method) == method
                                && if method {
                                    s.name.eq_ignore_ascii_case(&member)
                                } else {
                                    s.name == member
                                }
                        };
                        if count >= MAX_PER_CLASS
                            || out.symbols.iter().any(|s| same(s))
                            || added.iter().any(|s| same(s))
                        {
                            continue;
                        }
                        count += 1;
                        let mut symbol = class.clone();
                        symbol.kind =
                            if method { Kind::Method } else { Kind::Property };
                        symbol.qualified = format!("{}::{member}", class.qualified);
                        symbol.name = member;
                        symbol.container = Some(class.qualified.clone());
                        symbol.is_static = is_static;
                        symbol.visibility = Some("public".into());
                        symbol.alias = None;
                        symbol.target = None;
                        symbol.related = vec![];
                        symbol.attributes = vec![ATTRIBUTE.into()];
                        symbol.byte = comment.start_byte();
                        symbol.end = comment.end_byte();
                        symbol.line = comment.start_position().row;
                        symbol.column = comment.start_position().column;
                        added.push(symbol);
                    }
                }
            }
        }
        let mut c = n.walk();
        pending.extend(n.named_children(&mut c));
    }
    out.symbols.extend(added);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scan(text: &str) -> FileSymbols {
        super::super::scanner::scan(text, &AtomicBool::new(false)).unwrap()
    }
    #[test]
    fn adds_documented_members_real_members_win() {
        let out = scan(
            "<?php namespace App; /**\n * @property int $id\n * @property string $name\n * @method static self make()\n * @method string label()\n */ class User { public $name; public function label() {} }",
        );
        let find = |q: &str| {
            out.symbols
                .iter()
                .filter(|s| s.qualified == q)
                .collect::<Vec<_>>()
        };
        let id = find("App\\User::$id");
        assert_eq!(id.len(), 1);
        assert_eq!(id[0].kind, Kind::Property);
        assert_eq!(id[0].attributes, vec![ATTRIBUTE.to_string()]);
        assert!(!id[0].is_static);
        let make = find("App\\User::make");
        assert_eq!(make.len(), 1);
        assert!(make[0].is_static);
        let name = find("App\\User::$name");
        assert_eq!(name.len(), 1, "real property wins");
        assert!(name[0].attributes.is_empty());
        let label = find("App\\User::label");
        assert_eq!(label.len(), 1, "real method wins");
        assert!(label[0].attributes.is_empty());
    }
    #[test]
    fn needs_a_docblock_and_ignores_plain_comments() {
        let out = scan(
            "<?php /* @property int $a */ class A {} // @method foo()\nclass B {}",
        );
        assert!(!out
            .symbols
            .iter()
            .any(|s| s.attributes.iter().any(|a| a == ATTRIBUTE)));
    }
    #[test]
    fn method_names_fold_case_property_names_do_not() {
        let out = scan(
            "<?php /**\n * @method string Label()\n * @property int $Id\n * @property int $id\n */ class A { public function label() {} public $ID; }",
        );
        let documented = out
            .symbols
            .iter()
            .filter(|s| s.attributes.iter().any(|a| a == ATTRIBUTE))
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>();
        assert!(
            !documented.contains(&"Label"),
            "real label() wins: {documented:?}"
        );
        assert!(
            documented.contains(&"$Id") && documented.contains(&"$id"),
            "{documented:?}"
        );
    }
    #[test]
    fn enum_final_and_attributed_classes_are_read() {
        for decl in [
            "enum E: string { case A = 'a'; }",
            "final class E {}",
            "#[Attr] class E {}",
            "#[Attr] final class E {}",
            "abstract class E {}",
            "interface E {}",
            "trait E {}",
        ] {
            let out = scan(&format!("<?php namespace App; /**\n * @property int $id\n * @method static make()\n */ {decl}"));
            let members = out
                .symbols
                .iter()
                .filter(|s| s.attributes.iter().any(|a| a == ATTRIBUTE))
                .map(|s| s.qualified.as_str())
                .collect::<Vec<_>>();
            assert_eq!(members.len(), 2, "{decl}: {members:?}");
            assert!(
                members.contains(&"App\\E::$id")
                    && members.contains(&"App\\E::make"),
                "{decl}: {members:?}"
            );
        }
    }
    #[test]
    fn bogus_tags_do_not_make_members() {
        let out = scan("<?php /**\n * @method Closure(int): void hook()\n * @property int Some text about $var\n */ class A {}");
        assert!(
            !out.symbols
                .iter()
                .any(|s| s.attributes.iter().any(|a| a == ATTRIBUTE)),
            "{:?}",
            out.symbols.iter().map(|s| &s.qualified).collect::<Vec<_>>()
        );
    }
}
