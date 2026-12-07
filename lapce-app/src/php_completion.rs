//! Native PHP popup adapter. No parsing, filesystem access or UI state here.
use lapce_php::CursorContext;
use lapce_rpc::proxy::PhpIndexSymbol;
use lsp_types::{CompletionItem, CompletionItemKind as K};
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub context: Option<CursorContext>,
    pub owner: Option<String>,
    /// Set for `$this->name->`: `receiver_class` is the enclosing class and
    /// the proxy resolves the property's declared type. `owner` stays None.
    pub receiver_property: Option<String>,
    /// Enclosing class for `receiver_property`; used only as the RPC
    /// container. `owner` stays None so no local members are merged.
    pub receiver_class: Option<String>,
    /// Set for `name(...)->`: the proxy resolves the function's declared
    /// return class. `owner` stays None.
    pub receiver_function: Option<String>,
    pub allow_nonpublic: bool,
    pub namespace: bool,
    pub variables: Vec<String>,
    pub unsaved: Vec<PhpIndexSymbol>,
    /// Immutable current revision, bounded by caller. Used only for safe import
    /// planning, never project I/O or reparsing the workspace.
    pub revision: Option<u64>,
    pub import_context: Option<lapce_php::import::ImportContext>,
    pub source: Option<std::sync::Arc<str>>,
    pub workspace_root: Option<std::path::PathBuf>,
    pub current_namespace: String,
    pub imports: std::collections::BTreeMap<String, String>,
}
/// Only a bounded prefix is passed here. The current AST wins where available.
pub fn request(
    prefix: &str,
    context: Option<CursorContext>,
    class: Option<String>,
) -> Request {
    let trim = prefix.trim_end();
    let token = trim
        .rsplit(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$' | '\\'))
        .next()
        .unwrap_or("");
    let before = trim.strip_suffix(token).unwrap_or(trim).trim_end();
    let context = context.or_else(|| {
        Some(if before.ends_with("->") {
            CursorContext::InstanceMember
        } else if before.ends_with("::") {
            CursorContext::StaticMember
        } else if token.starts_with('$') {
            CursorContext::Variable
        } else {
            let word = if prefix.ends_with(char::is_whitespace) {
                token
            } else {
                before.split_whitespace().last().unwrap_or("")
            };
            match word {
                "new" => CursorContext::New,
                "use" => CursorContext::Import,
                "extends" => CursorContext::Extends,
                "implements" => CursorContext::Implements,
                _ => CursorContext::Expression,
            }
        })
    });
    let receiver = before
        .strip_suffix("->")
        .or_else(|| before.strip_suffix("::"))
        .unwrap_or("")
        .trim_end()
        .rsplit(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$' | '\\'))
        .next()
        .unwrap_or("");
    let chained = dynamic_receiver(prefix);
    let owner = if chained {
        None
    } else {
        match receiver {
            "$this" | "self" | "static" => class,
            _ if receiver.starts_with('\\') => {
                Some(receiver.trim_start_matches('\\').to_owned())
            }
            _ => None,
        }
    };
    Request {
        context,
        owner,
        receiver_property: None,
        receiver_class: None,
        receiver_function: None,
        allow_nonpublic: matches!(receiver, "$this" | "self" | "static" | "parent"),
        namespace: token.contains('\\'),
        variables: vec![],
        unsaved: vec![],
        source: None,
        workspace_root: None,
        import_context: None,
        revision: None,
        current_namespace: String::new(),
        imports: Default::default(),
    }
}
/// Matches exactly `$this->name->` or `$this?->name?->` (with the member being
/// typed after it). Deeper chains, other receivers and anything glued to
/// `$this` give None.
pub fn this_property_receiver(prefix: &str) -> Option<String> {
    let ident = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '\\');
    let trim = prefix.trim_end();
    let before = trim.trim_end_matches(ident).trim_end();
    let expr = before
        .strip_suffix("?->")
        .or_else(|| before.strip_suffix("->"))?
        .trim_end();
    let name_len = expr
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .map(char::len_utf8)
        .sum::<usize>();
    let name = &expr[expr.len() - name_len..];
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let head = expr[..expr.len() - name_len].trim_end();
    let head = head
        .strip_suffix("?->")
        .or_else(|| head.strip_suffix("->"))?
        .trim_end();
    let rest = head.strip_suffix("$this")?;
    if rest
        .chars()
        .last()
        .is_some_and(|c| ident(c) || matches!(c, '>' | ':'))
    {
        return None;
    }
    Some(name.to_owned())
}
/// The class `collect(...)` returns.
pub const COLLECTION_CLASS: &str = "Illuminate\\Support\\Collection";
/// The function name when the receiver being completed is exactly one global
/// call, as in `collect($rows)->`, `\\helper([1, 2])->fi` or `$x = foo()?->`.
/// Anything else (`$x->foo()->`, `A::foo()->`, `foo_bar` glued names,
/// `foo($a)->map(...)->`, an unbalanced call, `new`/`function`/keyword heads)
/// gives None, so deeper chains stay unknown. Parentheses inside quoted strings
/// are skipped. The name is returned without a leading backslash.
pub fn single_call_receiver(prefix: &str) -> Option<String> {
    let trim = prefix.trim_end();
    let ident = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '\\');
    let before = trim.trim_end_matches(ident).trim_end();
    let expr = before
        .strip_suffix("?->")
        .or_else(|| before.strip_suffix("->"))
        .map(str::trim_end)?;
    if !expr.ends_with(')') {
        return None;
    }
    let bytes = expr.as_bytes();
    for (open, _) in expr.match_indices('(') {
        let head = expr[..open].trim_end();
        let name_len = head
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '\\'))
            .map(char::len_utf8)
            .sum::<usize>();
        let name = &head[head.len() - name_len..];
        let bare = name.trim_start_matches('\\');
        if bare.is_empty()
            || bare.starts_with(|c: char| c.is_ascii_digit())
            || bare.contains("\\\\")
            || bare.ends_with('\\')
        {
            continue;
        }
        let before_name = head[..head.len() - name_len].trim_end();
        if before_name
            .chars()
            .last()
            .is_some_and(|c| ident(c) || matches!(c, '>' | ':' | '&'))
            || ["new", "function", "fn", "return", "echo", "static", "use", "if", "while", "switch", "match", "array", "list", "isset", "unset", "empty", "exit", "die", "print"]
                .contains(&bare.to_ascii_lowercase().as_str())
        {
            continue;
        }
        let mut depth = 0usize;
        let mut quote = 0u8;
        let mut j = open;
        while j < bytes.len() {
            let b = bytes[j];
            if quote != 0 {
                if b == b'\\' {
                    j += 1;
                } else if b == quote {
                    quote = 0;
                }
            } else {
                match b {
                    b'\'' | b'"' => quote = b,
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            if j + 1 == bytes.len() {
                                return Some(bare.to_owned());
                            }
                            break;
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }
    }
    None
}
/// True for exactly one global `collect(...)` call.
pub fn collect_call_receiver(prefix: &str) -> bool {
    single_call_receiver(prefix).is_some_and(|n| n.eq_ignore_ascii_case("collect"))
}
/// Receivers that are not a plain name: `$this->prop->` (resolved by the proxy,
/// `owner` stays None so no local enclosing-class members merge) and one
/// `collect(...)->` call (`owner` is the Collection class, so the editor's
/// local-member merge looks for members of that class only). `receiver` is the
/// plain receiver already parsed, empty for any call or chain. Runs after
/// `owner` was set from `receiver`, and only touches a request whose owner is
/// still None.
/// What a go-to-definition on `member` resolves its owner from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberReceiver {
    /// `$this->property->member`
    Property(String),
    /// `name(...)->member` for a global function other than `collect`
    Function(String),
    /// `collect(...)->member`
    Class(String),
}
/// `(receiver, member)` when `col` is on the member name of `$this->p->m`,
/// `fn(...)->m` or `collect(...)->m`. Exactly the shapes completion and hover
/// accept, so they cannot disagree; anything else is None.
pub fn call_member_at(line: &str, col: usize) -> Option<(MemberReceiver, String)> {
    if let Some((property, member)) = crate::php_this_hover::property_member_at(line, col) {
        return Some((MemberReceiver::Property(property.to_owned()), member.to_owned()));
    }
    let mut col = col.min(line.len());
    while !line.is_char_boundary(col) {
        col -= 1;
    }
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut s = col;
    while let Some(c) = line[..s].chars().next_back() {
        if is_name(c) { s -= c.len_utf8() } else { break }
    }
    let mut e = col;
    while let Some(c) = line[e..].chars().next() {
        if is_name(c) { e += c.len_utf8() } else { break }
    }
    if s >= e || line[s..].starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let name = single_call_receiver(&line[..s])?;
    let receiver = if name.eq_ignore_ascii_case("collect") {
        MemberReceiver::Class(COLLECTION_CLASS.to_owned())
    } else {
        MemberReceiver::Function(name)
    };
    Some((receiver, line[s..e].to_owned()))
}
pub fn apply_call_receiver(
    request: &mut Request,
    prefix: &str,
    receiver: &str,
    this_property: Option<(String, String)>,
) {
    if !receiver.is_empty()
        || request.owner.is_some()
        || !matches!(request.context, Some(CursorContext::InstanceMember))
    {
        return;
    }
    if let Some((property, class)) = this_property {
        request.receiver_class = Some(class);
        request.receiver_property = Some(property);
        request.allow_nonpublic = false;
    } else if let Some(function) = single_call_receiver(prefix) {
        request.allow_nonpublic = false;
        if function.eq_ignore_ascii_case("collect") {
            request.owner = Some(COLLECTION_CLASS.to_owned());
        } else {
            request.receiver_function = Some(function);
        }
    }
}
pub fn immediate(prefix: &str) -> bool {
    let t = prefix.trim_end();
    t.ends_with('$')
        || t.ends_with("->")
        || t.ends_with("::")
        || t.ends_with('\\')
        || ((prefix.ends_with(' ') || prefix.ends_with('\t'))
            && matches!(
                t.split_whitespace().last(),
                Some("new" | "use" | "extends" | "implements")
            ))
}
pub fn bucket(context: &Option<CursorContext>, kind: Option<K>) -> u8 {
    use CursorContext::*;
    let Some(context) = context else { return 0 };
    let preferred = match context {
        Variable => matches!(kind, Some(K::VARIABLE | K::FIELD)),
        InstanceMember => matches!(kind, Some(K::METHOD | K::FIELD | K::PROPERTY)),
        StaticMember => matches!(
            kind,
            Some(K::METHOD | K::CONSTANT | K::FIELD | K::ENUM_MEMBER)
        ),
        New | Extends => kind == Some(K::CLASS),
        Implements => kind == Some(K::INTERFACE),
        Import | Type => {
            matches!(kind, Some(K::CLASS | K::INTERFACE | K::ENUM | K::MODULE))
        }
        Expression => matches!(kind, Some(K::FUNCTION | K::CLASS | K::VARIABLE)),
        NonPhp(_) => false,
    };
    if preferred { 0 } else { 1 }
}
fn symbols_alias_qualified(symbols: &[PhpIndexSymbol], qualified: &str) -> bool {
    symbols.iter().any(|s| {
        s.qualified == qualified
            && s.attributes.iter().any(|a| a == "laravel:local-scope")
    })
}
fn shadow_key(s: &PhpIndexSymbol) -> (bool, String) {
    if s.kind == "method" {
        (true, s.name.to_lowercase())
    } else {
        (false, s.name.trim_start_matches('$').to_owned())
    }
}
pub fn candidates(
    request: &Request,
    symbols: Vec<PhpIndexSymbol>,
) -> Vec<CompletionItem> {
    if matches!(request.context, Some(CursorContext::NonPhp(_))) {
        return vec![];
    }
    if matches!(request.context, Some(CursorContext::Variable)) {
        return request
            .variables
            .iter()
            .map(|name| CompletionItem {
                label: name.clone(),
                kind: Some(K::VARIABLE),
                insert_text: Some(name.clone()),
                detail: Some("native PHP local declaration".into()),
                ..Default::default()
            })
            .collect();
    }
    let mut symbols = symbols;
    symbols.retain(|s| {
        s.attributes.iter().any(|a| a == "laravel:local-scope")
            || !request
                .unsaved
                .iter()
                .any(|local| local.qualified == s.qualified)
    });
    // `$this->prop->`: the open document's members of the enclosing class are
    // not members of the property's type, so no local merge.
    let locals = request
        .unsaved
        .iter()
        .filter(|_| request.receiver_property.is_none() && request.receiver_function.is_none())
        .filter(|local| !symbols_alias_qualified(&symbols, &local.qualified))
        .cloned()
        .collect::<Vec<_>>();
    symbols.extend(locals);
    // Member-context symbols come from the proxy already restricted to the
    // owner and its ancestors (completion_query_scoped), plus unsaved members
    // of the owner itself, so a same-name member of an unrelated class never
    // reaches this point. Methods fold case; properties are case-sensitive.
    // Documented (@property/@method) members never shadow a real member of
    // the same name and kind, including one inherited from a parent class.
    let documented =
        |s: &PhpIndexSymbol| s.attributes.iter().any(|a| a == "phpdoc:member");
    let real = symbols
        .iter()
        .filter(|s| {
            matches!(s.kind.as_str(), "method" | "property") && !documented(s)
        })
        .map(|s| shadow_key(s))
        .collect::<std::collections::BTreeSet<_>>();
    symbols.retain(|s| !documented(s) || !real.contains(&shadow_key(s)));
    let local_class_names = symbols.iter().filter(|symbol| request.import_context.is_some() && class_position(request) && symbol.namespace.eq_ignore_ascii_case(&request.current_namespace)
        && matches!(symbol.kind.as_str(), "class" | "interface" | "trait" | "enum"))
        .map(|symbol| symbol.name.to_lowercase()).collect::<std::collections::BTreeSet<_>>();
    let mut import_positions = std::collections::BTreeMap::new();
    symbols
        .into_iter()
        .filter_map(|s| {
            let kind = match s.kind.as_str() {
                "class" => K::CLASS,
                "interface" => K::INTERFACE,
                "trait" => K::CLASS,
                "enum" => K::ENUM,
                "function" => K::FUNCTION,
                "method" => K::METHOD,
                "property" => K::FIELD,
                "constant" => K::CONSTANT,
                "namespace" => K::MODULE,
                _ => return None,
            };
            let member = matches!(
                request.context,
                Some(CursorContext::InstanceMember | CursorContext::StaticMember)
            );
            if member {
                if (request.owner.is_none() && request.receiver_property.is_none() && request.receiver_function.is_none()) || s.container.is_none() {
                    return None;
                }
                if !matches!(s.kind.as_str(), "method" | "property" | "constant") {
                    return None;
                }
                if matches!(request.context, Some(CursorContext::InstanceMember))
                    && (s.is_static || s.kind == "constant")
                    && !s.attributes.iter().any(|a| a == "laravel:local-scope")
                {
                    return None;
                }
                if matches!(request.context, Some(CursorContext::StaticMember))
                    && !s.is_static
                    && s.kind != "constant"
                {
                    return None;
                }
                // Without a full access checker, only public/implicit-public members.
                if !request.allow_nonpublic
                    && s.visibility.as_deref().is_some_and(|v| v != "public")
                {
                    return None;
                }
            } else if s.container.is_some() {
                return None;
            }
            match request.context {
                Some(CursorContext::New | CursorContext::Extends)
                    if s.kind != "class" =>
                {
                    return None;
                }
                Some(CursorContext::Implements) if s.kind != "interface" => {
                    return None;
                }
                Some(CursorContext::Type) if s.kind == "namespace" => return None,
                Some(CursorContext::Import | CursorContext::Type)
                    if !matches!(
                        s.kind.as_str(),
                        "class" | "interface" | "trait" | "enum" | "namespace"
                    ) =>
                {
                    return None;
                }
                _ => {}
            }
            let name = if member
                && s.kind == "property"
                && matches!(request.context, Some(CursorContext::InstanceMember))
            {
                s.name.trim_start_matches('$').to_owned()
            } else if request.namespace {
                s.qualified.clone()
            } else {
                s.name.clone()
            };
            // Global declarations insert an absolute name, avoiding an accidental
            // reference to a same-named class in the current namespace.
            let mut insert = if matches!(request.context, Some(CursorContext::Import)) {
                s.qualified.clone()
            } else if member || s.kind == "namespace" {
                name.clone()
            } else {
                format!("\\{}", s.qualified)
            };
            let mut additional_text_edits = None;
            if class_position(request)
                && matches!(s.kind.as_str(), "class" | "interface" | "trait" | "enum")
                && !request.namespace
                && !(local_class_names.contains(&s.name.to_lowercase()) && !s.namespace.eq_ignore_ascii_case(&request.current_namespace))
            {
                if let (Some(context), Some(source)) = (&request.import_context, &request.source) {
                    let plan = context.plan(&s.qualified);
                    insert = plan.insert_text;
                    if let Some((offset, new_text)) = plan.edit {
                        let position = *import_positions.entry(offset).or_insert_with(|| byte_position(source, offset));
                        if let Some(position) = position {
                            additional_text_edits = Some(vec![lsp_types::TextEdit {
                                range: lsp_types::Range::new(position, position),
                                new_text,
                            }]);
                        } else {
                            insert = format!("\\{}", s.qualified);
                        }
                    }
                }
            }
            Some(CompletionItem {
                label: name.clone(),
                kind: Some(kind),
                filter_text: Some(name),
                insert_text: Some(insert),
                additional_text_edits,
                data: request.revision.map(|revision| serde_json::json!({"native_php_revision": revision})),
                sort_text: Some(format!("php:{}:{}", declaration_priority(request, &s), s.qualified)),
                detail: Some(format!(
                    // The popup truncates long details, so the marker goes
                    // before the path. native_qualified() reads up to the
                    // first " (", so the qualified name is unaffected.
                    "native PHP: {}{} ({})",
                    s.qualified,
                    if s.attributes.iter().any(|a| a == "phpdoc:member") { " (documented)" } else { "" },
                    display_path(request, &s).display()
                )),
                ..Default::default()
            })
        })
        .collect()
}
fn byte_position(source: &str, offset: usize) -> Option<lsp_types::Position> {
    let before = source.get(..offset)?;
    let line = before.bytes().filter(|byte| *byte == b'\n').count();
    let column = before.rsplit('\n').next()?.encode_utf16().count();
    Some(lsp_types::Position::new(line.try_into().ok()?, column.try_into().ok()?))
}

