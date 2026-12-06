//! Laravel metadata on the existing PHP symbol graph. No source execution or
//! separate framework index. Called only with Composer evidence of Laravel.
use super::scanner::{FileSymbols, Kind, Symbol};
use std::sync::atomic::{AtomicBool, Ordering};
use tree_sitter::Node;
fn source<'a>(n: Node, s: &'a str) -> &'a str {
    s.get(n.byte_range()).unwrap_or("")
}
fn class_name<'a>(n: Node, s: &'a str) -> Option<&'a str> {
    n.child_by_field_name("name").map(|n| source(n, s))
}
fn doc<'a>(n: Node<'a>, s: &'a str) -> Option<(Node<'a>, &'a str)> {
    let p = n.prev_named_sibling()?;
    (p.kind() == "comment" && source(p, s).starts_with("/**"))
        .then(|| (p, source(p, s)))
}
fn resolve(name: &str, ns: &str, symbols: &[Symbol]) -> String {
    if name.starts_with('\\') {
        return name.trim_start_matches('\\').into();
    }
    let (head, tail) = name.split_once('\\').unwrap_or((name, ""));
    if let Some(import) = symbols.iter().find(|s| {
        s.kind == Kind::Import
            && s.namespace == ns
            && s.alias
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case(head))
    }) {
        if let Some(target) = &import.target {
            return if tail.is_empty() {
                target.clone()
            } else {
                format!("{target}\\{tail}")
            };
        }
    }
    if ns.is_empty() {
        name.into()
    } else {
        format!("{ns}\\{name}")
    }
}
fn role_name(parent: &str) -> Option<&'static str> {
    match parent {
        "Illuminate\\Database\\Eloquent\\Model"
        | "Illuminate\\Foundation\\Auth\\User"
        | "Illuminate\\Database\\Eloquent\\Relations\\Pivot" => {
            Some("eloquent-model")
        }
        "Illuminate\\Support\\Facades\\Facade" => Some("facade"),
        "Illuminate\\Support\\ServiceProvider" => Some("service-provider"),
        "Illuminate\\Foundation\\Http\\FormRequest" => Some("form-request"),
        "Illuminate\\Console\\Command" => Some("artisan-command"),
        "Illuminate\\Contracts\\Queue\\ShouldQueue" => Some("queued-job"),
        "Illuminate\\Support\\Collection"
        | "Illuminate\\Database\\Eloquent\\Collection" => Some("collection"),
        _ => None,
    }
}
fn role(class: &Symbol) -> Option<&'static str> {
    class.related.iter().find_map(|p| role_name(p))
}
const ROLE_ATTRIBUTES: &[&str] = &[
    "laravel:eloquent-model",
    "laravel:facade",
    "laravel:service-provider",
    "laravel:form-request",
    "laravel:artisan-command",
    "laravel:queued-job",
    "laravel:collection",
];
/// Longest inheritance chain followed by [`resolve_inherited_roles`].
pub const MAX_ROLE_DEPTH: usize = 32;
/// Project-level pass over the merged index: a class that extends (or
/// implements) a project class that has a Laravel role gets the same role,
/// however many files and levels apart. Per-file `enrich` only sees direct
/// framework parents. Parents are walked breadth first over `related` with a
/// visited set (cycles end) and a depth cap. Nothing is persisted: run it on
/// the live snapshot after every cache load or reconcile, so a changed base
/// file can never leave a stale role in the sidecar. Returns the number of
/// classes that gained a role. Only the role attribute is promoted: scope
/// aliases, relation tags and facade `@method` symbols still come from the
/// per-file `enrich`, which runs only for classes with a direct role, so a
/// transitive subclass does not get them (groundwork only).
pub fn resolve_inherited_roles(
    files: &mut std::collections::BTreeMap<std::path::PathBuf, FileSymbols>,
) -> usize {
    use std::collections::{HashMap, HashSet, VecDeque};
    let class_like = |k: &Kind| {
        matches!(k, Kind::Class | Kind::Interface | Kind::Trait | Kind::Enum)
    };
    let has_role = |s: &Symbol| {
        s.attributes.iter().any(|a| ROLE_ATTRIBUTES.contains(&a.as_str()))
    };
    // Roles are taken only from `laravel:*` attributes, which per-file
    // `enrich` sets only with Composer evidence of Laravel. A project that
    // merely extends an `Illuminate\` class without that evidence (say,
    // only illuminate/database) gets nothing. No attribute anywhere: exit.
    if !files.values().flat_map(|f| &f.symbols).any(|s| has_role(s)) {
        return 0;
    }
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();
    let mut direct: HashMap<String, String> = HashMap::new();
    // Two declarations of the same FQCN (in two files, or twice in one file)
    // make that name ambiguous: as an ancestor it contributes nothing, so no
    // role is ever taken from a guess about which declaration is meant.
    let mut ambiguous: HashSet<String> = HashSet::new();
    for file in files.values() {
        for sym in file.symbols.iter().filter(|s| class_like(&s.kind)) {
            let key = sym.qualified.to_lowercase();
            if parents.contains_key(&key) {
                ambiguous.insert(key.clone());
            }
            parents.insert(key.clone(), sym.related.clone());
            if let Some(attr) = sym
                .attributes
                .iter()
                .find(|a| ROLE_ATTRIBUTES.contains(&a.as_str()))
            {
                direct.insert(key, attr.clone());
            }
        }
    }
    let mut gained = 0;
    for file in files.values_mut() {
        for sym in file.symbols.iter_mut().filter(|s| s.kind == Kind::Class) {
            if has_role(&*sym) || sym.related.is_empty() {
                continue;
            }
            let mut seen = HashSet::new();
            let mut queue: VecDeque<(String, usize)> =
                sym.related.iter().map(|p| (p.clone(), 1)).collect();
            let mut found = None;
            while let Some((name, depth)) = queue.pop_front() {
                if depth > MAX_ROLE_DEPTH {
                    continue;
                }
                let key = name.trim_start_matches('\\').to_lowercase();
                if !seen.insert(key.clone()) {
                    continue;
                }
                if ambiguous.contains(&key) {
                    continue;
                }
                if let Some(attr) = direct.get(&key) {
                    found = Some(attr.clone());
                    break;
                }
                if let Some(next) = parents.get(&key) {
                    queue.extend(next.iter().map(|p| (p.clone(), depth + 1)));
                }
            }
            if let Some(attr) = found {
                sym.attributes.push(attr);
                gained += 1;
            }
        }
    }
    gained
}
fn scope_attribute(
    method: Node,
    s: &str,
    namespace: &str,
    symbols: &[Symbol],
) -> bool {
    let Some(attrs) = method.child_by_field_name("attributes") else {
        return false;
    };
    let mut nodes = vec![attrs];
    while let Some(node) = nodes.pop() {
        if node.kind() == "attribute" {
            if let Some(name) = node.named_child(0) {
                if resolve(source(name, s), namespace, symbols)
                    == "Illuminate\\Database\\Eloquent\\Attributes\\Scope"
                {
                    return true;
                }
            }
        }
        let mut c = node.walk();
        nodes.extend(node.named_children(&mut c));
    }
    false
}
/// Enrich only statically evidenced declarations. Alias locations point to real
/// source methods/comments, preserving exact byte ranges for navigation.
pub fn enrich(root: Node, s: &str, out: &mut FileSymbols, cancel: &AtomicBool) {
    let mut pending = vec![root];
    let mut visited = 0;
    let mut aliases = Vec::new();
    while let Some(n) = pending.pop() {
        visited += 1;
        if visited > 50_000 || cancel.load(Ordering::Relaxed) {
            break;
        }
        if n.kind() == "class_declaration" {
            let Some(name) = class_name(n, s) else {
                continue;
            };
            let Some(index) = out.symbols.iter().position(|sym| {
                sym.kind == Kind::Class
                    && sym.byte
                        == n.child_by_field_name("name").unwrap().start_byte()
                    && sym.name == name
            }) else {
                continue;
            };
            let class = out.symbols[index].clone();
            let Some(kind) = role(&class) else {
                continue;
            };
            out.symbols[index]
                .attributes
                .push(format!("laravel:{kind}"));
            if let Some(body) = n.child_by_field_name("body") {
                let mut c = body.walk();
                for method in body
                    .named_children(&mut c)
                    .filter(|m| m.kind() == "method_declaration")
                {
                    let Some(method_name) = class_name(method, s) else {
                        continue;
                    };
                    let Some(original) = out
                        .symbols
                        .iter()
                        .find(|sym| {
                            sym.kind == Kind::Method
                                && sym.container.as_deref() == Some(&class.qualified)
                                && sym.name == method_name
                        })
                        .cloned()
                    else {
                        continue;
                    };
                    if kind == "eloquent-model" {
                        let legacy = method_name
                            .strip_prefix("scope")
                            .filter(|n| n.starts_with(char::is_uppercase));
                        let attribute_scope = scope_attribute(
                            method,
                            s,
                            &class.namespace,
                            &out.symbols,
                        );
                        let callable = legacy
                            .map(|n| {
                                let mut chars = n.chars();
                                chars
                                    .next()
                                    .map(|first| {
                                        first.to_lowercase().collect::<String>()
                                            + chars.as_str()
                                    })
                                    .unwrap_or_default()
                            })
                            .or_else(|| {
                                attribute_scope.then(|| method_name.to_owned())
                            });
                        if let Some(callable) = callable {
                            if original.visibility.as_deref() != Some("private")
                                && aliases.len() < 4096
                                && !out.symbols.iter().any(|sym| {
                                    sym.container == original.container
                                        && sym.name == callable
                                        && sym.name != method_name
                                })
                            {
                                let mut alias = original.clone();
                                alias.name = callable.clone();
                                alias.qualified =
                                    format!("{}::{callable}", class.qualified);
                                alias.target = Some(original.qualified.clone());
                                alias.visibility = Some("public".into());
                                alias.is_static = true;
                                alias.attributes.push("laravel:local-scope".into());
                                aliases.push(alias);
                            }
                        }
                        // Actual relationship methods already exist as native members.
                        // Add a role only when a return directly calls a known relation.
                        if let Some(body) = method.child_by_field_name("body") {
                            let mut c = body.walk();
                            if let Some(ret) = body
                                .named_children(&mut c)
                                .find(|n| n.kind() == "return_statement")
                            {
                                let mut c = ret.walk();
                                if let Some(call) = ret
                                    .named_children(&mut c)
                                    .find(|n| n.kind() == "member_call_expression")
                                {
                                    if call
                                        .child_by_field_name("object")
                                        .is_some_and(|o| source(o, s) == "$this")
                                    {
                                        if let Some(relation) = call
                                            .child_by_field_name("name")
                                            .map(|n| source(n, s))
                                            .filter(|name| {
                                                matches!(
                                                    *name,
                                                    "hasOne"
                                                        | "hasMany"
                                                        | "belongsTo"
                                                        | "belongsToMany"
                                                        | "hasOneThrough"
                                                        | "hasManyThrough"
                                                        | "morphOne"
                                                        | "morphMany"
                                                        | "morphTo"
                                                        | "morphToMany"
                                                        | "morphedByMany"
                                                )
                                            })
                                        {
                                            if let Some(symbol) =
                                                out.symbols.iter_mut().find(|sym| {
                                                    sym.qualified
                                                        == original.qualified
                                                })
                                            {
                                                symbol.attributes.push(format!(
                                                    "laravel:relation:{relation}"
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if kind == "facade" {
                if let Some((comment, body)) = doc(n, s) {
                    for line in body.lines() {
                        let line = line
                            .trim()
                            .trim_start_matches('/')
                            .trim_start_matches('*')
                            .trim();
                        let Some(rest) = line.strip_prefix("@method ") else {
                            continue;
                        };
                        let Some(rest) = rest.strip_prefix("static ") else {
                            continue;
                        };
                        let Some((head, _)) = rest.split_once('(') else {
                            continue;
                        };
                        let Some(name) =
                            head.split_whitespace().last().filter(|name| {
                                !name.is_empty()
                                    && name
                                        .chars()
                                        .all(|c| c.is_alphanumeric() || c == '_')
                            })
                        else {
                            continue;
                        };
                        if aliases.len() >= 4096
                            || aliases.iter().any(|sym: &Symbol| {
                                sym.container.as_deref() == Some(&class.qualified)
                                    && sym.name == name
                            })
                            || out.symbols.iter().any(|sym| {
                                sym.container.as_deref() == Some(&class.qualified)
                                    && sym.name == name
                            })
                        {
                            continue;
                        }
                        let mut symbol = class.clone();
                        symbol.kind = Kind::Method;
                        symbol.name = name.into();
                        symbol.qualified = format!("{}::{name}", class.qualified);
                        symbol.container = Some(class.qualified.clone());
                        symbol.is_static = true;
                        symbol.visibility = Some("public".into());
                        symbol.attributes = vec!["laravel:facade-phpdoc".into()];
                        symbol.byte = comment.start_byte();
                        symbol.end = comment.end_byte();
                        symbol.line = comment.start_position().row;
                        symbol.column = comment.start_position().column;
                        symbol.target = Some(class.qualified.clone());
                        aliases.push(symbol);
                    }
                }
            }
        }
        let mut c = n.walk();
        pending.extend(n.named_children(&mut c));
    }
    out.symbols.extend(aliases);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roles_and_false_scope_attributes_are_conservative() {
        let text = r#"<?php namespace App;
        use Illuminate\Support\ServiceProvider;
        use Illuminate\Foundation\Http\FormRequest;
        use Illuminate\Console\Command;
        use Illuminate\Contracts\Queue\ShouldQueue;
        use Illuminate\Support\Collection;
        class Provider extends ServiceProvider {}
        class Request extends FormRequest {}
        class Task extends Command {}
        class Job implements ShouldQueue {}
        class Items extends Collection {}
        class Invoice extends \Illuminate\Database\Eloquent\Model {
            #[NotScope] protected function fake($q) {}
            public function scopeActive($q) {}
            public function active($q) {}
        }
        "#;
        let result =
            super::super::scanner::scan_laravel(text, &AtomicBool::new(false), true)
                .unwrap();
        for role in [
            "service-provider",
            "form-request",
            "artisan-command",
            "queued-job",
            "collection",
        ] {
            assert!(
                result
                    .symbols
                    .iter()
                    .any(|s| s.attributes.contains(&format!("laravel:{role}"))),
                "{role}"
            );
        }
        assert!(
            !result
                .symbols
                .iter()
                .any(|s| s.name == "fake" && s.is_static)
        );
        assert!(
            !result
                .symbols
                .iter()
                .any(|s| s.name == "active" && s.is_static)
        );
    }
    #[test]
    fn model_scopes_aliases_and_role() {
        let text = "<?php namespace Domain; use Illuminate\\Database\\Eloquent\\Model as Base; class Invoice extends Base { public function scopePaid($q){} #[\\Illuminate\\Database\\Eloquent\\Attributes\\Scope] protected function recent($q){} public function user(){return $this->belongsTo(User::class);} private function scopeHidden($q){} }";
        let result =
            super::super::scanner::scan_laravel(text, &AtomicBool::new(false), true)
                .unwrap();
        assert!(result.symbols.iter().any(|s| s.name == "Invoice"
            && s.attributes.contains(&"laravel:eloquent-model".into())));
        for name in ["paid", "recent"] {
            let s = result
                .symbols
                .iter()
                .find(|s| s.name == name && s.is_static)
                .unwrap();
            assert!(s.target.is_some());
            assert_eq!(s.visibility.as_deref(), Some("public"));
        }
        assert!(!result.symbols.iter().any(|s| s.name == "hidden"));
        assert!(result.symbols.iter().any(|s| {
            s.name == "user"
                && s.attributes
                    .iter()
                    .any(|a| a == "laravel:relation:belongsTo")
        }));
    }
    #[test]
    fn composer_gate_and_exact_model_identity() {
        let text = "<?php class Fake extends Model {function scopePaid($q){}}";
        let symbols =
            super::super::scanner::scan_laravel(text, &AtomicBool::new(false), true)
                .unwrap();
        assert!(!symbols.symbols.iter().any(|s| s.name == "paid"));
        let text = "<?php class Real extends \\Illuminate\\Database\\Eloquent\\Model {function scopePaid($q){}}";
        let symbols = super::super::scanner::scan_laravel(
            text,
            &AtomicBool::new(false),
            false,
        )
        .unwrap();
        assert!(!symbols.symbols.iter().any(|s| s.name == "paid"));
    }
    #[test]
    fn facade_doc_and_alias_definition() {
        let text =
            "<?php namespace App; /** @method static string send(string $text)
 * @method static string send(string $text)
 */ class Mail extends \\Illuminate\\Support\\Facades\\Facade {}";
        let result =
            super::super::scanner::scan_laravel(text, &AtomicBool::new(false), true)
                .unwrap();
        let method = result.symbols.iter().find(|s| s.name == "send").unwrap();
        assert_eq!(
            result.symbols.iter().filter(|s| s.name == "send").count(),
            1
        );
        assert!(method.is_static);
        assert_eq!(method.target.as_deref(), Some("App\\Mail"));
        assert!(text[method.byte..method.end].contains("@method"));
    }

    fn class(q: &str, related: &[&str], attrs: &[&str]) -> Symbol {
        Symbol {
            name: q.rsplit('\\').next().unwrap().into(),
            qualified: q.into(),
            kind: Kind::Class,
            namespace: String::new(),
            container: None,
            visibility: None,
            is_static: false,
            alias: None,
            target: None,
            attributes: attrs.iter().map(|a| a.to_string()).collect(),
            related: related.iter().map(|a| a.to_string()).collect(),
            byte: 0,
            end: 1,
            line: 0,
            column: 0,
        }
    }
    fn files(
        list: Vec<Vec<Symbol>>,
    ) -> std::collections::BTreeMap<std::path::PathBuf, FileSymbols> {
        list.into_iter()
            .enumerate()
            .map(|(i, symbols)| {
                (
                    std::path::PathBuf::from(format!("f{i}.php")),
                    FileSymbols { symbols, malformed: false },
                )
            })
            .collect()
    }
    fn has(
        m: &std::collections::BTreeMap<std::path::PathBuf, FileSymbols>,
        q: &str,
        attr: &str,
    ) -> bool {
        m.values().flat_map(|f| &f.symbols).any(|s| {
            s.qualified == q && s.attributes.iter().any(|a| a == attr)
        })
    }
    const MODEL: &str = "Illuminate\\Database\\Eloquent\\Model";
    #[test]
    fn roles_resolve_across_files_and_levels() {
        // Base has the direct role (as enrich would set it); Mid and Leaf
        // live in other files and only know their parent by name.
        let mut m = files(vec![
            vec![class("App\\Base", &[MODEL], &["laravel:eloquent-model"])],
            vec![class("App\\Mid", &["App\\Base"], &[])],
            vec![class("App\\Leaf", &["App\\Mid"], &[])],
            vec![class("App\\Plain", &["App\\Unrelated"], &[])],
        ]);
        assert_eq!(resolve_inherited_roles(&mut m), 2);
        assert!(has(&m, "App\\Mid", "laravel:eloquent-model"));
        assert!(has(&m, "App\\Leaf", "laravel:eloquent-model"));
        assert!(!m.values().flat_map(|f| &f.symbols).any(|s| {
            s.qualified == "App\\Plain"
                && s.attributes.iter().any(|a| a.starts_with("laravel:"))
        }));
        // Idempotent: a second run changes nothing.
        assert_eq!(resolve_inherited_roles(&mut m), 0);
    }
    #[test]
    fn roles_ignore_case_and_leading_backslash() {
        let mut m = files(vec![
            vec![class("App\\Base", &[MODEL], &["laravel:eloquent-model"])],
            vec![class("App\\Kid", &["\\app\\BASE"], &[])],
        ]);
        assert_eq!(resolve_inherited_roles(&mut m), 1);
        assert!(has(&m, "App\\Kid", "laravel:eloquent-model"));
    }
    #[test]
    fn role_cycles_terminate_and_still_resolve_through_an_exit() {
        let zbase = || vec![class("Z\\Base", &[MODEL], &["laravel:eloquent-model"])];
        // A cycle with no way out of it gains nothing, and terminates.
        let mut m = files(vec![
            zbase(),
            vec![
                class("A\\One", &["A\\Two"], &[]),
                class("A\\Two", &["A\\Three"], &[]),
                class("A\\Three", &["A\\One"], &[]),
                class("A\\Self", &["A\\Self"], &[]),
            ],
        ]);
        assert_eq!(resolve_inherited_roles(&mut m), 0);
        // One member also lists the role holder as a second parent: the
        // whole cycle resolves, exactly once each, and the self-loop does not.
        let mut m = files(vec![
            zbase(),
            vec![
                class("A\\One", &["A\\Two"], &[]),
                class("A\\Two", &["A\\Three"], &[]),
                class("A\\Three", &["A\\One", "Z\\Base"], &[]),
                class("A\\Self", &["A\\Self"], &[]),
            ],
        ]);
        assert_eq!(resolve_inherited_roles(&mut m), 3);
        for q in ["A\\One", "A\\Two", "A\\Three"] {
            assert!(has(&m, q, "laravel:eloquent-model"), "{q}");
        }
        assert!(!has(&m, "A\\Self", "laravel:eloquent-model"));
    }
    #[test]
    fn role_depth_cap_is_exact() {
        // C0 has the direct role; Ck reaches it as the k-th ancestor, so a
        // class exactly MAX_ROLE_DEPTH hops away resolves and one more does not.
        let n = MAX_ROLE_DEPTH;
        let mut syms = vec![class("C\\C0", &[MODEL], &["laravel:eloquent-model"])];
        for i in 1..=n + 1 {
            syms.push(class(
                &format!("C\\C{i}"),
                &[&format!("C\\C{}", i - 1)],
                &[],
            ));
        }
        let mut m = files(vec![syms]);
        resolve_inherited_roles(&mut m);
        assert!(has(&m, &format!("C\\C{n}"), "laravel:eloquent-model"));
        assert!(!has(&m, &format!("C\\C{}", n + 1), "laravel:eloquent-model"));
    }
    #[test]
    fn role_flows_from_class_parent_and_existing_role_kept() {
        let mut m = files(vec![
            vec![class(
                "J\\Base",
                &["Illuminate\\Contracts\\Queue\\ShouldQueue"],
                &["laravel:queued-job"],
            )],
            vec![class("J\\Send", &["J\\Base"], &[])],
            vec![class("J\\Own", &["J\\Base"], &["laravel:facade"])],
        ]);
        resolve_inherited_roles(&mut m);
        assert!(has(&m, "J\\Send", "laravel:queued-job"));
        // A class that already has a role keeps exactly that one.
        assert!(!has(&m, "J\\Own", "laravel:queued-job"));
    }
    #[test]
    fn interface_edges_do_not_block_or_invent_roles() {
        // Roles come from class ancestors with a direct role. An interface in
        // the chain is walked (so it cannot hide a class parent) but is never
        // a source of a role by itself.
        let mut iface = class("Q\\Queueable", &["Illuminate\\Contracts\\Queue\\ShouldQueue"], &[]);
        iface.kind = Kind::Interface;
        let mut m = files(vec![
            vec![iface],
            vec![class("Q\\Base", &[MODEL], &["laravel:eloquent-model"])],
            vec![class("Q\\Leaf", &["Q\\Queueable", "Q\\Base"], &[])],
            vec![class("Q\\OnlyIface", &["Q\\Queueable"], &[])],
        ]);
        resolve_inherited_roles(&mut m);
        assert!(has(&m, "Q\\Leaf", "laravel:eloquent-model"));
        assert!(!m.values().flat_map(|f| &f.symbols).any(|s| {
            matches!(s.qualified.as_str(), "Q\\OnlyIface" | "Q\\Queueable")
                && s.attributes.iter().any(|a| a.starts_with("laravel:"))
        }));
    }
    #[test]
    fn duplicate_fqcn_gives_no_role() {
        let mut m = files(vec![
            vec![class("D\\Base", &[MODEL], &["laravel:eloquent-model"])],
            vec![class("D\\Base", &[], &[])],
            vec![class("D\\Kid", &["D\\Base"], &[])],
            // Same name twice inside one file is ambiguous too.
            vec![
                class("D\\Twice", &[], &["laravel:facade"]),
                class("D\\Twice", &[], &[]),
                class("D\\Kid2", &["D\\Twice"], &[]),
            ],
            vec![class("D\\Fine", &[MODEL], &["laravel:eloquent-model"])],
            vec![class("D\\Kid3", &["D\\Fine"], &[])],
        ]);
        resolve_inherited_roles(&mut m);
        assert!(!has(&m, "D\\Kid", "laravel:eloquent-model"));
        assert!(!has(&m, "D\\Kid2", "laravel:facade"));
        assert!(has(&m, "D\\Kid3", "laravel:eloquent-model"));
    }
    #[test]
    fn illuminate_names_without_laravel_attributes_give_nothing() {
        // No Composer evidence of Laravel means enrich set no attribute: a
        // class naming a framework parent, and its subclass, stay untagged.
        let mut m = files(vec![
            vec![class("D\\Direct", &[MODEL], &[])],
            vec![class("D\\Sub", &["D\\Direct"], &[])],
        ]);
        assert_eq!(resolve_inherited_roles(&mut m), 0);
        assert!(!m.values().flat_map(|f| &f.symbols).any(|s| {
            s.attributes.iter().any(|a| a.starts_with("laravel:"))
        }));
    }
    #[test]
    fn no_laravel_evidence_is_a_no_op() {
        let mut m = files(vec![vec![
            class("P\\A", &["P\\B"], &[]),
            class("P\\B", &[], &[]),
        ]]);
        assert_eq!(resolve_inherited_roles(&mut m), 0);
    }
}
