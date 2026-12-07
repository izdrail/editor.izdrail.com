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
pub(super) fn resolve(name: &str, ns: &str, symbols: &[Symbol]) -> String {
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
        s.attributes
            .iter()
            .any(|a| ROLE_ATTRIBUTES.contains(&a.as_str()))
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
        let mut new_models: Vec<String> = Vec::new();
        let mut new_facades: Vec<String> = Vec::new();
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
                if attr == "laravel:eloquent-model" {
                    new_models.push(sym.qualified.clone());
                } else if attr == "laravel:facade" {
                    new_facades.push(sym.qualified.clone());
                }
                sym.attributes.push(attr);
                gained += 1;
            }
        }
        promote_model_members(&mut file.symbols, &new_models);
        promote_facade_methods(&mut file.symbols, &new_facades);
    }
    gained
}
/// For classes that just gained the facade role transitively, give their
/// `@method static` members the same shape a direct facade gets. The generic
/// docblock pass already added such a member as `phpdoc:member`; it is
/// upgraded in place to `laravel:facade-phpdoc` (target = the class). A real
/// member of the same name wins and is left alone. A candidate with no member
/// at all gets a new symbol.
fn promote_facade_methods(symbols: &mut Vec<Symbol>, facades: &[String]) {
    if facades.is_empty() {
        return;
    }
    let mut upgrade: Vec<usize> = Vec::new();
    let mut added: Vec<Symbol> = Vec::new();
    for class in symbols
        .iter()
        .filter(|s| s.kind == Kind::Class && facades.contains(&s.qualified))
    {
        for (name, [byte, end, line, column]) in
            class.attributes.iter().filter_map(|a| parse_cand_method(a))
        {
            let same = |sym: &Symbol| {
                sym.kind == Kind::Method
                    && sym.container.as_deref() == Some(&class.qualified)
                    && sym.name.eq_ignore_ascii_case(name)
            };
            if let Some(i) = symbols.iter().position(|sym| same(sym)) {
                let sym = &symbols[i];
                if sym.is_static
                    && sym.attributes.iter().any(|a| a == "phpdoc:member")
                    && !upgrade.contains(&i)
                {
                    upgrade.push(i);
                }
                continue;
            }
            if added.len() >= 4096 || added.iter().any(|sym| same(sym)) {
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
            symbol.byte = byte;
            symbol.end = end;
            symbol.line = line;
            symbol.column = column;
            symbol.target = Some(class.qualified.clone());
            added.push(symbol);
        }
    }
    for i in upgrade {
        let class = symbols[i].container.clone();
        symbols[i].attributes = vec!["laravel:facade-phpdoc".into()];
        symbols[i].target = class;
    }
    symbols.extend(added);
}
/// For classes that just gained the Eloquent role transitively, turn the
/// candidate tags `enrich` left on their methods into what a direct model
/// gets: local-scope aliases and `laravel:relation:*` tags. Same rules as the
/// per-file path: private methods get no alias, and an alias never shadows a
/// member of the same name.
fn promote_model_members(symbols: &mut Vec<Symbol>, models: &[String]) {
    if models.is_empty() {
        return;
    }
    let mut aliases: Vec<Symbol> = Vec::new();
    for i in 0..symbols.len() {
        let sym = &symbols[i];
        if sym.kind != Kind::Method
            || !sym.container.as_ref().is_some_and(|c| models.contains(c))
        {
            continue;
        }
        let relation = sym
            .attributes
            .iter()
            .find_map(|a| a.strip_prefix(CAND_RELATION))
            .map(str::to_owned);
        let is_scope = sym.attributes.iter().any(|a| a == CAND_SCOPE);
        if let Some(relation) = relation {
            let tag = format!("laravel:relation:{relation}");
            if !symbols[i].attributes.contains(&tag) {
                symbols[i].attributes.push(tag);
            }
        }
        if !is_scope {
            continue;
        }
        let original = symbols[i].clone();
        let callable = legacy_scope_name(&original.name)
            .unwrap_or_else(|| original.name.clone());
        if original.visibility.as_deref() == Some("private")
            || aliases.len() >= 4096
            || symbols.iter().chain(aliases.iter()).any(|other| {
                other.container == original.container
                    && other.name == callable
                    && other.name != original.name
            })
        {
            continue;
        }
        let container = original.container.clone().unwrap_or_default();
        let mut alias = original.clone();
        alias.name = callable.clone();
        alias.qualified = format!("{container}::{callable}");
        alias.target = Some(original.qualified.clone());
        alias.visibility = Some("public".into());
        alias.is_static = true;
        alias.attributes.push("laravel:local-scope".into());
        aliases.push(alias);
    }
    symbols.extend(aliases);
}
const RELATIONS: &[&str] = &[
    "hasOne",
    "hasMany",
    "belongsTo",
    "belongsToMany",
    "hasOneThrough",
    "hasManyThrough",
    "morphOne",
    "morphMany",
    "morphTo",
    "morphToMany",
    "morphedByMany",
];
/// The relation a method returns when its first `return` directly calls one
/// on `$this` (`return $this->hasMany(...)`).
fn relation_call<'a>(method: Node, s: &'a str) -> Option<&'a str> {
    let body = method.child_by_field_name("body")?;
    let mut c = body.walk();
    let ret = body
        .named_children(&mut c)
        .find(|n| n.kind() == "return_statement")?;
    let mut c = ret.walk();
    let call = ret
        .named_children(&mut c)
        .find(|n| n.kind() == "member_call_expression")?;
    if call.child_by_field_name("object").map(|o| source(o, s)) != Some("$this") {
        return None;
    }
    call.child_by_field_name("name")
        .map(|n| source(n, s))
        .filter(|name| RELATIONS.contains(name))
}
/// Callable name of a legacy `scopeFoo` method (`foo`).
fn legacy_scope_name(method_name: &str) -> Option<String> {
    let rest = method_name
        .strip_prefix("scope")
        .filter(|n| n.starts_with(char::is_uppercase))?;
    let mut chars = rest.chars();
    let first = chars.next()?;
    Some(first.to_lowercase().collect::<String>() + chars.as_str())
}
/// Names of the `@method static name(...)` lines in a doc comment.
fn facade_method_names(body: &str) -> Vec<&str> {
    let mut names = Vec::new();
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
        let Some(name) = head.split_whitespace().last().filter(|name| {
            !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        }) else {
            continue;
        };
        names.push(name);
    }
    names
}
const CAND_METHOD: &str = "laravel:cand:method:";
/// Most `@method` candidates recorded for one class.
const MAX_CAND_METHODS: usize = 256;
/// Record `@method static` docs of a role-less class that has parents, with
/// the comment's location, so the project pass can build the same symbols a
/// direct facade gets if the class turns out to be a facade transitively.
fn tag_facade_candidates(
    class_node: Node,
    s: &str,
    out: &mut FileSymbols,
    index: usize,
) {
    let Some((comment, body)) = doc(class_node, s) else {
        return;
    };
    let tags: Vec<String> = facade_method_names(body)
        .into_iter()
        .take(MAX_CAND_METHODS)
        .map(|name| {
            format!(
                "{CAND_METHOD}{name}@{}:{}:{}:{}",
                comment.start_byte(),
                comment.end_byte(),
                comment.start_position().row,
                comment.start_position().column
            )
        })
        .collect();
    for tag in tags {
        if !out.symbols[index].attributes.contains(&tag) {
            out.symbols[index].attributes.push(tag);
        }
    }
}
fn parse_cand_method(attr: &str) -> Option<(&str, [usize; 4])> {
    let rest = attr.strip_prefix(CAND_METHOD)?;
    let (name, loc) = rest.split_once('@')?;
    let mut it = loc.split(':').map(|n| n.parse::<usize>().ok());
    let loc = [it.next()??, it.next()??, it.next()??, it.next()??];
    it.next().is_none().then_some((name, loc))
}
const CAND_SCOPE: &str = "laravel:cand:scope";
const CAND_RELATION: &str = "laravel:cand:relation:";
/// Static facts about the methods of a class that has no direct Laravel role
/// but has parents. The project-level pass cannot read source, so these are
/// the only way a class that later gains the Eloquent role transitively can
/// get scope aliases and relation tags. Only methods with the evidence are
/// tagged; the tags are inert until [`resolve_inherited_roles`] promotes them.
fn tag_candidates(class_node: Node, s: &str, out: &mut FileSymbols, class: &Symbol) {
    let Some(body) = class_node.child_by_field_name("body") else {
        return;
    };
    let mut c = body.walk();
    for method in body
        .named_children(&mut c)
        .filter(|m| m.kind() == "method_declaration")
    {
        let Some(method_name) = class_name(method, s) else {
            continue;
        };
        let is_scope = legacy_scope_name(method_name).is_some()
            || scope_attribute(method, s, &class.namespace, &out.symbols);
        let relation = relation_call(method, s);
        if !is_scope && relation.is_none() {
            continue;
        }
        let Some(symbol) = out.symbols.iter_mut().find(|sym| {
            sym.kind == Kind::Method
                && sym.container.as_deref() == Some(&class.qualified)
                && sym.name == method_name
        }) else {
            continue;
        };
        if is_scope && !symbol.attributes.iter().any(|a| a == CAND_SCOPE) {
            symbol.attributes.push(CAND_SCOPE.into());
        }
        if let Some(relation) = relation {
            let tag = format!("{CAND_RELATION}{relation}");
            if !symbol.attributes.contains(&tag) {
                symbol.attributes.push(tag);
            }
        }
    }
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
                if !class.related.is_empty() {
                    tag_candidates(n, s, out, &class);
                    tag_facade_candidates(n, s, out, index);
                }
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
                        let attribute_scope = scope_attribute(
                            method,
                            s,
                            &class.namespace,
                            &out.symbols,
                        );
                        let callable =
                            legacy_scope_name(method_name).or_else(|| {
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
                        if let Some(relation) = relation_call(method, s) {
                            if let Some(symbol) = out
                                .symbols
                                .iter_mut()
                                .find(|sym| sym.qualified == original.qualified)
                            {
                                symbol
                                    .attributes
                                    .push(format!("laravel:relation:{relation}"));
                            }
                        }
                    }
                }
            }
            if kind == "facade" {
                if let Some((comment, body)) = doc(n, s) {
                    for name in facade_method_names(body) {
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
// ---------------------------------------------------------------- bindings

const APP_FACADE: &str = "Illuminate\\Support\\Facades\\App";
/// Longest list of bindings recorded for one file.
const MAX_BINDINGS: usize = 4096;
fn binding_kind(method: &str) -> Option<&'static str> {
    match method {
        "bind" | "bindIf" => Some("bind"),
        "singleton" | "singletonIf" => Some("singleton"),
        "scoped" | "scopedIf" => Some("scoped"),
        _ => None,
    }
}
/// The `extends` parent exactly as written, if any.
fn parent_name<'a>(decl: Node, s: &'a str) -> Option<&'a str> {
    let mut c = decl.walk();
    let base = decl
        .named_children(&mut c)
        .find(|n| n.kind() == "base_clause")?
        .named_child(0)?;
    Some(source(base, s))
}
/// Short name of the `extends` parent, if any.
fn parent_short_name<'a>(decl: Node, s: &'a str) -> Option<&'a str> {
    let mut c = decl.walk();
    let base = decl
        .named_children(&mut c)
        .find(|n| n.kind() == "base_clause")?
        .named_child(0)?;
    source(base, s).rsplit('\\').next()
}
fn is_provider(class: &Symbol, decl: Node, s: &str) -> bool {
    // A direct role, or an `extends` parent named *ServiceProvider. Traits
    // and interfaces (`use HandlesServiceProvider;`) never make a provider.
    class
        .attributes
        .iter()
        .any(|a| a == "laravel:service-provider")
        || parent_short_name(decl, s).is_some_and(|n| n.ends_with("ServiceProvider"))
}
/// `Foo::class` as a resolved class name. `self`, `static`, `parent` and
/// dynamic scopes are not static evidence and give None.
fn class_constant(n: Node, s: &str, ns: &str, symbols: &[Symbol]) -> Option<String> {
    if n.kind() != "class_constant_access_expression" || n.named_child_count() != 2 {
        return None;
    }
    let scope = n.named_child(0)?;
    let last = n.named_child(1)?;
    if !source(last, s).eq_ignore_ascii_case("class")
        || !matches!(scope.kind(), "name" | "qualified_name")
    {
        return None;
    }
    let text = source(scope, s);
    if matches!(
        text.to_ascii_lowercase().as_str(),
        "self" | "static" | "parent"
    ) {
        return None;
    }
    Some(resolve(text, ns, symbols))
}
/// `return` statements in a closure body, not counting nested closures,
/// arrow functions, functions or classes (their returns are not ours).
fn count_returns(body: Node) -> usize {
    let mut stack = vec![body];
    let mut count = 0;
    let mut visited = 0;
    while let Some(n) = stack.pop() {
        visited += 1;
        if visited > 2_000 {
            return usize::MAX;
        }
        match n.kind() {
            "return_statement" => count += 1,
            "anonymous_function"
            | "arrow_function"
            | "function_definition"
            | "class_declaration"
            | "anonymous_class" => continue,
            _ => {}
        }
        let mut c = n.walk();
        let kids: Vec<_> = n.named_children(&mut c).collect();
        stack.extend(kids);
    }
    count
}
/// The class a binding closure returns: an arrow function whose body is
/// directly `new Foo`, or a closure whose last statement is `return new Foo`.
/// Anything else (`return $app->make(X::class)`, `$x = new A; return $x;`,
/// `new $x`, `new static`) is not static evidence and gives None.
fn created_class(
    closure: Node,
    s: &str,
    ns: &str,
    symbols: &[Symbol],
) -> Option<String> {
    let created = match closure.kind() {
        "arrow_function" => closure.child_by_field_name("body")?,
        "anonymous_function" => {
            let body = closure.child_by_field_name("body")?;
            if count_returns(body) != 1 {
                return None;
            }
            let mut c = body.walk();
            let last = body
                .named_children(&mut c)
                .filter(|n| n.kind() != "comment")
                .last()?;
            if last.kind() != "return_statement" {
                return None;
            }
            last.named_child(0)?
        }
        _ => return None,
    };
    if created.kind() != "object_creation_expression" {
        return None;
    }
    let mut c = created.walk();
    let name = created
        .named_children(&mut c)
        .find(|c| matches!(c.kind(), "name" | "qualified_name"))?;
    let text = source(name, s);
    if matches!(
        text.to_ascii_lowercase().as_str(),
        "self" | "static" | "parent"
    ) {
        return None;
    }
    Some(resolve(text, ns, symbols))
}
/// The positional argument expressions of a call; None when any argument is
/// named, spread or otherwise not a plain expression.
fn call_args<'a>(call: Node<'a>) -> Option<Vec<Node<'a>>> {
    let args = call.child_by_field_name("arguments")?;
    let mut c = args.walk();
    let mut out = Vec::new();
    for arg in args.named_children(&mut c) {
        if arg.kind() != "argument" || arg.child_by_field_name("name").is_some() {
            return None;
        }
        out.push(arg.named_child(arg.named_child_count().checked_sub(1)?)?);
    }
    Some(out)
}
/// Index static container bindings made in a service provider's `register`
/// or `boot`: `$this->app->bind|singleton|scoped(A::class, B::class)`,
/// `$this->app->bind(A::class)` (concrete is the abstract), a closure that
/// returns `new B`, and the same calls through the `App` facade. Each becomes
/// a `Kind::Binding` symbol: name = short abstract name, qualified
/// `Provider::binding:Abstract`, container = the provider, target = the
/// concrete class, attribute `laravel:binding:<kind>`, range = the call.
/// Dynamic abstracts, string ids, `instance()` and unresolvable closures are
/// left out. Never used for completion or search. Consumers must key a binding
/// by (path, byte), not by `qualified`: the same abstract bound twice in one
/// provider repeats the qualified name.
pub fn enrich_bindings(
    root: Node,
    s: &str,
    out: &mut FileSymbols,
    cancel: &AtomicBool,
) {
    if !s.contains("ServiceProvider") {
        return;
    }
    let mut pending = vec![root];
    let mut visited = 0;
    let mut found: Vec<Symbol> = Vec::new();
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
        if !is_provider(&class, n, s) {
            continue;
        }
        let Some(body) = n.child_by_field_name("body") else {
            continue;
        };
        let mut c = body.walk();
        let methods: Vec<_> = body
            .named_children(&mut c)
            .filter(|m| {
                m.kind() == "method_declaration"
                    && class_name(*m, s)
                        .is_some_and(|n| matches!(n, "register" | "boot"))
            })
            .collect();
        for method in methods {
            let mut stack = vec![method];
            let mut seen = 0;
            while let Some(node) = stack.pop() {
                seen += 1;
                if seen > 20_000 || found.len() >= MAX_BINDINGS {
                    break;
                }
                let is_member = node.kind() == "member_call_expression"
                    && node
                        .child_by_field_name("object")
                        .is_some_and(|o| source(o, s) == "$this->app");
                let is_facade = node.kind() == "scoped_call_expression"
                    && node.child_by_field_name("scope").is_some_and(|sc| {
                        resolve(source(sc, s), &class.namespace, &out.symbols)
                            == APP_FACADE
                    });
                if is_member || is_facade {
                    let kind = node
                        .child_by_field_name("name")
                        .and_then(|m| binding_kind(source(m, s)));
                    if let (Some(kind), Some(args)) = (kind, call_args(node)) {
                        let abstract_ = args.first().and_then(|a| {
                            class_constant(*a, s, &class.namespace, &out.symbols)
                        });
                        let concrete = match (&abstract_, args.get(1)) {
                            (Some(a), None) => Some(a.clone()),
                            (Some(_), Some(c))
                                if matches!(
                                    c.kind(),
                                    "anonymous_function" | "arrow_function"
                                ) =>
                            {
                                created_class(*c, s, &class.namespace, &out.symbols)
                            }
                            (Some(_), Some(c)) => {
                                class_constant(*c, s, &class.namespace, &out.symbols)
                            }
                            _ => None,
                        };
                        if let (Some(abstract_), Some(concrete)) =
                            (abstract_, concrete)
                        {
                            let start = node.start_position();
                            found.push(Symbol {
                                name: abstract_
                                    .rsplit('\\')
                                    .next()
                                    .unwrap_or(&abstract_)
                                    .to_owned(),
                                qualified: format!(
                                    "{}::binding:{abstract_}",
                                    class.qualified
                                ),
                                kind: Kind::Binding,
                                namespace: class.namespace.clone(),
                                container: Some(class.qualified.clone()),
                                visibility: None,
                                is_static: false,
                                alias: None,
                                target: Some(concrete),
                                attributes: vec![format!("laravel:binding:{kind}")],
                                related: vec![],
                                byte: node.start_byte(),
                                end: node.end_byte(),
                                line: start.row,
                                column: start.column,
                            });
                        }
                    }
                }
                let mut c = node.walk();
                let kids: Vec<_> = node.named_children(&mut c).collect();
                stack.extend(kids.into_iter().rev());
            }
        }
    }
    found.sort_by_key(|b| b.byte);
    out.symbols.extend(found);
}
// --------------------------------------------------------------- listeners