pub fn class_position(request: &Request) -> bool {
    matches!(request.context, Some(CursorContext::Type | CursorContext::New | CursorContext::Extends | CursorContext::Implements))
}
fn display_path<'a>(request: &Request, symbol: &'a PhpIndexSymbol) -> &'a std::path::Path {
    request.workspace_root.as_deref().and_then(|root| symbol.path.strip_prefix(root).ok()).unwrap_or(&symbol.path)
}
/// Scope proximity is a tie-breaker after label match quality, never an
/// excuse to hide an exact project match behind unrelated local declarations.
fn declaration_priority(request: &Request, symbol: &PhpIndexSymbol) -> u8 {
    if !class_position(request) { return 2; }
    if request.imports.values().any(|qualified| qualified.eq_ignore_ascii_case(&symbol.qualified)) {
        0
    } else if symbol.namespace.eq_ignore_ascii_case(&request.current_namespace) {
        1
    } else if display_path(request, symbol).components().next().is_some_and(|part| part.as_os_str() == "vendor") {
        3
    } else { 2 }
}
pub fn proximity(item: &CompletionItem) -> u8 {
    item.sort_text.as_deref().and_then(|sort| sort.strip_prefix("php:"))
        .and_then(|sort| sort.split(':').next()).and_then(|rank| rank.parse().ok()).unwrap_or(2)
}

