//! Declared property types on the symbol graph: typed properties and
//! constructor-promoted parameters. A property whose declared type is a single
//! class gets `related = [class]` and the attribute `php:type`; promoted
//! parameters become real Property symbols (attribute `php:promoted`) because
//! PHP makes them properties. Unions, intersections, builtin types, `self`,
//! `static` and untyped properties record no type. No source execution.
use super::{
    laravel::resolve,
    scanner::{FileSymbols, Kind, Symbol},
};
use std::sync::atomic::{AtomicBool, Ordering};
use tree_sitter::Node;

pub const TYPE_ATTRIBUTE: &str = "php:type";
pub const PROMOTED_ATTRIBUTE: &str = "php:promoted";
const MAX_PER_CLASS: usize = 512;
const BUILTIN: &[&str] = &[
    "string", "int", "float", "bool", "array", "mixed", "object", "callable",
    "iterable", "null", "false", "true", "void", "never", "self", "static",
    "parent",
];
fn source<'a>(n: Node, s: &'a str) -> &'a str {
    s.get(n.byte_range()).unwrap_or("")
}
/// The single class named by a type node, resolved; a leading `?` is allowed.
fn class_type(n: Node, s: &str, ns: &str, symbols: &[Symbol]) -> Option<String> {
    let text = source(n, s).trim().trim_start_matches('?');
    if text.is_empty()
        || text.contains(['|', '&', '(', ' ', '?'])
        || BUILTIN.contains(&text.to_ascii_lowercase().as_str())
    {
        return None;
    }
    Some(resolve(text, ns, symbols))
}
pub fn enrich(root: Node, s: &str, out: &mut FileSymbols, cancel: &AtomicBool) {
    // Cheap prefilter: nothing to record without a typed member or promotion.
    if !s.contains("class") {
        return;
    }
    let mut added: Vec<Symbol> = Vec::new();
    let mut pending = vec![root];
    let mut visited = 0;
    while let Some(n) = pending.pop() {
        visited += 1;
        if visited > 50_000 || cancel.load(Ordering::Relaxed) {
            break;
        }
        if n.kind() != "class_declaration" {
            let mut c = n.walk();
            pending.extend(n.named_children(&mut c));
            continue;
        }
        let Some(name_node) = n.child_by_field_name("name") else {
            continue;
        };
        let Some(class) = out
            .symbols
            .iter()
            .find(|sym| {
                sym.kind == Kind::Class
                    && sym.byte == name_node.start_byte()
                    && sym.name == source(name_node, s)
            })
            .cloned()
        else {
            continue;
        };
        let Some(body) = n.child_by_field_name("body") else {
            continue;
        };
        let mut c = body.walk();
        let members: Vec<_> = body.named_children(&mut c).collect();
        let mut count = 0;
        for member in &members {
            if member.kind() == "property_declaration" {
                let Some(ty) = member.child_by_field_name("type") else {
                    continue;
                };
                let Some(ty) = class_type(ty, s, &class.namespace, &out.symbols) else {
                    continue;
                };
                let mut pc = member.walk();
                for element in member
                    .named_children(&mut pc)
                    .filter(|e| e.kind() == "property_element")
                {
                    let Some(var) = element.child_by_field_name("name") else {
                        continue;
                    };
                    if let Some(sym) = out.symbols.iter_mut().find(|sym| {
                        sym.kind == Kind::Property
                            && sym.byte == var.start_byte()
                            && sym.container.as_deref() == Some(&class.qualified)
                    }) {
                        sym.related = vec![ty.clone()];
                        sym.attributes.push(TYPE_ATTRIBUTE.into());
                    }
                }
            }
            let is_ctor = member.kind() == "method_declaration"
                && member
                    .child_by_field_name("name")
                    .is_some_and(|m| source(m, s).eq_ignore_ascii_case("__construct"));
            if !is_ctor {
                continue;
            }
            let Some(params) = member.child_by_field_name("parameters") else {
                continue;
            };
            let mut pc = params.walk();
            let promoted: Vec<_> = params
                .named_children(&mut pc)
                .filter(|p| p.kind() == "property_promotion_parameter")
                .collect();
            for param in promoted {
                let Some(var) = param.child_by_field_name("name") else {
                    continue;
                };
                let name = source(var, s).to_owned();
                if count >= MAX_PER_CLASS
                    || out.symbols.iter().chain(added.iter()).any(|sym| {
                        sym.kind == Kind::Property
                            && sym.container.as_deref() == Some(&class.qualified)
                            && sym.name == name
                    })
                {
                    continue;
                }
                count += 1;
                let mut vc = param.walk();
                let visibility = param
                    .named_children(&mut vc)
                    .find(|v| v.kind() == "visibility_modifier")
                    .map(|v| source(v, s).trim().to_owned())
                    .unwrap_or_else(|| "public".into());
                let ty = param
                    .child_by_field_name("type")
                    .and_then(|t| class_type(t, s, &class.namespace, &out.symbols));
                let mut attributes = vec![PROMOTED_ATTRIBUTE.to_owned()];
                if ty.is_some() {
                    attributes.push(TYPE_ATTRIBUTE.into());
                }
                let start = var.start_position();
                added.push(Symbol {
                    qualified: format!("{}::{name}", class.qualified),
                    name,
                    kind: Kind::Property,
                    namespace: class.namespace.clone(),
                    container: Some(class.qualified.clone()),
                    visibility: Some(visibility),
                    is_static: false,
                    alias: None,
                    target: None,
                    attributes,
                    related: ty.into_iter().collect(),
                    byte: var.start_byte(),
                    end: var.end_byte(),
                    line: start.row,
                    column: start.column,
                });
            }
        }
    }
    out.symbols.extend(added);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scan(text: &str) -> FileSymbols {
        super::super::scanner::scan(text, &AtomicBool::new(false)).unwrap()
    }
    fn prop<'a>(out: &'a FileSymbols, q: &str) -> Vec<&'a Symbol> {
        out.symbols
            .iter()
            .filter(|s| s.kind == Kind::Property && s.qualified == q)
            .collect()
    }
    const HEAD: &str = "<?php namespace App\\Http; use App\\Repo\\UserRepo; use App\\Contracts\\Mailer as Mail;\n";
    #[test]
    fn promoted_parameters_become_typed_properties() {
        let out = scan(&format!(
            "{HEAD}class C {{ public function __construct(private readonly UserRepo $repo, protected ?Mail $mail, public int $n, public $loose, public \\App\\Other $full, public A|B $union) {{}} }}"
        ));
        let repo = prop(&out, "App\\Http\\C::$repo");
        assert_eq!(repo.len(), 1);
        assert_eq!(repo[0].related, vec!["App\\Repo\\UserRepo".to_string()]);
        assert_eq!(repo[0].visibility.as_deref(), Some("private"));
        assert!(repo[0].attributes.contains(&PROMOTED_ATTRIBUTE.to_string()));
        assert!(repo[0].attributes.contains(&TYPE_ATTRIBUTE.to_string()));
        let mail = prop(&out, "App\\Http\\C::$mail");
        assert_eq!(mail[0].related, vec!["App\\Contracts\\Mailer".to_string()]);
        assert_eq!(mail[0].visibility.as_deref(), Some("protected"));
        // Builtin, untyped and union types: a property, but no type recorded.
        for q in ["$n", "$loose", "$union"] {
            let p = prop(&out, &format!("App\\Http\\C::{q}"));
            assert_eq!(p.len(), 1, "{q}");
            assert!(p[0].related.is_empty(), "{q}");
            assert!(!p[0].attributes.contains(&TYPE_ATTRIBUTE.to_string()), "{q}");
        }
        assert_eq!(
            prop(&out, "App\\Http\\C::$full")[0].related,
            vec!["App\\Other".to_string()]
        );
    }
    #[test]
    fn typed_properties_record_their_class() {
        let out = scan(&format!(
            "{HEAD}class C {{ private UserRepo $repo; public ?Mail $mail = null; public int $n; public $x; protected static UserRepo $shared; private self $me; }}"
        ));
        assert_eq!(
            prop(&out, "App\\Http\\C::$repo")[0].related,
            vec!["App\\Repo\\UserRepo".to_string()]
        );
        assert_eq!(
            prop(&out, "App\\Http\\C::$mail")[0].related,
            vec!["App\\Contracts\\Mailer".to_string()]
        );
        assert_eq!(
            prop(&out, "App\\Http\\C::$shared")[0].related,
            vec!["App\\Repo\\UserRepo".to_string()]
        );
        for q in ["$n", "$x", "$me"] {
            assert!(prop(&out, &format!("App\\Http\\C::{q}"))[0].related.is_empty(), "{q}");
        }
    }
    #[test]
    fn existing_property_is_not_duplicated_and_other_methods_do_not_promote() {
        let out = scan(&format!(
            "{HEAD}class C {{ public UserRepo $repo; public function __construct(public UserRepo $repo2) {{}} public function other(private UserRepo $nope) {{}} }}"
        ));
        assert_eq!(prop(&out, "App\\Http\\C::$repo").len(), 1);
        assert_eq!(prop(&out, "App\\Http\\C::$repo2").len(), 1);
        assert!(prop(&out, "App\\Http\\C::$nope").is_empty());
    }
}
