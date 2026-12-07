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
pub const CONSTRUCTOR_INJECTED_ATTRIBUTE: &str = "php:constructor-injected";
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
    if text.is_empty() || text.contains(['&', '(', ' ', '?']) {
        return None;
    }
    // A nullable union has exactly one object type and null. Other unions
    // remain ambiguous, including Foo|false, since not every value has members.
    let arms = text.split('|').map(str::trim).collect::<Vec<_>>();
    let classes = arms
        .iter()
        .filter(|arm| !BUILTIN.contains(&arm.to_ascii_lowercase().as_str()))
        .copied()
        .collect::<Vec<_>>();
    if classes.len() != 1
        || arms.iter().any(|arm| {
            arm.is_empty()
                || (BUILTIN.contains(&arm.to_ascii_lowercase().as_str())
                    && *arm != "null")
        })
    {
        return None;
    }
    Some(resolve(classes[0], ns, symbols))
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
                let Some(ty) = class_type(ty, s, &class.namespace, &out.symbols)
                else {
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
                && member.child_by_field_name("name").is_some_and(|m| {
                    source(m, s).eq_ignore_ascii_case("__construct")
                });
            if !is_ctor {
                continue;
            }
            let Some(params) = member.child_by_field_name("parameters") else {
                continue;
            };
            let mut pc = params.walk();
            let parameters: Vec<_> = params.named_children(&mut pc).collect();
            let constructor_params: Vec<_> = parameters
                .iter()
                .filter(|p| {
                    matches!(
                        p.kind(),
                        "simple_parameter" | "property_promotion_parameter"
                    )
                })
                .filter_map(|param| {
                    let var = param.child_by_field_name("name")?;
                    let ty = param.child_by_field_name("type")?;
                    let ty = class_type(ty, s, &class.namespace, &out.symbols)?;
                    Some((source(var, s).to_owned(), ty))
                })
                .collect();
            // Plain constructor parameters become a project property only
            // when the constructor explicitly assigns `$this->x = $x`.
            // This is syntax-only analysis; no constructor is executed.
            let mut known_properties: std::collections::HashSet<String> = out
                .symbols
                .iter()
                .chain(added.iter())
                .filter(|sym| {
                    sym.kind == Kind::Property
                        && sym.container.as_deref() == Some(&class.qualified)
                })
                .map(|sym| sym.name.trim_start_matches('$').to_owned())
                .collect();
            let mut stack =
                vec![member.child_by_field_name("body").unwrap_or(*member)];
            let mut seen = 0usize;
            while let Some(node) = stack.pop() {
                seen += 1;
                if seen > 20_000
                    || added.len() >= MAX_PER_CLASS
                    || cancel.load(Ordering::Relaxed)
                {
                    break;
                }
                if node.kind() == "assignment_expression" {
                    let left = node.child_by_field_name("left");
                    let right = node.child_by_field_name("right");
                    if let (Some(left), Some(right)) = (left, right) {
                        let object = left.child_by_field_name("object");
                        let prop = left.child_by_field_name("name");
                        let param = if right.kind() == "variable_name" {
                            constructor_params
                                .iter()
                                .find(|(name, _)| name == source(right, s))
                        } else {
                            None
                        };
                        if left.kind() == "member_access_expression"
                            && object.is_some_and(|o| source(o, s) == "$this")
                            && prop.is_some()
                        {
                            if let (Some(prop), Some((_, ty))) = (prop, param) {
                                let name = format!("${}", source(prop, s));
                                if known_properties
                                    .insert(name.trim_start_matches('$').to_owned())
                                {
                                    let start = prop.start_position();
                                    added.push(Symbol {
                                        qualified: format!(
                                            "{}::{}",
                                            class.qualified, name
                                        ),
                                        name,
                                        kind: Kind::Property,
                                        namespace: class.namespace.clone(),
                                        container: Some(class.qualified.clone()),
                                        visibility: Some("public".into()),
                                        is_static: false,
                                        alias: None,
                                        target: None,
                                        attributes: vec![
                                            CONSTRUCTOR_INJECTED_ATTRIBUTE.into(),
                                            TYPE_ATTRIBUTE.into(),
                                        ],
                                        related: vec![ty.clone()],
                                        byte: prop.start_byte(),
                                        end: prop.end_byte(),
                                        line: start.row,
                                        column: start.column,
                                    });
                                }
                            }
                        }
                    }
                }
                let mut children = node.walk();
                stack.extend(node.named_children(&mut children));
            }
            for param in parameters
                .into_iter()
                .filter(|p| p.kind() == "property_promotion_parameter")
            {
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
            assert!(
                !p[0].attributes.contains(&TYPE_ATTRIBUTE.to_string()),
                "{q}"
            );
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
            assert!(
                prop(&out, &format!("App\\Http\\C::{q}"))[0]
                    .related
                    .is_empty(),
                "{q}"
            );
        }
    }
    #[test]
    fn constructor_injected_plain_parameters_record_only_explicit_this_assignments()
    {
        let out = scan(&format!(
            "{HEAD}use App\\Repo\\Repo; class C {{ private function __construct(Repo $repo, ?Mail $mail, Repo|null $also_mail, A|B $ambiguous, Repo|false $false_union, \\App\\Thing $full) {{ $this->repo = $repo; $this->mail = $mail; $this->also_mail = $also_mail; $this->choice = $ambiguous; $this->flagged = $false_union; $other = $full; $this->full = $full; }} }}"
        ));
        let injected = |name: &str| prop(&out, &format!("App\\Http\\C::${name}"));
        assert_eq!(injected("repo")[0].related, vec!["App\\Repo\\Repo"]);
        assert!(
            injected("repo")[0]
                .attributes
                .contains(&CONSTRUCTOR_INJECTED_ATTRIBUTE.to_string())
        );
        assert_eq!(injected("mail")[0].related, vec!["App\\Contracts\\Mailer"]);
        assert!(injected("choice").is_empty());
        assert!(injected("other").is_empty());
        assert_eq!(injected("full")[0].related, vec!["App\\Thing"]);
        assert!(injected("flagged").is_empty());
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