/// Bounded line-only lookup. False evidence/context must preserve normal F12.
pub fn definition_member(
    laravel: bool,
    allowed: bool,
    line: &str,
    column: usize,
) -> Option<(String, String)> {
    if !laravel || !allowed {
        return None;
    }
    let end = line
        .get(column..)?
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .map_or(line.len(), |n| column + n);
    let prefix = line.get(..end)?;
    if request(prefix, None, None).context != Some(CursorContext::StaticMember) {
        return None;
    }
    let receiver = receiver(prefix);
    if receiver.is_empty() || receiver.starts_with('$') {
        return None;
    }
    let name = prefix
        .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()?;
    (!name.is_empty()).then(|| (receiver.into(), name.into()))
}
/// Match quality remains Nucleo-owned. These are tie-breakers after its score.
pub fn boundary_bonus(label: &str, input: &str) -> u8 {
    let mut initials = String::new();
    let mut prev = None;
    for c in label.chars() {
        if prev.is_none()
            || prev == Some('_')
            || c.is_uppercase() && prev.is_some_and(|p: char| p.is_lowercase())
        {
            initials.extend(c.to_lowercase());
        }
        prev = Some(c);
    }
    if !input.is_empty() && initials.starts_with(&input.to_lowercase()) {
        1
    } else {
        0
    }
}
pub fn hidden(label: &str, input: &str) -> u8 {
    u8::from(label.starts_with('_') && !input.starts_with('_'))
}
#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn symbol(
        name: &str,
        kind: &str,
        owner: Option<&str>,
        is_static: bool,
    ) -> PhpIndexSymbol {
        PhpIndexSymbol {
            path: "A.php".into(),
            name: name.into(),
            qualified: format!("App\\{name}"),
            kind: kind.into(),
            namespace: "App".into(),
            container: owner.map(str::to_owned),
            visibility: Some("public".into()),
            is_static,
            alias: None,
            target: None,
            attributes: vec![],
            byte: 0,
            end: 1,
            line: 0,
            column: 0,
        }
    }
    #[test]
    fn native_definition_skips_cached_comment_and_string_regions() {
        use std::sync::atomic::AtomicUsize;
        for source in ["<?php // Account::settled", "<?php $s='Account::settled';"] {
            let document = lapce_php::Document::new_context(
                lapce_xi_rope::Rope::from(source),
                false,
                &AtomicUsize::new(0),
            )
            .unwrap();
            let offset = source.find("settled").unwrap() + 3;
            assert!(
                definition_member(
                    true,
                    document.completion_allowed(offset),
                    source,
                    offset
                )
                .is_none()
            );
        }
    }
    #[test]
    fn native_definition_gates_and_line_utf8() {
        for (laravel, allowed) in [(false, true), (true, false)] {
            assert!(
                definition_member(laravel, allowed, "Other::save();", 9).is_none()
            );
        }
        assert_eq!(
            definition_member(true, true, "/* λ */ Account::settled();", 21),
            Some(("Account".into(), "settled".into()))
        );
    }
    #[test]
    fn laravel_local_scope_survives_unsaved_original_and_instance_filter() {
        let symbol = PhpIndexSymbol {
            path: "Ledger.php".into(),
            name: "recent".into(),
            qualified: "Domain\\Ledger::recent".into(),
            kind: "method".into(),
            namespace: "Domain".into(),
            container: Some("Domain\\Ledger".into()),
            visibility: Some("public".into()),
            is_static: true,
            alias: None,
            target: Some("Domain\\Ledger::recent".into()),
            attributes: vec!["laravel:local-scope".into()],
            byte: 0,
            end: 0,
            line: 0,
            column: 0,
        };
        for context in [CursorContext::StaticMember, CursorContext::InstanceMember] {
            let mut request = Request {
                context: Some(context),
                owner: Some("Domain\\Ledger".into()),
                ..Default::default()
            };
            let mut original = symbol.clone();
            original.is_static = false;
            original.visibility = Some("protected".into());
            original.attributes.clear();
            request.unsaved.push(original);
            request.allow_nonpublic = true;
            assert_eq!(
                candidates(&request, vec![symbol.clone()])
                    .iter()
                    .filter(|s| s.label == "recent")
                    .count(),
                1
            );
        }
    }
    #[test]
    fn triggers_and_context_buckets() {
        for prefix in ["$", "$x->", "A::", "new ", "use ", "App\\"] {
            assert!(immediate(prefix), "{prefix}");
        }
        assert!(!immediate("hello "));
        assert_eq!(bucket(&Some(CursorContext::New), Some(K::CLASS)), 0);
        assert_eq!(bucket(&Some(CursorContext::New), Some(K::FUNCTION)), 1);
        assert_eq!(hidden("__invoke", "i"), 1);
        assert_eq!(hidden("__invoke", "_"), 0);
        assert_eq!(boundary_bonus("User_Controller", "uc"), 1);
    }
    #[test]
    fn class_member_and_unknown_receiver_filter() {
        let req = request(
            "$this->",
            Some(CursorContext::InstanceMember),
            Some("App\\C".into()),
        );
        let items = candidates(
            &req,
            vec![
                symbol("save", "method", Some("App\\C"), false),
                symbol("global", "function", None, false),
            ],
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "save");
        let unknown = request("$unknown->", None, None);
        assert!(
            candidates(
                &unknown,
                vec![symbol("save", "method", Some("App\\C"), false)]
            )
            .is_empty()
        );
        let req = request("new ", None, None);
        let items = candidates(
            &req,
            vec![
                symbol("C", "class", None, false),
                symbol("f", "function", None, false),
            ],
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].insert_text.as_deref(), Some("\\App\\C"));
    }
}

