//! PHPDoc tag parsing for local type inference. Pure text work: no parser, no
//! project I/O, no UI. The caller passes the text of one `/** ... */` comment.
//!
//! Handled: `@param`, `@var` and `@return`, plus their `@psalm-` and
//! `@phpstan-` forms, which win over the plain tag when both are present. A type
//! is read whole even when it holds spaces inside brackets
//! (`array<int, string> $items`). Parameter names may carry `&` or `...`.
//!
//! Class docblocks: [`class_members`] reads `@property`, `@property-read`,
//! `@property-write` and `@method` into [`DocMember`] values.
//!
//! A documented type only becomes an owner for member lookup through
//! [`single_class`]: one class, optionally nullable or `|false`, with generic
//! arguments dropped (`Collection<int, User>` owns `Collection`). Unions of
//! several classes, intersections, arrays, shapes and pseudo-generics such as
//! `array<...>` and `list<...>` stay unknown.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagKind {
    Param,
    Var,
    Return,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub kind: TagKind,
    /// Raw type text, for example `?Foo`, `Foo|null` or `array<int, string>`.
    pub ty: String,
    /// Variable name including the leading `$`, when the tag names one.
    pub name: Option<String>,
    /// The tag was written as `@psalm-...` or `@phpstan-...`.
    pub precise: bool,
}

/// One comment line without its `/**`, `*/` and leading `*` decoration.
fn clean_line(line: &str) -> &str {
    let mut line = line.trim();
    line = line
        .strip_prefix("/**")
        .or_else(|| line.strip_prefix("/*"))
        .unwrap_or(line)
        .trim_start();
    line = line.strip_suffix("*/").unwrap_or(line).trim_end();
    line = line.strip_prefix('*').unwrap_or(line);
    line.trim()
}

/// Split `rest` into its leading type and what follows. Brackets nest, so a
/// space inside `<...>`, `(...)`, `{...}` or `[...]` does not end the type.
/// `None` when the brackets do not balance or no type is present.
fn split_type(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }
    let mut depth = 0usize;
    for (i, c) in rest.char_indices() {
        match c {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth = depth.checked_sub(1)?,
            c if c.is_whitespace() && depth == 0 => {
                return Some((&rest[..i], &rest[i..]));
            }
            _ => {}
        }
    }
    (depth == 0).then_some((rest, ""))
}