const EVENT_FACADE: &str = "Illuminate\\Support\\Facades\\Event";
const MAX_LISTENERS: usize = 4096;
const BUILTIN_TYPES: &[&str] = &[
    "string", "int", "float", "bool", "array", "mixed", "object", "callable",
    "iterable", "null", "false", "true", "void", "never", "self", "static",
    "parent",
];
/// Resolved class name of an attribute-free type node, None for builtin,
/// nullable, union and intersection types.
fn plain_type(n: Node, s: &str, ns: &str, symbols: &[Symbol]) -> Option<String> {
    let text = source(n, s).trim();
    if text.is_empty()
        || text.contains(['|', '&', '?', '(', ' '])
        || BUILTIN_TYPES.contains(&text.to_ascii_lowercase().as_str())
    {
        return None;
    }
    Some(resolve(text, ns, symbols))
}
fn listener_symbol(
    container: &Symbol,
    event: &str,
    listener: &str,
    how: &str,
    at: Node,
) -> Symbol {
    let start = at.start_position();
    Symbol {
        name: event.rsplit('\\').next().unwrap_or(event).to_owned(),
        qualified: format!("{}::listener:{event}=>{listener}", container.qualified),
        kind: Kind::Listener,
        namespace: container.namespace.clone(),
        container: Some(container.qualified.clone()),
        visibility: None,
        is_static: false,
        alias: None,
        target: Some(listener.to_owned()),
        attributes: vec![format!("laravel:listener:{how}")],
        related: vec![event.to_owned()],
        byte: at.start_byte(),
        end: at.end_byte(),
        line: start.row,
        column: start.column,
    }
}
/// First class constant of `Foo::class` or `[Foo::class, 'method']`.
fn listener_class(n: Node, s: &str, ns: &str, symbols: &[Symbol]) -> Option<String> {
    if let Some(c) = class_constant(n, s, ns, symbols) {
        return Some(c);
    }
    if n.kind() == "array_creation_expression" && n.named_child_count() == 2 {
        let first = n.named_child(0)?;
        let inner = if first.kind() == "array_element_initializer"
            && first.named_child_count() == 1
        {
            first.named_child(0)?
        } else {
            return None;
        };
        return class_constant(inner, s, ns, symbols);
    }
    None
}
/// Index static event to listener edges as `Kind::Listener` symbols (target =
/// the listener class, related = the event class, container = the declaring
/// class), from: `protected $listen = [Event::class => [Listener::class]]` in
/// a service provider; `Event::listen(Event::class, Listener::class)` and
/// `[Listener::class, 'method']` in a provider's register()/boot(); and
/// auto-discovered listeners, a class in a `Listeners` namespace whose
/// `handle` or `__invoke` first parameter is a single class type. Closures,
/// string events, wildcards and subscribers are left out. Index only: never
/// completion or search. Discovered edges are convention, not proof that the
/// listener is registered. Edges are deduplicated by (listener, event), explicit
/// registrations first, so within one file a discovered edge never repeats a
/// registered one. Two `Event::listen` calls for the same event and listener
/// with different methods collapse to one edge.
pub fn enrich_listeners(
    root: Node,
    s: &str,
    out: &mut FileSymbols,
    cancel: &AtomicBool,
) {
    // Cheap prefilter: both listener sources need one of these words.
    if !s.contains("ServiceProvider") && !s.contains("Listeners") {
        return;
    }
    let mut pending = vec![root];
    let mut visited = 0;
    let mut found: Vec<Symbol> = Vec::new();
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
        if is_provider(&class, n, s) {
            // `$listen` is read only when the parent, resolved through the
            // file's imports, is the framework EventServiceProvider or a class
            // named *EventServiceProvider. The stock skeleton aliases it
            // (`... EventServiceProvider as ServiceProvider`), so the written
            // name alone is not enough. is_provider keeps the written-name rule.
            let event_provider_parent = parent_name(n, s).is_some_and(|written| {
                let full = resolve(written, &class.namespace, &out.symbols);
                full == "Illuminate\\Foundation\\Support\\Providers\\EventServiceProvider"
                    || full.rsplit('\\').next().is_some_and(|x| x.ends_with("EventServiceProvider"))
            });
            for member in &members {
                if found.len() >= MAX_LISTENERS {
                    break;
                }
                if member.kind() == "property_declaration" && event_provider_parent {
                    let mut pc = member.walk();
                    for element in member
                        .named_children(&mut pc)
                        .filter(|e| e.kind() == "property_element")
                    {
                        let is_listen = element
                            .child_by_field_name("name")
                            .is_some_and(|v| source(v, s) == "$listen");
                        let Some(map) = element
                            .child_by_field_name("default_value")
                            .filter(|_| is_listen)
                        else {
                            continue;
                        };
                        let mut ec = map.walk();
                        for entry in map
                            .named_children(&mut ec)
                            .filter(|e| e.kind() == "array_element_initializer")
                        {
                            if entry.named_child_count() != 2 {
                                continue;
                            }
                            let (Some(key), Some(list)) =
                                (entry.named_child(0), entry.named_child(1))
                            else {
                                continue;
                            };
                            let Some(event) = class_constant(
                                key,
                                s,
                                &class.namespace,
                                &out.symbols,
                            ) else {
                                continue;
                            };
                            if list.kind() != "array_creation_expression" {
                                continue;
                            }
                            let mut lc = list.walk();
                            for item in list
                                .named_children(&mut lc)
                                .filter(|e| e.kind() == "array_element_initializer")
                            {
                                if item.named_child_count() != 1 {
                                    continue;
                                }
                                if let Some(listener) =
                                    item.named_child(0).and_then(|v| {
                                        class_constant(
                                            v,
                                            s,
                                            &class.namespace,
                                            &out.symbols,
                                        )
                                    })
                                {
                                    found.push(listener_symbol(
                                        &class,
                                        &event,
                                        &listener,
                                        "listen-property",
                                        item,
                                    ));
                                }
                            }
                        }
                    }
                }
                let is_hook = member.kind() == "method_declaration"
                    && class_name(*member, s)
                        .is_some_and(|n| matches!(n, "register" | "boot"));
                if !is_hook {
                    continue;
                }
                let mut stack = vec![*member];
                let mut seen = 0;
                while let Some(node) = stack.pop() {
                    seen += 1;
                    if seen > 20_000 || found.len() >= MAX_LISTENERS {
                        break;
                    }
                    if node.kind() == "scoped_call_expression"
                        && node
                            .child_by_field_name("name")
                            .is_some_and(|m| source(m, s) == "listen")
                        && node.child_by_field_name("scope").is_some_and(|sc| {
                            resolve(source(sc, s), &class.namespace, &out.symbols)
                                == EVENT_FACADE
                        })
                    {
                        if let Some(args) = call_args(node) {
                            if args.len() == 2 {
                                let event = class_constant(
                                    args[0],
                                    s,
                                    &class.namespace,
                                    &out.symbols,
                                );
                                let listener = listener_class(
                                    args[1],
                                    s,
                                    &class.namespace,
                                    &out.symbols,
                                );
                                if let (Some(event), Some(listener)) =
                                    (event, listener)
                                {
                                    found.push(listener_symbol(
                                        &class, &event, &listener, "facade", node,
                                    ));
                                }
                            }
                        }
                    }
                    let mut c = node.walk();
                    let kids: Vec<_> = node.named_children(&mut c).collect();
                    stack.extend(kids.into_iter().rev());
                }
            }
        }
        // Auto-discovered listeners.
        if class.namespace.split('\\').any(|p| p == "Listeners") {
            for member in &members {
                if found.len() >= MAX_LISTENERS {
                    break;
                }
                if member.kind() != "method_declaration"
                    || !class_name(*member, s)
                        .is_some_and(|n| matches!(n, "handle" | "__invoke"))
                {
                    continue;
                }
                let Some(params) = member.child_by_field_name("parameters") else {
                    continue;
                };
                let mut pc = params.walk();
                let Some(first) = params.named_children(&mut pc).next() else {
                    continue;
                };
                if first.kind() != "simple_parameter" {
                    continue;
                }
                if let Some(event) = first
                    .child_by_field_name("type")
                    .and_then(|t| plain_type(t, s, &class.namespace, &out.symbols))
                {
                    found.push(listener_symbol(
                        &class,
                        &event,
                        &class.qualified,
                        "discovered",
                        *member,
                    ));
                }
            }
        }
    }
    let discovered = |l: &Symbol| {
        l.attributes
            .first()
            .is_some_and(|a| a.ends_with(":discovered"))
    };
    found.sort_by_key(|l| (discovered(l), l.byte));
    let mut seen = std::collections::HashSet::new();
    found.retain(|l| seen.insert((l.target.clone(), l.related.first().cloned())));
    found.sort_by_key(|b| b.byte);
    out.symbols.extend(found);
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
    fn scan_files(
        texts: &[(&str, &str)],
    ) -> std::collections::BTreeMap<std::path::PathBuf, FileSymbols> {
        texts
            .iter()
            .map(|(path, text)| {
                let r = super::super::scanner::scan_laravel(
                    text,
                    &AtomicBool::new(false),
                    true,
                )
                .unwrap();
                (std::path::PathBuf::from(path), r)
            })
            .collect()
    }
    const BASE_MODEL: &str = "<?php namespace App; use Illuminate\\Database\\Eloquent\\Model; class Base extends Model {}";
    const KID: &str = "<?php namespace App; class Kid extends Base { public function scopePaid($q){} #[\\Illuminate\\Database\\Eloquent\\Attributes\\Scope] protected function recent($q){} public function user(){return $this->belongsTo(User::class);} private function scopeHidden($q){} public function plain(){return 1;} }";
    fn all<'a>(
        m: &'a std::collections::BTreeMap<std::path::PathBuf, FileSymbols>,
    ) -> impl Iterator<Item = &'a Symbol> {
        m.values().flat_map(|f| f.symbols.iter())
    }
    #[test]
    fn transitive_model_gets_scope_aliases_and_relation_tags() {
        let mut m = scan_files(&[("a.php", BASE_MODEL), ("b.php", KID)]);
        // Before the project pass nothing is promoted, only inert candidates.
        assert!(
            !all(&m)
                .any(|s| s.attributes.iter().any(|a| a == "laravel:local-scope"))
        );
        assert_eq!(resolve_inherited_roles(&mut m), 1);
        assert!(has(&m, "App\\Kid", "laravel:eloquent-model"));
        for name in ["paid", "recent"] {
            let s = all(&m)
                .find(|s| {
                    s.name == name
                        && s.is_static
                        && s.container.as_deref() == Some("App\\Kid")
                })
                .unwrap_or_else(|| panic!("alias {name}"));
            assert!(s.target.is_some());
            assert_eq!(s.visibility.as_deref(), Some("public"));
            assert!(s.attributes.iter().any(|a| a == "laravel:local-scope"));
        }
        assert!(
            !all(&m).any(|s| s.name == "hidden"),
            "private scope gets no alias"
        );
        assert!(!all(&m).any(|s| s.name == "plain"
            && s.attributes.iter().any(|a| a.starts_with("laravel:"))));
        assert!(all(&m).any(|s| {
            s.name == "user"
                && s.attributes
                    .iter()
                    .any(|a| a == "laravel:relation:belongsTo")
        }));
        // Second run: nothing more is added.
        let before = all(&m).count();
        assert_eq!(resolve_inherited_roles(&mut m), 0);
        assert_eq!(all(&m).count(), before);
    }
    #[test]
    fn transitive_subclass_of_a_non_model_role_gets_no_scopes() {
        let provider = "<?php namespace App; use Illuminate\\Support\\ServiceProvider; class P extends ServiceProvider {}";
        let kid = "<?php namespace App; class K extends P { public function scopePaid($q){} public function a(){return $this->hasMany(X::class);} }";
        let mut m = scan_files(&[("a.php", provider), ("b.php", kid)]);
        assert_eq!(resolve_inherited_roles(&mut m), 1);
        assert!(has(&m, "App\\K", "laravel:service-provider"));
        assert!(!all(&m).any(|s| s.attributes.iter().any(|a| a
            == "laravel:local-scope"
            || a.starts_with("laravel:relation:"))));
    }
    const BASE_FACADE: &str = "<?php namespace App; use Illuminate\\Support\\Facades\\Facade; class BaseFacade extends Facade {}";
    const KID_FACADE: &str = "<?php namespace App;\n/** @method static string send(string $text)\n * @method static string send(string $text)\n * @method string notStatic()\n * @method static void queue() */\nclass Mail extends BaseFacade { public function queue() {} }";
    #[test]
    fn transitive_facade_upgrades_documented_static_methods() {
        let mut m = scan_files(&[("a.php", BASE_FACADE), ("b.php", KID_FACADE)]);
        // Before the project pass the generic docblock pass has already added
        // the member, labelled as a plain documented member.
        assert!(all(&m).any(|s| s.name == "send"
            && s.attributes.iter().any(|a| a == "phpdoc:member")));
        assert_eq!(resolve_inherited_roles(&mut m), 1);
        assert!(has(&m, "App\\Mail", "laravel:facade"));
        let sends: Vec<_> = all(&m).filter(|s| s.name == "send").collect();
        assert_eq!(sends.len(), 1, "duplicate @method lines collapse");
        let send = sends[0];
        assert!(send.is_static);
        assert_eq!(send.container.as_deref(), Some("App\\Mail"));
        assert_eq!(send.attributes, vec!["laravel:facade-phpdoc".to_string()]);
        assert_eq!(send.target.as_deref(), Some("App\\Mail"));
        assert!(send.byte < send.end);
        // Non-static docs are not facade methods: left as plain documented.
        let ns: Vec<_> = all(&m).filter(|s| s.name == "notStatic").collect();
        assert!(
            ns.iter()
                .all(|s| s.attributes.iter().all(|a| a != "laravel:facade-phpdoc"))
        );
        // A real member wins over the doc.
        let queue: Vec<_> = all(&m).filter(|s| s.name == "queue").collect();
        assert_eq!(queue.len(), 1);
        assert!(
            queue[0]
                .attributes
                .iter()
                .all(|a| a != "laravel:facade-phpdoc")
        );
        let before = all(&m).count();
        assert_eq!(resolve_inherited_roles(&mut m), 0);
        assert_eq!(all(&m).count(), before);
    }
    #[test]
    fn candidate_method_tags_round_trip_and_reject_garbage() {
        assert_eq!(
            parse_cand_method("laravel:cand:method:send@10:20:1:2"),
            Some(("send", [10, 20, 1, 2]))
        );
        for bad in [
            "laravel:cand:method:send",
            "laravel:cand:method:x@1:2:3",
            "laravel:cand:method:x@1:2:3:4:5",
            "laravel:cand:method:x@a:2:3:4",
            "other",
        ] {
            assert_eq!(parse_cand_method(bad), None, "{bad}");
        }
    }
    #[test]
    fn non_facade_subclass_with_method_docs_gets_nothing() {
        let kid = "<?php namespace App;\n/** @method static string send() */\nclass Plain extends Unrelated {}";
        let mut m = scan_files(&[("a.php", BASE_FACADE), ("b.php", kid)]);
        assert_eq!(resolve_inherited_roles(&mut m), 0);
        assert!(
            !all(&m)
                .any(|s| s.attributes.iter().any(|a| a == "laravel:facade-phpdoc"))
        );
    }
    #[test]
    fn transitive_scope_does_not_shadow_a_real_member() {
        let kid = "<?php namespace App; class Kid extends Base { public function paid(){} public function scopePaid($q){} }";
        let mut m = scan_files(&[("a.php", BASE_MODEL), ("b.php", kid)]);
        resolve_inherited_roles(&mut m);
        let paid: Vec<_> = all(&m).filter(|s| s.name == "paid").collect();
        assert_eq!(paid.len(), 1, "the real method wins, no alias");
        assert!(paid[0].target.is_none());
    }
    #[test]
    fn no_candidate_tags_without_a_parent() {
        let text = "<?php namespace App; class Solo { public function scopePaid($q){} public function a(){return $this->hasMany(X::class);} }";
        let m = scan_files(&[("a.php", text)]);
        assert!(
            !all(&m).any(|s| s
                .attributes
                .iter()
                .any(|a| a.starts_with("laravel:cand:")))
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
                    FileSymbols {
                        symbols,
                        malformed: false,
                    },
                )
            })
            .collect()
    }
    fn has(
        m: &std::collections::BTreeMap<std::path::PathBuf, FileSymbols>,
        q: &str,
        attr: &str,
    ) -> bool {
        m.values()
            .flat_map(|f| &f.symbols)
            .any(|s| s.qualified == q && s.attributes.iter().any(|a| a == attr))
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
        assert!(!has(
            &m,
            &format!("C\\C{}", n + 1),
            "laravel:eloquent-model"
        ));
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
        let mut iface = class(
            "Q\\Queueable",
            &["Illuminate\\Contracts\\Queue\\ShouldQueue"],
            &[],
        );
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
        assert!(
            !m.values()
                .flat_map(|f| &f.symbols)
                .any(|s| { s.attributes.iter().any(|a| a.starts_with("laravel:")) })
        );
    }
    #[test]
    fn no_laravel_evidence_is_a_no_op() {
        let mut m = files(vec![vec![
            class("P\\A", &["P\\B"], &[]),
            class("P\\B", &[], &[]),
        ]]);
        assert_eq!(resolve_inherited_roles(&mut m), 0);
    }

    fn bindings(text: &str) -> Vec<Symbol> {
        super::super::scanner::scan_laravel(text, &AtomicBool::new(false), true)
            .unwrap()
            .symbols
            .into_iter()
            .filter(|s| s.kind == Kind::Binding)
            .collect()
    }
    const PROVIDER: &str = "<?php namespace App\\Providers; use Illuminate\\Support\\ServiceProvider; use Illuminate\\Support\\Facades\\App; use App\\Contracts\\Pay; use App\\Stripe;\nclass P extends ServiceProvider {\n";
    #[test]
    fn bindings_cover_the_static_forms() {
        let text = format!(
            "{PROVIDER}public function register() {{ $this->app->bind(Pay::class, Stripe::class); $this->app->singleton(\\App\\Contracts\\Log::class, fn() => new \\App\\FileLog); App::scoped(Pay::class, function ($app) {{ return new Stripe($app); }}); $this->app->bind(Stripe::class); }} public function boot() {{ $this->app->bindIf(Pay::class, Stripe::class); }} }}"
        );
        let b = bindings(&text);
        let row = |i: usize| {
            (
                b[i].qualified.clone(),
                b[i].target.clone().unwrap(),
                b[i].attributes[0].clone(),
                b[i].container.clone().unwrap(),
            )
        };
        assert_eq!(b.len(), 5, "{b:?}");
        assert_eq!(
            row(0),
            (
                "App\\Providers\\P::binding:App\\Contracts\\Pay".into(),
                "App\\Stripe".into(),
                "laravel:binding:bind".into(),
                "App\\Providers\\P".into()
            )
        );
        assert_eq!(row(1).1, "App\\FileLog");
        assert_eq!(row(1).2, "laravel:binding:singleton");
        assert_eq!(row(2).1, "App\\Stripe");
        assert_eq!(row(2).2, "laravel:binding:scoped");
        // One argument: the concrete is the abstract.
        assert_eq!(row(3).1, "App\\Stripe");
        assert_eq!(b[0].name, "Pay");
        assert!(b.iter().all(|s| s.end > s.byte));
    }
    #[test]
    fn bindings_skip_dynamic_and_unsupported_forms() {
        let text = format!(
            "{PROVIDER}public function register() {{ $this->app->bind($abstract, Stripe::class); $this->app->bind('pay', Stripe::class); $this->app->bind(Pay::class, $make); $this->app->bind(Pay::class, fn() => new $cls); $this->app->bind(Pay::class, fn() => new static); $this->app->instance(Pay::class, $x); $this->app->bind(abstract: Pay::class, concrete: Stripe::class); $this->other->bind(Pay::class, Stripe::class); $this->app->bind(static::class, Stripe::class); }} public function other() {{ $this->app->bind(Pay::class, Stripe::class); }} }}"
        );
        assert!(bindings(&text).is_empty(), "{:?}", bindings(&text));
    }
    #[test]
    fn bindings_only_in_service_providers_and_laravel_projects() {
        let plain = "<?php namespace A; class P { public function register() { $this->app->bind(X::class, Y::class); } }";
        assert!(bindings(plain).is_empty());
        let text = format!(
            "{PROVIDER}public function register() {{ $this->app->bind(Pay::class, Stripe::class); }} }}"
        );
        let off = super::super::scanner::scan_laravel(
            &text,
            &AtomicBool::new(false),
            false,
        )
        .unwrap();
        assert!(!off.symbols.iter().any(|s| s.kind == Kind::Binding));
        // A project provider base counts by name: AppServiceProvider.
        let child = "<?php namespace A; class P extends AppServiceProvider { public function register() { $this->app->bind(X::class, Y::class); } }";
        assert_eq!(bindings(child).len(), 1);
    }

    #[test]
    fn binding_closures_must_return_new_directly() {
        let text = format!(
            "{PROVIDER}public function register() {{ $this->app->bind(Pay::class, function ($app) {{ $http = new Client(); return new Stripe($http); }}); $this->app->bind(Pay::class, function ($app) {{ return $app->make(Stripe::class); }}); $this->app->bind(Pay::class, function ($app) {{ $x = new Stripe; return $x; }}); $this->app->bind(Pay::class, fn($app) => $app->make(Stripe::class)); $this->app->bind(Pay::class, fn() => new Stripe); }} }}"
        );
        let b = bindings(&text);
        assert_eq!(b.len(), 2, "{b:?}");
        assert!(b.iter().all(|s| s.target.as_deref() == Some("App\\Stripe")));
    }
    #[test]
    fn a_used_trait_named_like_a_provider_is_not_a_provider() {
        let text = "<?php namespace A; use X\\HandlesServiceProvider; class P { use HandlesServiceProvider; public function register() { $this->app->bind(X::class, Y::class); } }";
        assert!(bindings(text).is_empty());
    }
    fn listeners(text: &str) -> Vec<Symbol> {
        super::super::scanner::scan_laravel(text, &AtomicBool::new(false), true)
            .unwrap()
            .symbols
            .into_iter()
            .filter(|s| s.kind == Kind::Listener)
            .collect()
    }
    const EVENTS: &str = "<?php namespace App\\Providers; use Illuminate\\Foundation\\Support\\Providers\\EventServiceProvider; use Illuminate\\Support\\Facades\\Event; use App\\Events\\Paid; use App\\Listeners\\Mail; use App\\Listeners\\Log;\nclass E extends EventServiceProvider {\n";
    #[test]
    fn listeners_from_listen_property_and_facade() {
        let text = format!(
            "{EVENTS}protected $listen = [Paid::class => [Mail::class, Log::class], \\App\\Events\\Gone::class => [Log::class]];\n public function boot() {{ Event::listen(Paid::class, Log::class); Event::listen(Paid::class, [Mail::class, 'send']); Event::listen('x', Log::class); Event::listen(Paid::class, fn() => 1); }} }}"
        );
        let l = listeners(&text);
        let row = |i: usize| {
            (
                l[i].related[0].clone(),
                l[i].target.clone().unwrap(),
                l[i].attributes[0].clone(),
            )
        };
        // Identical (event, listener) pairs from several sources collapse to
        // one row, the earliest source wins: the two Paid facade calls repeat
        // Paid=>Mail and Paid=>Log from $listen.
        assert_eq!(l.len(), 3, "{l:?}");
        assert_eq!(
            row(0),
            (
                "App\\Events\\Paid".into(),
                "App\\Listeners\\Mail".into(),
                "laravel:listener:listen-property".into()
            )
        );
        assert_eq!(row(1).1, "App\\Listeners\\Log");
        assert_eq!(row(2).0, "App\\Events\\Gone");
        // Facade calls alone: string events, closures and extra arguments are
        // skipped, [Class, 'method'] gives the class.
        let only = format!(
            "{EVENTS}public function boot() {{ Event::listen(Paid::class, Log::class); Event::listen(Paid::class, [Mail::class, 'send']); Event::listen('x', Log::class); Event::listen(Paid::class, fn() => 1); }} }}"
        );
        let f = listeners(&only);
        assert_eq!(f.len(), 2, "{f:?}");
        assert_eq!(
            (
                f[0].related[0].as_str(),
                f[0].target.as_deref(),
                f[0].attributes[0].as_str()
            ),
            (
                "App\\Events\\Paid",
                Some("App\\Listeners\\Log"),
                "laravel:listener:facade"
            )
        );
        assert_eq!(f[1].target.as_deref(), Some("App\\Listeners\\Mail"));
        assert_eq!(l[0].container.as_deref(), Some("App\\Providers\\E"));
        assert_eq!(l[0].name, "Paid");
    }
    #[test]
    fn listeners_discovered_from_handle_type() {
        let text = "<?php namespace App\\Listeners; use App\\Events\\Paid; class Mail { public function handle(Paid $e) {} } class Inv { public function __invoke(\\App\\Events\\Gone $e) {} } class Skip { public function handle(?Paid $e) {} public function other(Paid $e) {} } class Prim { public function handle(string $e) {} } class Union { public function handle(Paid|Gone $e) {} } class None { public function handle() {} }";
        let l = listeners(text);
        assert_eq!(l.len(), 2, "{l:?}");
        assert_eq!(l[0].target.as_deref(), Some("App\\Listeners\\Mail"));
        assert_eq!(l[0].related[0], "App\\Events\\Paid");
        assert_eq!(l[0].attributes[0], "laravel:listener:discovered");
        assert_eq!(l[1].related[0], "App\\Events\\Gone");
        // Outside a Listeners namespace the same shape is a job or service.
        let other = "<?php namespace App\\Jobs; use App\\Events\\Paid; class J { public function handle(Paid $e) {} }";
        assert!(listeners(other).is_empty());
    }
    #[test]
    fn listeners_need_laravel_and_a_provider() {
        let plain = "<?php namespace A; class P { protected $listen = [X::class => [Y::class]]; public function boot() { Event::listen(X::class, Y::class); } }";
        assert!(listeners(plain).is_empty());
        let text = format!(
            "{EVENTS}protected $listen = [Paid::class => [Mail::class]]; }}"
        );
        let off = super::super::scanner::scan_laravel(
            &text,
            &AtomicBool::new(false),
            false,
        )
        .unwrap();
        assert!(!off.symbols.iter().any(|s| s.kind == Kind::Listener));
    }

    #[test]
    fn binding_closure_needs_exactly_one_return() {
        let text = format!(
            "{PROVIDER}public function register() {{ $this->app->bind(Pay::class, function ($app) {{ if ($x) {{ return new Other; }} return new Stripe; }}); $this->app->bind(Pay::class, function ($app) {{ $f = function () {{ return 1; }}; return new Stripe; }}); }} }}"
        );
        let b = bindings(&text);
        assert_eq!(b.len(), 1, "{b:?}");
        assert_eq!(b[0].target.as_deref(), Some("App\\Stripe"));
    }
    #[test]
    fn listen_property_needs_an_event_service_provider_parent() {
        let text = "<?php namespace A; use Illuminate\\Support\\ServiceProvider; use A\\Paid; use A\\Mail; class S extends ServiceProvider { protected $listen = [Paid::class => [Mail::class]]; public function boot() { \\Illuminate\\Support\\Facades\\Event::listen(Paid::class, Mail::class); } }";
        let l = listeners(text);
        // The facade call still counts for any provider; the property does not.
        assert_eq!(l.len(), 1, "{l:?}");
        assert_eq!(l[0].attributes[0], "laravel:listener:facade");
    }
    #[test]
    fn discovered_edge_does_not_repeat_a_registered_one() {
        let text = "<?php namespace App\\Listeners; use App\\Events\\Paid; use Illuminate\\Foundation\\Support\\Providers\\EventServiceProvider; class Mail { public function handle(Paid $e) {} } class E extends EventServiceProvider { protected $listen = [Paid::class => [Mail::class]]; }";
        let l = listeners(text);
        assert_eq!(l.len(), 1, "{l:?}");
        assert_eq!(l[0].attributes[0], "laravel:listener:listen-property");
    }

    #[test]
    fn stock_alias_skeleton_keeps_its_listen_edges() {
        let text = "<?php namespace App\\Providers; use Illuminate\\Foundation\\Support\\Providers\\EventServiceProvider as ServiceProvider; use App\\Events\\Paid; use App\\Listeners\\Mail; class EventServiceProvider extends ServiceProvider { protected $listen = [Paid::class => [Mail::class]]; }";
        let l = listeners(text);
        assert_eq!(l.len(), 1, "{l:?}");
        assert_eq!(l[0].attributes[0], "laravel:listener:listen-property");
    }
    #[test]
    fn plain_service_provider_alias_gives_no_listen_edges() {
        let text = "<?php namespace App\\Providers; use Illuminate\\Support\\ServiceProvider; use App\\Events\\Paid; use App\\Listeners\\Mail; class AppServiceProvider extends ServiceProvider { protected $listen = [Paid::class => [Mail::class]]; }";
        assert!(listeners(text).is_empty());
    }
}