pub fn receiver(prefix: &str) -> &str {
    if dynamic_receiver(prefix) {
        return "";
    }
    let trim = prefix.trim_end();
    let token = trim
        .rsplit(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$' | '\\'))
        .next()
        .unwrap_or("");
    let before = trim.strip_suffix(token).unwrap_or(trim).trim_end();
    before
        .strip_suffix("->")
        .or_else(|| before.strip_suffix("::"))
        .unwrap_or("")
        .trim_end()
        .rsplit(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$' | '\\'))
        .next()
        .unwrap_or("")
}
pub fn query_filters(request: &Request) -> (Vec<String>, Option<bool>) {
    use CursorContext::*;
    let kinds: &[&str] = match request.context {
        Some(New | Extends) => &["class"],
        Some(Implements) => &["interface"],
        Some(Import) => &["class", "interface", "trait", "enum", "namespace"],
        Some(Type) => &["class", "interface", "trait", "enum"],
        Some(InstanceMember) => &["method", "property"],
        Some(StaticMember) => &["method", "property", "constant"],
        _ => &[
            "class",
            "interface",
            "trait",
            "enum",
            "namespace",
            "function",
            "constant",
        ],
    };
    (
        kinds.iter().map(|s| s.to_string()).collect(),
        match request.context {
            Some(InstanceMember) => Some(false),
            Some(StaticMember) => Some(true),
            _ => None,
        },
    )
}
#[cfg(test)]
mod property_receiver_tests {
    use super::*;
    #[test]
    fn collect_receiver_owns_only_the_collection_class() {
        let mut request = request("collect($x)->", Some(CursorContext::InstanceMember), Some("App\\C".into()));
        assert!(request.owner.is_none(), "chain is unknown before the shape runs");
        apply_call_receiver(&mut request, "collect($x)->", "", this_property_receiver("collect($x)->").zip(Some("App\\C".into())));
        assert_eq!(request.owner.as_deref(), Some(COLLECTION_CLASS));
        assert!(request.receiver_property.is_none() && request.receiver_class.is_none());
        assert!(!request.allow_nonpublic);
        let server = super::tests::symbol("filter", "method", Some(COLLECTION_CLASS), false);
        let labels = candidates(&request, vec![server])
            .into_iter()
            .map(|i| i.label)
            .collect::<Vec<_>>();
        // Only the server's Collection member. The editor merges local members
        // for `owner` (now Collection), not for the enclosing class.
        assert_eq!(labels, ["filter"]);
    }
    #[test]
    fn go_to_member_shapes() {
        let at = |line: &str, needle: &str| call_member_at(line, line.find(needle).unwrap() + 1);
        assert_eq!(
            at("  return $this->repo->find($id);", "find"),
            Some((MemberReceiver::Property("repo".into()), "find".into()))
        );
        assert_eq!(
            at("$x = helper($a, 'b')->go();", "go"),
            Some((MemberReceiver::Function("helper".into()), "go".into()))
        );
        assert_eq!(
            at("collect($a)?->filter(fn($v) => $v);", "filter"),
            Some((MemberReceiver::Class(COLLECTION_CLASS.into()), "filter".into()))
        );
        for (line, needle) in [
            ("$x->helper()->go();", "go"),
            ("helper($a)->map(fn($v) => $v)->go();", "go"),
            ("$this->a->b->go();", "go"),
            ("helper()->", "helper"),
            ("foo(1)->1;", "1"),
            ("$y->go();", "go"),
        ] {
            assert_eq!(at(line, needle), None, "{line}");
        }
    }
    #[test]
    fn single_call_names() {
        for (prefix, want) in [
            ("helper($a)->", "helper"),
            ("\\App\\helper(1)?->fi", "App\\helper"),
            ("$x = tap(new Foo(1, 'a)'))->", "tap"),
            ("foo(bar($a)->", "bar"),
            ("collect([1])->", "collect"),
        ] {
            assert_eq!(single_call_receiver(prefix).as_deref(), Some(want), "{prefix}");
        }
        for prefix in [
            "$x->helper()->",
            "A::helper()->",
            "helper($a)->map(fn($v) => $v)->",
            "new Foo()->",
            "(new Foo())->",
            "helper()",
            "helper($a",
            "$this->repo()->",
            "return ($a)->",
        ] {
            assert_eq!(single_call_receiver(prefix), None, "{prefix}");
        }
    }
    #[test]
    fn function_receiver_sets_only_receiver_function() {
        let mut request = request("helper()->", Some(CursorContext::InstanceMember), Some("App\\C".into()));
        apply_call_receiver(&mut request, "helper()->", "", None);
        assert!(request.owner.is_none() && request.receiver_property.is_none());
        assert_eq!(request.receiver_function.as_deref(), Some("helper"));
        let server = super::tests::symbol("go", "method", Some("App\\Out"), false);
        let labels = candidates(&request, vec![server]).into_iter().map(|i| i.label).collect::<Vec<_>>();
        assert_eq!(labels, ["go"]);
    }
    #[test]
    fn plain_receivers_are_untouched_by_call_shapes() {
        let mut request = request("$this->", Some(CursorContext::InstanceMember), Some("App\\C".into()));
        apply_call_receiver(&mut request, "$this->", "$this", None);
        assert_eq!(request.owner.as_deref(), Some("App\\C"));
        let mut request = request_for_this_property();
        apply_call_receiver(&mut request, "$this->repo->", "", Some(("repo".into(), "App\\C".into())));
        assert!(request.owner.is_none());
        assert_eq!(request.receiver_class.as_deref(), Some("App\\C"));
        assert_eq!(request.receiver_property.as_deref(), Some("repo"));
    }
    fn request_for_this_property() -> Request {
        request("$this->repo->", Some(CursorContext::InstanceMember), Some("App\\C".into()))
    }
    #[test]
    fn collect_call_shapes() {
        for prefix in [
            "collect($rows)->",
            "collect($rows)->fi",
            "\\collect([1, 2])->",
            "$x = collect(['a)', \"b(\"])?->",
            "foo(collect($a)->",
            "collect(array_map(fn($v) => $v, $a))->",
            "collect ($a)->",
        ] {
            assert!(collect_call_receiver(prefix), "{prefix}");
        }
        for prefix in [
            "$x->collect($a)->",
            "A::collect($a)->",
            "foo_collect($a)->",
            "collect($a)->map(fn($v) => $v)->",
            "collect($a->",
            "collect($a)",
            "collect->",
            "mycollect($a)->",
            "collect('(')->x->",
        ] {
            assert!(!collect_call_receiver(prefix), "{prefix}");
        }
    }
    #[test]
    fn receiver_property_drops_local_enclosing_members() {
        let mut request = Request {
            context: Some(CursorContext::InstanceMember),
            receiver_class: Some("App\\C".into()),
            receiver_property: Some("repo".into()),
            ..Default::default()
        };
        request
            .unsaved
            .push(super::tests::symbol("foo", "method", Some("App\\C"), false));
        let server = super::tests::symbol("find", "method", Some("App\\Repo"), false);
        let labels = candidates(&request, vec![server])
            .into_iter()
            .map(|i| i.label)
            .collect::<Vec<_>>();
        assert_eq!(labels, ["find"]);
    }
    #[test]
    fn exact_shapes() {
        for (prefix, want) in [
            ("$this->repo->", "repo"),
            ("$this->repo->fi", "repo"),
            ("$this?->repo->", "repo"),
            ("$this->repo?->", "repo"),
            ("$this?->repo?->ba", "repo"),
            ("$x = 1; $this->_r2->", "_r2"),
            ("foo($this->repo->", "repo"),
        ] {
            assert_eq!(this_property_receiver(prefix).as_deref(), Some(want), "{prefix}");
        }
    }
    #[test]
    fn deeper_and_other_receivers_refused() {
        for prefix in [
            "$this->a->b->",
            "$this->a->b->c",
            "$this->",
            "$this->repo",
            "$other->repo->",
            "$thisx->repo->",
            "$a$this->repo->",
            "$a->$this->repo->",
            "A::$this->repo->",
            "$this->repo()->",
            "$this->repo[0]->",
            "self::$repo->",
            "$this->1->",
            "->repo->",
        ] {
            assert_eq!(this_property_receiver(prefix), None, "{prefix}");
        }
    }
    #[test]
    fn plain_request_never_sets_it() {
        let r = request("$this->repo->", Some(CursorContext::InstanceMember), Some("App\\C".into()));
        assert!(r.owner.is_none() && r.receiver_property.is_none());
    }
}

#[cfg(test)]
mod chain_tests {
    use super::*;
    #[test]
    fn chain_is_unknown_not_this() {
        assert_eq!(receiver("$this->repo->"), "");
        assert!(
            request(
                "$this->repo->",
                Some(CursorContext::InstanceMember),
                Some("App\\C".into())
            )
            .owner
            .is_none()
        );
    }
}

#[cfg(test)]
mod qualified_tests {
    use super::*;
    #[test]
    fn leading_backslash_filter_and_insert_are_single_qualified_name() {
        let request = request("new \\App\\Mo", Some(CursorContext::New), None);
        let symbol = PhpIndexSymbol {
            path: "Model.php".into(),
            name: "Model".into(),
            qualified: "App\\Model".into(),
            kind: "class".into(),
            namespace: "App".into(),
            container: None,
            visibility: None,
            is_static: false,
            alias: None,
            target: None,
            attributes: vec![],
            byte: 0,
            end: 0,
            line: 0,
            column: 0,
        };
        let result = candidates(&request, vec![symbol]);
        assert_eq!(result[0].filter_text.as_deref(), Some("App\\Model"));
        assert_eq!(result[0].insert_text.as_deref(), Some("\\App\\Model"));
    }
}

#[cfg(test)]
mod latency_tests {
    use super::*;
    /// Reproduce with `cargo test -p lapce-app native_50k -- --ignored --nocapture`.
    /// Adapter CPU only, excludes indexing, UI and RPC transport.
    #[test]
    #[ignore]
    fn native_50k_adapter_baseline() {
        let symbols = (0..50000)
            .map(|i| PhpIndexSymbol {
                path: format!("vendor/package{i}/Model.php").into(),
                name: format!("Model{i}"),
                qualified: format!("Vendor\\Package{i}\\Model{i}"),
                kind: "class".into(),
                namespace: format!("Vendor\\Package{i}"),
                container: None,
                visibility: None,
                is_static: false,
                alias: None,
                target: None,
                attributes: vec![],
                byte: 0,
                end: 0,
                line: 0,
                column: 0,
            })
            .collect::<Vec<_>>();
        let request = request("new Mo", Some(CursorContext::New), None);
        let mut samples = vec![];
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let items = candidates(&request, symbols.clone());
            assert_eq!(items.len(), 50000);
            samples.push(start.elapsed().as_secs_f64() * 1000.);
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "native50k adapter debug min_ms={:.3} median_ms={:.3} no_lsp=true",
            samples[0], samples[2]
        );
    }
}

fn dynamic_receiver(prefix: &str) -> bool {
    let trim = prefix.trim_end();
    let token = trim
        .rsplit(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$' | '\\'))
        .next()
        .unwrap_or("");
    let before = trim.strip_suffix(token).unwrap_or(trim).trim_end();
    let receiver_expression = before
        .strip_suffix("->")
        .or_else(|| before.strip_suffix("::"))
        .unwrap_or("")
        .trim_end();
    if receiver_expression.ends_with(')') || receiver_expression.ends_with(']') {
        return true;
    }
    let receiver = receiver_expression
        .rsplit(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$' | '\\'))
        .next()
        .unwrap_or("");
    let preceding = receiver_expression
        .strip_suffix(receiver)
        .unwrap_or("")
        .trim_end();
    preceding.ends_with("->")
        || preceding.ends_with("?->")
        || preceding.ends_with("::")
}
pub fn trigger_session(prefix: &str, current: Option<bool>) -> bool {
    immediate(prefix) && current.unwrap_or(true)
}
#[cfg(test)]
mod session_tests {
    use super::*;
    use super::tests::symbol;
    #[test]
    fn separate_statement_is_not_chain() {
        for prefix in [
            "$this->x = 1; $this->",
            "foo($this->a, $this->",
            "if ($this->x && $this->",
            "[$this->a, $this->",
            "$a . $this->",
        ] {
            assert_eq!(receiver(prefix), "$this", "{prefix}");
        }
        assert_eq!(receiver("$this->repo->"), "");
    }
    #[test]
    fn stale_tree_starts_session_then_gate_suppresses_only_native() {
        assert!(trigger_session("$", None));
        assert!(trigger_session("$this->", None));
        assert!(!trigger_session("new ", Some(false)));
        assert!(trigger_session("new ", Some(true)));
        assert!(!trigger_session("route('na", Some(false)));
    }
    #[test]
    fn declaration_proximity_is_scope_aware_without_hiding_vendor() {
        let mut request = request("", Some(CursorContext::Type), None);
        request.current_namespace = "App\\Services".into();
        request.imports.insert("Clock".into(), "Vendor\\Clock".into());
        let mut imported = symbol("Clock", "class", None, false);
        imported.qualified = "Vendor\\Clock".into();
        imported.namespace = "Vendor".into();
        imported.path = "vendor/clock/Clock.php".into();
        let mut same = symbol("Service", "class", None, false);
        same.namespace = "App\\Services".into();
        same.qualified = "App\\Services\\Service".into();
        let mut project = symbol("Model", "class", None, false);
        project.namespace = "App\\Models".into();
        let mut vendor = symbol("Remote", "class", None, false);
        vendor.namespace = "Vendor".into();
        vendor.path = "vendor/remote/Remote.php".into();
        let rows = candidates(&request, vec![imported, same, project, vendor]);
        assert_eq!(rows.iter().map(proximity).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        assert!(rows.iter().all(|row| row.detail.as_deref().unwrap().contains(".php")));
    }

    #[test]
    fn parameter_type_query_does_not_crowd_popup_with_namespace_rows() {
        let type_request = request("function __construct(", Some(CursorContext::Type), None);
        assert!(!query_filters(&type_request).0.iter().any(|kind| kind == "namespace"));
        assert!(candidates(&type_request, vec![symbol("App", "namespace", None, false)]).is_empty());
        let import_request = request("use ", Some(CursorContext::Import), None);
        assert!(query_filters(&import_request).0.iter().any(|kind| kind == "namespace"));
        assert_eq!(candidates(&import_request, vec![symbol("App", "namespace", None, false)]).len(), 1);
    }
    #[test]
    fn constructor_type_item_inserts_short_name_and_disjoint_utf16_use_edit() {
        let source = "<?php\nnamespace App\\Http\\Controllers;\n\nclass C {\n    function __construct(InvoiceDis";
        let mut req = request(source, Some(CursorContext::Type), None);
        req.current_namespace = "App\\Http\\Controllers".into();
        req.source = Some(std::sync::Arc::from(source));
        req.import_context = Some(lapce_php::import::ImportContext::parse(source));
        let mut service = symbol("InvoiceDispatchService", "class", None, false);
        service.qualified = "Domain\\Services\\InvoiceDispatchService".into();
        service.namespace = "Domain\\Services".into();
        let rows = candidates(&req, vec![service]);
        assert_eq!(rows[0].insert_text.as_deref(), Some("InvoiceDispatchService"));
        let edits = rows[0].additional_text_edits.as_ref().unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].range.start, lsp_types::Position::new(2, 0));
        assert_eq!(edits[0].range.start, edits[0].range.end);
        assert_eq!(edits[0].new_text, "\nuse Domain\\Services\\InvoiceDispatchService;\n");
        assert_eq!(byte_position("<?php\n// 😀\n", "<?php\n// 😀".len()), Some(lsp_types::Position::new(1, 5)));
        assert_eq!(byte_position("é", 1), None);
    }
    #[test]
    fn constructor_import_collision_and_missing_source_remain_absolute() {
        for source in [None, Some("<?php\nnamespace App;\nuse Other\\InvoiceDispatchService;\nclass C {function __construct(InvoiceDis")] {
            let mut req = request("InvoiceDis", Some(CursorContext::Type), None);
            req.source = source.map(std::sync::Arc::from);
            req.import_context = source.map(lapce_php::import::ImportContext::parse);
            let mut service = symbol("InvoiceDispatchService", "class", None, false);
            service.qualified = "Domain\\Services\\InvoiceDispatchService".into();
            service.namespace = "Domain\\Services".into();
            let rows = candidates(&req, vec![service]);
            assert_eq!(rows[0].insert_text.as_deref(), Some("\\Domain\\Services\\InvoiceDispatchService"));
            assert!(rows[0].additional_text_edits.is_none());
        }
    }

}

#[cfg(test)]
mod phpdoc_member_tests {
    use super::*;
    fn doc(name: &str, kind: &str, is_static: bool) -> PhpIndexSymbol {
        let mut s = super::tests::symbol(name, kind, Some("App\\C"), is_static);
        s.attributes = vec!["phpdoc:member".into()];
        s
    }
    fn labels(
        context: CursorContext,
        symbols: Vec<PhpIndexSymbol>,
    ) -> Vec<(String, Option<String>)> {
        let request = Request {
            context: Some(context),
            owner: Some("App\\C".into()),
            ..Default::default()
        };
        let mut rows = candidates(&request, symbols)
            .into_iter()
            .map(|i| (i.label, i.detail))
            .collect::<Vec<_>>();
        rows.sort();
        rows
    }
    #[test]
    fn documented_members_are_labelled_and_real_members_win() {
        let rows = labels(
            CursorContext::InstanceMember,
            vec![
                doc("$id", "property", false),
                doc("label", "method", false),
                super::tests::symbol("label", "method", Some("App\\Base"), false),
            ],
        );
        assert_eq!(rows.len(), 2, "{rows:?}");
        let id = rows.iter().find(|r| r.0 == "id").unwrap();
        assert!(id.1.as_deref().unwrap().contains(" (documented) ("));
        let label = rows.iter().find(|r| r.0 == "label").unwrap();
        assert!(!label.1.as_deref().unwrap().contains("(documented)"));
    }
    #[test]
    fn method_names_fold_case_property_names_do_not() {
        let rows = labels(
            CursorContext::InstanceMember,
            vec![
                doc("Label", "method", false),
                super::tests::symbol("label", "method", Some("App\\Base"), false),
                doc("$Id", "property", false),
                super::tests::symbol("$id", "property", Some("App\\Base"), false),
            ],
        );
        let names = rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>();
        assert_eq!(names, vec!["Id", "id", "label"], "{rows:?}");
    }
    #[test]
    fn static_context_offers_only_documented_static_methods() {
        let rows = labels(
            CursorContext::StaticMember,
            vec![
                doc("$id", "property", false),
                doc("name", "method", false),
                doc("make", "method", true),
            ],
        );
        assert_eq!(
            rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            vec!["make"]
        );
    }
}

#[cfg(test)]
mod binding_tests {
    use super::*;
    fn binding() -> PhpIndexSymbol {
        PhpIndexSymbol {
            path: "P.php".into(),
            name: "Pay".into(),
            qualified: "App\\P::binding:App\\Pay".into(),
            kind: "binding".into(),
            namespace: "App".into(),
            container: Some("App\\P".into()),
            visibility: None,
            is_static: false,
            alias: None,
            target: Some("App\\Stripe".into()),
            attributes: vec!["laravel:binding:bind".into()],
            byte: 0,
            end: 1,
            line: 0,
            column: 0,
        }
    }
    fn listener() -> PhpIndexSymbol {
        let mut s = binding();
        s.kind = "listener".into();
        s.qualified = "App\\P::listener:App\\Pay=>App\\Mail".into();
        s.attributes = vec!["laravel:listener:facade".into()];
        s
    }
    #[test]
    fn index_only_kinds_never_appear_in_any_completion_context() {
        for context in [
            Some(CursorContext::InstanceMember),
            Some(CursorContext::StaticMember),
            Some(CursorContext::New),
            Some(CursorContext::Type),
            None,
        ] {
            let mut req = request("Pa", context.clone(), Some("App\\P".into()));
            req.owner = Some("App\\P".into());
            assert!(
                candidates(&req, vec![binding(), listener()]).is_empty(),
                "{context:?}"
            );
            assert!(!query_filters(&req).0.iter().any(|k| k == "binding" || k == "listener"));
        }
    }
}