fn variable_name(word: &str) -> Option<String> {
    let word = word.trim_start_matches('&').trim_start_matches("...");
    let body = word.strip_prefix('$')?;
    (!body.is_empty() && body.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .then(|| word.to_owned())
}

/// Every `@param`, `@var` and `@return` tag in `comment`, in source order.
/// A tag whose type cannot be read (unbalanced brackets, no type) is skipped.
pub fn parse_tags(comment: &str) -> Vec<Tag> {
    let mut tags = Vec::new();
    for line in comment.lines() {
        let Some(line) = clean_line(line).strip_prefix('@') else {
            continue;
        };
        let Some(split) = line.find(char::is_whitespace) else {
            continue;
        };
        let (word, rest) = line.split_at(split);
        let (kind, precise) = match word {
            "param" => (TagKind::Param, false),
            "var" => (TagKind::Var, false),
            "return" => (TagKind::Return, false),
            "psalm-param" | "phpstan-param" => (TagKind::Param, true),
            "psalm-var" | "phpstan-var" => (TagKind::Var, true),
            "psalm-return" | "phpstan-return" => (TagKind::Return, true),
            _ => continue,
        };
        let Some((ty, rest)) = split_type(rest) else {
            continue;
        };
        let name = rest.split_whitespace().next().and_then(variable_name);
        tags.push(Tag {
            kind,
            ty: ty.to_owned(),
            name,
            precise,
        });
    }
    tags
}

/// The `@psalm-`/`@phpstan-` tag that satisfies `wanted`, else the plain one.
fn pick(tags: &[Tag], wanted: impl Fn(&Tag) -> bool) -> Option<&Tag> {
    tags.iter()
        .find(|&t| t.precise && wanted(t))
        .or_else(|| tags.iter().find(|&t| !t.precise && wanted(t)))
}

/// Raw documented type of parameter `name` (with its `$`).
pub fn param_type(comment: &str, name: &str) -> Option<String> {
    let tags = parse_tags(comment);
    pick(&tags, |t| {
        t.kind == TagKind::Param && t.name.as_deref() == Some(name)
    })
    .map(|t| t.ty.clone())
}

/// Raw documented return type.
pub fn return_type(comment: &str) -> Option<String> {
    let tags = parse_tags(comment);
    pick(&tags, |t| t.kind == TagKind::Return).map(|t| t.ty.clone())
}

/// Raw documented type for an assignment to `name` (with its `$`). A `@var`
/// that names another variable never applies; one that names no variable
/// (`/** @var Foo */ $x = ...`) applies to the statement that follows it.
pub fn var_type(comment: &str, name: &str) -> Option<String> {
    let tags = parse_tags(comment);
    pick(&tags, |t| {
        t.kind == TagKind::Var && t.name.as_deref().is_none_or(|n| n == name)
    })
    .map(|t| t.ty.clone())
}

/// Split at top-level `|` only, so `Map<string, A|B>|null` is two parts.
/// `None` when the brackets do not balance.
fn split_union(raw: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, c) in raw.char_indices() {
        match c {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth = depth.checked_sub(1)?,
            '|' if depth == 0 => {
                parts.push(raw[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    parts.push(raw[start..].trim());
    Some(parts)
}

/// Generic heads that are not classes: `array<int, Foo>` is an array.
const PSEUDO_GENERICS: &[&str] = &["array", "list", "iterable", "int"];

/// The class name of one union member: `Foo`, `\A\Foo` or `Foo<...>` where the
/// `<...>` group is the whole rest of the part (`Foo<int>[]` is an array).
fn class_name(part: &str) -> Option<&str> {
    let (head, args) = match part.find('<') {
        Some(i) => (&part[..i], Some(&part[i..])),
        None => (part, None),
    };
    if head.is_empty()
        || !head
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '\\'))
    {
        return None;
    }
    if let Some(args) = args {
        let lower = head.trim_start_matches('\\').to_ascii_lowercase();
        if PSEUDO_GENERICS.contains(&lower.as_str()) {
            return None;
        }
        // The first `<` must close exactly at the end of the part.
        let mut depth = 0usize;
        for (i, c) in args.char_indices() {
            match c {
                '<' => depth += 1,
                '>' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 && i + 1 != args.len() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        if depth != 0 {
            return None;
        }
    }
    Some(head)
}

/// The one class a documented type names, or `None`. Accepts `Foo`, `\A\Foo`,
/// `?Foo`, `Foo|null`, `null|Foo`, `Foo|false`, `Foo|null|false` and a class with
/// generic arguments (`Collection<int, Foo>` owns `Collection`). Everything
/// else is unknown on purpose: several other alternatives (`Foo|Bar`),
/// intersections, arrays (`Foo[]`, `array<int, Foo>`, `list<Foo>`), shapes,
/// parenthesised types and a bare `null` or `false`.
pub fn single_class(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let raw = raw.strip_prefix('?').unwrap_or(raw);
    let mut classes = split_union(raw)?.into_iter().filter(|part| {
        !part.eq_ignore_ascii_case("null") && !part.eq_ignore_ascii_case("false")
    });
    let part = classes.next()?;
    if classes.next().is_some() {
        return None;
    }
    class_name(part).map(str::to_owned)
}

/// What a class-level `@property` or `@method` tag declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind {
    Property,
    Method,
}

/// A member declared in a class docblock by `@property[-read|-write]` or
/// `@method`. These are documented, never real: a consumer must let real
/// members win a name clash and tag these as documented.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocMember {
    pub kind: MemberKind,
    /// Member name without `$` (properties) or parameter list (methods).
    pub name: String,
    /// Raw type text: the property type or the method return type.
    pub ty: Option<String>,
    /// `@method static ...`. Always false for properties.
    pub is_static: bool,
    /// `@property` and `@property-read` can be read.
    pub readable: bool,
    /// `@property` and `@property-write` can be written.
    pub writable: bool,
    /// Written as `@psalm-...` or `@phpstan-...`.
    pub precise: bool,
}

impl DocMember {
    /// The member's type as a member-lookup owner, by [`single_class`].
    /// `self` and `static` come back as written; the caller resolves them.
    pub fn owner(&self) -> Option<String> {
        self.ty.as_deref().and_then(single_class)
    }

    /// Whether to offer this member. `->` access offers every documented
    /// member. `::` access offers only methods tagged `static`.
    pub fn offered_for(&self, static_access: bool) -> bool {
        !static_access || (self.kind == MemberKind::Method && self.is_static)
    }
}

fn member_name(word: &str) -> Option<&str> {
    let mut chars = word.chars();
    let first = chars.next()?;
    ((first.is_alphabetic() || first == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_'))
    .then_some(word)
}

/// `@property[-read|-write] [Type] $name [description]`.
fn property_member(
    rest: &str,
    readable: bool,
    writable: bool,
    precise: bool,
) -> Option<DocMember> {
    let (first, after) = split_type(rest)?;
    let (ty, name) = if first.starts_with('$') {
        (None, first)
    } else {
        (Some(first), after.split_whitespace().next()?)
    };
    let name = name.strip_prefix('$').and_then(member_name)?;
    Some(DocMember {
        kind: MemberKind::Property,
        name: name.to_owned(),
        ty: ty.map(str::to_owned),
        is_static: false,
        readable,
        writable,
        precise,
    })
}

/// `@method [static] [ReturnType] name(params) [description]`. A leading type
/// that itself holds parentheses (`Closure(int): void`) is not read: the
/// member is skipped rather than guessed.
fn method_member(rest: &str, precise: bool) -> Option<DocMember> {
    let mut rest = rest.trim_start();
    let mut is_static = false;
    if let Some(after) = rest.strip_prefix("static") {
        if after.starts_with(char::is_whitespace) {
            is_static = true;
            rest = after.trim_start();
        }
    }
    let (first, after) = split_type(rest)?;
    let (ty, name) = match first.find('(') {
        Some(paren) => {
            // `name(params)` with no return type.
            if !first.ends_with(')') {
                return None;
            }
            (None, &first[..paren])
        }
        None => {
            let after = after.trim_start();
            let paren = after.find('(')?;
            (Some(first), after[..paren].trim_end())
        }
    };
    let name = member_name(name)?;
    Some(DocMember {
        kind: MemberKind::Method,
        name: name.to_owned(),
        ty: ty.map(str::to_owned),
        is_static,
        readable: false,
        writable: false,
        precise,
    })
}

/// Every `@property` and `@method` member in a class docblock, in source
/// order. A `@psalm-`/`@phpstan-` tag replaces the plain one of the same kind
/// and name; otherwise the first tag wins. Tags that cannot be read are skipped.
pub fn class_members(comment: &str) -> Vec<DocMember> {
    let mut members: Vec<DocMember> = Vec::new();
    for line in comment.lines() {
        let Some(line) = clean_line(line).strip_prefix('@') else {
            continue;
        };
        let Some(split) = line.find(char::is_whitespace) else {
            continue;
        };
        let (word, rest) = line.split_at(split);
        let (word, precise) = match word
            .strip_prefix("psalm-")
            .or_else(|| word.strip_prefix("phpstan-"))
        {
            Some(plain) => (plain, true),
            None => (word, false),
        };
        let member = match word {
            "property" => property_member(rest, true, true, precise),
            "property-read" => property_member(rest, true, false, precise),
            "property-write" => property_member(rest, false, true, precise),
            "method" => method_member(rest, precise),
            _ => None,
        };
        let Some(member) = member else { continue };
        match members
            .iter_mut()
            .find(|m| m.kind == member.kind && m.name == member.name)
        {
            Some(old) if member.precise && !old.precise => *old = member,
            Some(_) => {}
            None => members.push(member),
        }
    }
    members
}

#[cfg(test)]
mod member_tests {
    use super::*;

    fn m(kind: MemberKind, name: &str, ty: Option<&str>) -> DocMember {
        DocMember {
            kind,
            name: name.into(),
            ty: ty.map(Into::into),
            is_static: false,
            readable: kind == MemberKind::Property,
            writable: kind == MemberKind::Property,
            precise: false,
        }
    }

    #[test]
    fn properties_read_write_and_untyped() {
        let doc = "/**\n * @property int $id\n * @property-read ?User $owner Who owns it\n * @property-write Collection<int, Tag> $tags\n * @property $loose\n * @property bad\n */";
        let got = class_members(doc);
        assert_eq!(got.len(), 4);
        assert_eq!(got[0], m(MemberKind::Property, "id", Some("int")));
        assert_eq!(got[1].name, "owner");
        assert!(got[1].readable && !got[1].writable);
        assert_eq!(got[1].owner().as_deref(), Some("User"));
        assert!(!got[2].readable && got[2].writable);
        assert_eq!(got[2].owner().as_deref(), Some("Collection"));
        assert_eq!(got[3], m(MemberKind::Property, "loose", None));
    }

    #[test]
    fn methods_static_untyped_and_unreadable() {
        let doc = "/**\n * @method static User create(array $attrs = [])\n * @method string getName()\n * @method touch()\n * @method static()\n * @method Closure(int): void hook()\n * @method Foo\n */";
        let got = class_members(doc);
        let names: Vec<_> = got.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["create", "getName", "touch", "static"]);
        assert!(got[0].is_static);
        assert_eq!(got[0].ty.as_deref(), Some("User"));
        assert!(!got[1].is_static);
        assert_eq!(got[1].owner().as_deref(), Some("string"));
        assert_eq!(got[2].ty, None);
        assert!(!got[3].is_static && got[3].ty.is_none());
    }

    #[test]
    fn precise_tag_wins_and_first_plain_wins() {
        let doc = "/**\n * @property int $a\n * @property string $a\n * @phpstan-property positive-int $a\n * @method Foo run()\n * @method Bar run()\n */";
        let got = class_members(doc);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].ty.as_deref(), Some("positive-int"));
        assert!(got[0].precise);
        assert_eq!(got[1].ty.as_deref(), Some("Foo"));
    }

    #[test]
    fn property_and_method_of_one_name_coexist() {
        let got = class_members("/** @property int $x\n * @method int x() */");
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn offered_for_follows_static_access_policy() {
        let got = class_members("/**\n * @property int $p\n * @method static A s()\n * @method B i()\n */");
        let offered = |static_access| -> Vec<&str> {
            got.iter()
                .filter(|x| x.offered_for(static_access))
                .map(|x| x.name.as_str())
                .collect()
        };
        assert_eq!(offered(false), ["p", "s", "i"]);
        assert_eq!(offered(true), ["s"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_tags_from_block_and_single_line_comments() {
        let block = "/**\n * Does a thing.\n * @param Account $account the account\n * @return Receipt\n */";
        assert_eq!(param_type(block, "$account").as_deref(), Some("Account"));
        assert_eq!(return_type(block).as_deref(), Some("Receipt"));
        assert_eq!(var_type("/** @var Team $team */", "$team").as_deref(), Some("Team"));
        assert_eq!(return_type("/** @return Result */").as_deref(), Some("Result"));
    }

    #[test]
    fn var_without_a_name_applies_but_another_name_does_not() {
        assert_eq!(var_type("/** @var Team */", "$t").as_deref(), Some("Team"));
        assert_eq!(var_type("/** @var Team $other */", "$t"), None);
    }

    #[test]
    fn spaces_inside_brackets_do_not_end_the_type() {
        let doc = "/**\n * @param array<int, string> $items\n * @param Foo $foo\n */";
        assert_eq!(param_type(doc, "$items").as_deref(), Some("array<int, string>"));
        assert_eq!(param_type(doc, "$foo").as_deref(), Some("Foo"));
    }

    #[test]
    fn unbalanced_brackets_skip_only_that_tag() {
        let doc = "/**\n * @param array<int, $broken\n * @param Foo $foo\n */";
        assert_eq!(param_type(doc, "$broken"), None);
        assert_eq!(param_type(doc, "$foo").as_deref(), Some("Foo"));
    }

    #[test]
    fn by_reference_and_variadic_names_are_matched_without_the_marker_noise() {
        let doc = "/**\n * @param Foo &$ref\n * @param Bar ...$rest\n */";
        assert_eq!(param_type(doc, "$ref").as_deref(), Some("Foo"));
        assert_eq!(param_type(doc, "$rest").as_deref(), Some("Bar"));
    }

    #[test]
    fn precise_tags_win_over_plain_ones() {
        let doc = "/**\n * @param Foo $a\n * @phpstan-param Bar $a\n * @return Plain\n * @psalm-return Precise\n */";
        assert_eq!(param_type(doc, "$a").as_deref(), Some("Bar"));
        assert_eq!(return_type(doc).as_deref(), Some("Precise"));
    }

    #[test]
    fn other_tags_and_prose_are_ignored() {
        let doc = "/**\n * @param-out Foo $a\n * @throws Boom\n * @return\n * Mentions @param Foo $x inside prose.\n */";
        assert_eq!(param_type(doc, "$a"), None);
        assert_eq!(param_type(doc, "$x"), None);
        assert_eq!(return_type(doc), None);
    }

    #[test]
    fn single_class_accepts_one_class_with_null_false_and_generics() {
        for (raw, want) in [
            ("Foo", Some("Foo")),
            ("\\App\\Foo", Some("\\App\\Foo")),
            ("?Foo", Some("Foo")),
            ("Foo|null", Some("Foo")),
            ("null|Foo", Some("Foo")),
            ("NULL|Foo", Some("Foo")),
            ("Foo|false", Some("Foo")),
            ("false|Foo", Some("Foo")),
            ("Foo|null|false", Some("Foo")),
            ("Collection<int, Foo>", Some("Collection")),
            ("\\Illuminate\\Support\\Collection<int, User>|null", Some("\\Illuminate\\Support\\Collection")),
            ("Map<string, A|B>", Some("Map")),
            ("Map<string, A|B>|false", Some("Map")),
            ("Foo<Bar<int>>", Some("Foo")),
        ] {
            assert_eq!(single_class(raw).as_deref(), want, "{raw}");
        }
    }

    #[test]
    fn single_class_refuses_what_it_cannot_own() {
        for raw in [
            "Foo|Bar",
            "Foo&Bar",
            "Foo[]",
            "Foo<int>[]",
            "Foo<A><B>",
            "Foo<int",
            "Foo|Bar<int>",
            "array<int, Foo>",
            "\\array<int, Foo>",
            "list<Foo>",
            "iterable<Foo>",
            "int<0, 5>",
            "class-string<Foo>",
            "array{a: int}",
            "false",
            "false|null",
            "(Foo|null)",
            "null",
            "",
            "?",
        ] {
            assert_eq!(single_class(raw), None, "{raw}");
        }
    }
}
