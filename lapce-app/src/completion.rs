use std::{borrow::Cow, path::PathBuf, str::FromStr, sync::Arc};

use floem::{
    peniko::kurbo::Rect,
    reactive::{ReadSignal, RwSignal, Scope, SignalGet, SignalUpdate, SignalWith},
    views::editor::{id::EditorId, text::Document},
};
use lapce_core::{
    buffer::rope_text::RopeText, movement::Movement, rope_text_pos::RopeTextPosition,
};
use lapce_rpc::{plugin::PluginId, proxy::ProxyRpcHandler};
use lsp_types::{
    CompletionItem, CompletionResponse, CompletionTextEdit, InsertTextFormat,
    Position,
};
use lapce_php::import::ImportContext;
use nucleo::Utf32Str;

use crate::{
    completion_rank::{
        Rank, compare, dedupe_across_sources, has_prefix_ignore_case,
        php_magic_candidate,
    },
    completion_sources::{CompletionSource, MIN_WORD_INPUT},
    config::LapceConfig,
    editor::EditorData,
    snippet::Snippet,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CompletionStatus {
    Inactive,
    Started,
    Done,
}

#[derive(Clone, PartialEq)]
pub struct ScoredCompletionItem {
    pub item: CompletionItem,
    pub plugin_id: PluginId,
    pub source: CompletionSource,
    pub score: u32,
    pub label_score: u32,
    pub indices: Vec<usize>,
    /// Offer even when nothing has been typed yet (component tag names
    /// right after `<x-` / `<livewire:`). Everything else waits for input.
    pub show_on_empty: bool,
}

/// Where the buffer stood when a completion session started. Server items are
/// kept across keystrokes, so their `additionalTextEdits` (positions in the
/// buffer at request time) are applied only when the text above the cursor's
/// line is unchanged and every edit ends before that line. Typing at or after
/// the cursor keeps them valid; an edit above makes them wrong.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RevSnapshot {
    pub rev: u64,
    /// Offset of the start of the cursor's line at session start.
    pub line_start: usize,
    /// Hash of the text before `line_start`.
    pub prefix_hash: u64,
}

pub fn hash_text(text: &str) -> u64 {
    hash_chunks(std::iter::once(text), text.len())
}

/// Hash of `len` bytes delivered as chunks. The length is part of the hash and
/// the bytes are streamed, so rope chunk boundaries do not change the result
/// and no String is built.
pub fn hash_chunks<'a>(chunks: impl Iterator<Item = &'a str>, len: usize) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write_usize(len);
    for chunk in chunks {
        hasher.write(chunk.as_bytes());
    }
    hasher.finish()
}

fn prefix_hash_of(buffer: &lapce_core::buffer::Buffer, line_start: usize) -> u64 {
    hash_chunks(buffer.text().iter_chunks(0..line_start), line_start)
}

impl RevSnapshot {
    pub fn capture(
        buffer: &lapce_core::buffer::Buffer,
        cursor: usize,
    ) -> Self {
        let offset = cursor.min(buffer.len());
        let line_start = buffer.offset_of_line(buffer.line_of_offset(offset));
        Self {
            rev: buffer.rev(),
            line_start,
            prefix_hash: prefix_hash_of(buffer, line_start),
        }
    }

    /// Whether `additionalTextEdits` ending at `edit_ends` (offsets in the
    /// current buffer) still apply to the text they were computed for.
    pub fn edits_still_valid(
        &self,
        buffer: &lapce_core::buffer::Buffer,
        edit_ends: &[usize],
    ) -> bool {
        if buffer.rev() == self.rev {
            return true;
        }
        // The old line start must still be a line start of the current text
        // before the prefix is sliced (never slice inside a character).
        if self.line_start > buffer.len()
            || buffer.offset_of_line(buffer.line_of_offset(self.line_start))
                != self.line_start
        {
            return false;
        }
        let current = prefix_hash_of(buffer, self.line_start);
        self.evaluate(self.rev.wrapping_add(1), Some(current), edit_ends)
    }

    /// Pure decision: `current_hash` is the hash of the current text before
    /// `line_start`, or None when that text could not be compared.
    pub fn evaluate(
        &self,
        current_rev: u64,
        current_hash: Option<u64>,
        edit_ends: &[usize],
    ) -> bool {
        if current_rev == self.rev {
            return true;
        }
        current_hash == Some(self.prefix_hash)
            && edit_ends.iter().all(|end| *end <= self.line_start)
    }
}

/// Whether one accept of a completion item may apply its edits now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AcceptGate {
    /// Apply the item.
    Apply,
    /// The text above the cursor line changed since the session snapshot,
    /// so positions computed at request time no longer apply: refuse the
    /// accept and ask the server again (`update_completion(true)`).
    RefuseReRequest,
}

/// The stale-edit gate shared by the accept path and the resolve callback
/// in `Editor::select_completion`. Native items carry their own strict
/// revision check (`native_php_revision`, enforced at apply); projected
/// (Blade) sessions have the source guard. Every other source's
/// `additionalTextEdits` are positions in the buffer at request time and
/// are checked against the session snapshot.
pub fn accept_gate(
    source: CompletionSource,
    has_source_guard: bool,
    is_projection: bool,
    snapshot: Option<RevSnapshot>,
    buffer: &lapce_core::buffer::Buffer,
    edit_ends: &[usize],
) -> AcceptGate {
    if source == CompletionSource::Native || has_source_guard || is_projection {
        return AcceptGate::Apply;
    }
    match snapshot {
        Some(snapshot) if !edit_ends.is_empty() => {
            if snapshot.edits_still_valid(buffer, edit_ends) {
                AcceptGate::Apply
            } else {
                AcceptGate::RefuseReRequest
            }
        }
        _ => AcceptGate::Apply,
    }
}

/// A `use` line from a server's additionalTextEdits.
enum UseEdit {
    /// `use Fqcn;` or `use Fqcn as Alias;` -> (fqcn, alias).
    ClassImport(String, String),
    /// `use function` / `use const`: not a class import; the check skips it.
    NotClass,
    /// Looks like a use line but not a simple class import (grouped, ...).
    Malformed,
}

fn parse_use_edit(new_text: &str) -> Option<UseEdit> {
    let t = new_text.trim();
    let head = t.get(..3)?;
    if !head.eq_ignore_ascii_case("use") {
        return None;
    }
    if !t[3..].chars().next().is_some_and(|c| c.is_whitespace()) {
        return None;
    }
    let body = t[3..].trim().strip_suffix(';')?.trim();
    if body.contains('{') || body.contains(',') {
        return Some(UseEdit::Malformed);
    }
    let lower = body.to_ascii_lowercase();
    if lower.starts_with("function ") || lower.starts_with("const ") {
        return Some(UseEdit::NotClass);
    }
    let tokens: Vec<&str> = body.split_whitespace().collect();
    match tokens.as_slice() {
        [full] => {
            let fq = full.trim_start_matches('\\');
            let short = fq.rsplit('\\').next().unwrap_or(fq);
            if fq.is_empty() || short.is_empty() {
                return Some(UseEdit::Malformed);
            }
            Some(UseEdit::ClassImport(fq.to_owned(), short.to_owned()))
        }
        [full, kw, alias] if kw.eq_ignore_ascii_case("as") && !alias.is_empty() => {
            let fq = full.trim_start_matches('\\');
            if fq.is_empty() {
                return Some(UseEdit::Malformed);
            }
            Some(UseEdit::ClassImport(fq.to_owned(), (*alias).to_owned()))
        }
        _ => Some(UseEdit::Malformed),
    }
}

/// Split a rendered completion insert into the class-name token and the
/// snippet/text tail: `Str()$0` -> (`Str`, `()$0`).
fn split_leading_name(insert: &str) -> (&str, &str) {
    let end = insert
        .char_indices()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '_' || *c == '\\')
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    insert.split_at(end)
}

fn escape_snippet(name: &str, snippet: bool) -> String {
    if snippet {
        name.replace('\\', "\\\\")
    } else {
        name.to_owned()
    }
}

/// What an accepted server class row must change so the inserted name
/// resolves to the row's class in the CURRENT buffer.
#[derive(Debug)]
pub struct ClassImportFix {
    /// Replacement rendered insert (insert_text / text_edit.new_text); None
    /// keeps the row's text.
    pub insert: Option<String>,
    /// Drop the row's class-import additional edit.
    pub drop_edit: bool,
    /// Why, for the apply log.
    pub reason: &'static str,
}

/// Apply-time post-condition for a server class row: the inserted name must
/// resolve to the row's class in the CURRENT buffer. PHPantom computes its
/// import edit on its own document snapshot, which lags the editor by a few
/// milliseconds (probed on 1.0.0: a completion requested in the same
/// millisecond as the didChange gets the pre-import document), and its
/// resolve can return the row bare. A stale plain `use` then collides with
/// an existing alias, and a missing edit binds the inserted short name to
/// the WRONG class with no error. The session gate cannot catch either: it
/// compares the editor's revision, not the server's document version. Any
/// doubt rewrites the insert to the absolute `\Fqcn` and drops the import
/// edit, which always compiles. Returns None when the row applies as is.
pub fn class_import_fix(
    source: &str,
    insert: &str,
    edit_new_text: Option<&str>,
    fqcn_hint: Option<&str>,
    snippet: bool,
) -> Option<ClassImportFix> {
    let parsed = edit_new_text.map(parse_use_edit);
    if let Some(Some(UseEdit::NotClass)) = &parsed {
        return None;
    }
    let edit = parsed.flatten();
    let hint = fqcn_hint
        .map(|h| h.trim().trim_start_matches('\\').to_owned())
        .filter(|h| !h.is_empty());
    let fqcn = match (&hint, &edit) {
        (Some(h), _) => Some(h.clone()),
        (None, Some(UseEdit::ClassImport(fq, _))) => Some(fq.clone()),
        _ => None,
    }?;
    // Doubt: the edit's class disagrees with the row's identity.
    if let (Some(_), Some(UseEdit::ClassImport(efq, _))) = (&hint, &edit) {
        if !efq.eq_ignore_ascii_case(&fqcn) {
            return Some(absolute_fix(&fqcn, insert, true, snippet, "server import edit disagrees with the row's class"));
        }
    }
    let ctx = ImportContext::parse(source);
    let (name, tail) = split_leading_name(insert);
    let edit_is_class = matches!(edit, Some(UseEdit::ClassImport(..)) | Some(UseEdit::Malformed));
    if ctx.is_ambiguous() {
        return Some(absolute_fix(&fqcn, insert, edit_is_class, snippet, "file header is not safely parseable"));
    }
    // (a) The class is already imported, under any alias: drop a redundant
    // server edit and use the bound name.
    if let Some(bound) = ctx.bound_alias(&fqcn) {
        if name.eq_ignore_ascii_case(bound) {
            return edit_is_class.then(|| ClassImportFix {
                insert: None,
                drop_edit: true,
                reason: "class already imported; dropped a redundant server use edit",
            });
        }
        return Some(ClassImportFix {
            insert: Some(escape_snippet(bound, snippet) + tail),
            drop_edit: edit_is_class,
            reason: "class already imported under another name; using the bound alias",
        });
    }
    match &edit {
        Some(UseEdit::ClassImport(efq, alias)) => {
            // (b) The alias the edit would bind is taken by another class.
            if ctx.name_taken(alias) {
                return Some(absolute_fix(&fqcn, insert, true, snippet, "import alias already bound to a different class"));
            }
            // (c)/(d): resolve the inserted name with the edit applied.
            let ok = ctx
                .resolve(name, Some((efq.as_str(), alias.as_str())))
                .is_some_and(|r| r.eq_ignore_ascii_case(&fqcn));
            if ok {
                None
            } else {
                Some(absolute_fix(&fqcn, insert, true, snippet, "server insert does not resolve to the row's class"))
            }
        }
        Some(UseEdit::Malformed) => {
            if hint.is_some() {
                Some(absolute_fix(&fqcn, insert, true, snippet, "server use edit is not a simple class import"))
            } else {
                None
            }
        }
        Some(UseEdit::NotClass) => None,
        None => {
            // Edit-less row (resolve dropped the edit, or none was sent):
            // the bare name must still resolve to the row's class.
            let ok = ctx
                .resolve(name, None)
                .is_some_and(|r| r.eq_ignore_ascii_case(&fqcn));
            if ok {
                None
            } else {
                Some(absolute_fix(&fqcn, insert, false, snippet, "edit-less class row name resolves to another class"))
            }
        }
    }
}

fn absolute_fix(fqcn: &str, insert: &str, drop_edit: bool, snippet: bool, reason: &'static str) -> ClassImportFix {
    let (_, tail) = split_leading_name(insert);
    ClassImportFix {
        insert: Some(escape_snippet(&format!("\\{fqcn}"), snippet) + tail),
        drop_edit,
        reason,
    }
}

/// Whether the row is a class-like completion (the LSP kind, or
/// PHPantom's data.k marker for servers that do not set kinds).
fn is_class_row(item: &CompletionItem) -> bool {
    matches!(
        item.kind,
        Some(kind)
            if kind == lsp_types::CompletionItemKind::CLASS
                || kind == lsp_types::CompletionItemKind::INTERFACE
                || kind == lsp_types::CompletionItemKind::ENUM
    ) || item
        .data
        .as_ref()
        .and_then(|data| data.get("k"))
        .and_then(serde_json::Value::as_str)
        == Some("class")
}

/// Item-level form of the apply-time class-row guard, run against the
/// CURRENT buffer text (see class_import_fix for the failure modes).
/// Returns the row unchanged when it applies as sent; otherwise the import
/// edit is removed and/or the insert rewritten to the absolute `\Fqcn`
/// (snippet tail kept), and the fix is logged at info level.
///
/// Skips: non-LSP sources, projected (Blade) sessions - their edits are
/// mapped in source coordinates by the projection path, which owns their
/// freshness; the race and the resolve bug are UNGUARDED there (recorded
/// limitation) - and rows that are not class-likes. The rewrite lands
/// where the client reads it: text_edit (both the Edit and the
/// InsertAndReplace variant) takes precedence over insert_text at apply
/// time, so with a text_edit present the new_text is rewritten and
/// insert_text is left alone.
pub fn guard_class_item(
    item: &CompletionItem,
    source: CompletionSource,
    projected: bool,
    buffer: &str,
) -> CompletionItem {
    let mut item = item.clone();
    if projected || source != CompletionSource::Lsp {
        return item;
    }
    if !is_class_row(&item) {
        return item;
    }
    let edit_index = item.additional_text_edits.as_ref().and_then(|edits| {
        edits.iter().position(|edit| {
            let t = edit.new_text.trim_start();
            t.get(..3).is_some_and(|h| h.eq_ignore_ascii_case("use"))
                && t[3..].chars().next().is_some_and(|c| c.is_whitespace())
        })
    });
    let edit_text = edit_index.and_then(|i| {
        item.additional_text_edits
            .as_ref()
            .map(|edits| edits[i].new_text.clone())
    });
    let fqcn_hint = item
        .data
        .as_ref()
        .and_then(|data| data.get("m"))
        .and_then(serde_json::Value::as_str);
    if edit_text.is_none() && fqcn_hint.is_none() {
        return item;
    }
    let snippet = item.insert_text_format == Some(InsertTextFormat::SNIPPET);
    // What the client will insert: text_edit wins over insert_text (LSP).
    let rendered = match &item.text_edit {
        Some(CompletionTextEdit::Edit(edit)) => edit.new_text.clone(),
        Some(CompletionTextEdit::InsertAndReplace(edit)) => edit.new_text.clone(),
        None => item
            .insert_text
            .clone()
            .unwrap_or_else(|| item.label.clone()),
    };
    let Some(fix) =
        class_import_fix(buffer, &rendered, edit_text.as_deref(), fqcn_hint, snippet)
    else {
        return item;
    };
    tracing::info!(
        "completion class-row fix for `{}`: {} (import edit dropped: {})",
        item.label,
        fix.reason,
        fix.drop_edit
    );
    if fix.drop_edit {
        if let (Some(i), Some(edits)) =
            (edit_index, item.additional_text_edits.as_mut())
        {
            edits.remove(i);
            if edits.is_empty() {
                item.additional_text_edits = None;
            }
        }
    }
    if let Some(insert) = fix.insert {
        match item.text_edit.as_mut() {
            Some(CompletionTextEdit::Edit(edit)) => edit.new_text = insert,
            Some(CompletionTextEdit::InsertAndReplace(edit)) => {
                edit.new_text = insert
            }
            None => item.insert_text = Some(insert),
        }
    }
    item
}

/// completionItem/resolve semantics differ per server, so the merge is
/// scoped. For a PHPantom CLASS row (class-like kind or data.k, carrying
/// its data.m FQCN marker) resolve is NOT trusted for identity - probed
/// on the pinned 1.0.0: resolving the aliased Psy\Util\Str row returns
/// detail Illuminate\Support\Str with a bare insertText and
/// additionalTextEdits null (the resolve looks the row up by short name
/// against the current document). For every other row and server the OLD
/// behavior applies: resolve is the legitimate lazy source of
/// additionalTextEdits/textEdit/insertText (rust-analyzer,
/// typescript-language-server style), so the resolved item is adopted and
/// the listed edits are restored only when resolve returned none.
pub fn merge_resolved_item(
    listed: &CompletionItem,
    resolved: CompletionItem,
) -> CompletionItem {
    let phpantom_class_row = is_class_row(listed)
        && listed
            .data
            .as_ref()
            .and_then(|data| data.get("m"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|m| !m.trim().is_empty());
    if !phpantom_class_row {
        let mut resolved = resolved;
        let resolved_has = resolved
            .additional_text_edits
            .as_ref()
            .is_some_and(|edits| !edits.is_empty());
        if !resolved_has {
            if let Some(edits) = &listed.additional_text_edits {
                if !edits.is_empty() {
                    resolved.additional_text_edits = Some(edits.clone());
                }
            }
        }
        return resolved;
    }
    // PHPantom class row: identity (label, kind, data), the insert and
    // additionalTextEdits stay the listed row's. Detail and documentation
    // are display-only enrichment and BOTH are dropped when the resolved
    // detail names a different class - those docs describe the wrong
    // symbol.
    let mut merged = listed.clone();
    let detail_differs = match (&resolved.detail, &listed.detail) {
        (Some(r), Some(l)) => !r.eq_ignore_ascii_case(l),
        (Some(_), None) => true,
        _ => false,
    };
    if !detail_differs {
        if resolved.documentation.is_some() {
            merged.documentation = resolved.documentation;
        }
        if merged.detail.is_none() {
            merged.detail = resolved.detail;
        }
    }
    merged
}

#[derive(Clone)]
pub struct CompletionData {
    pub status: CompletionStatus,
    /// The current request id. This is used to discard old requests.
    pub request_id: usize,
    pub source_guard: Option<crate::rename::SourceRenameGuard>,
    /// Buffer state when this session started, for the stale-edit check.
    pub session_snapshot: Option<RevSnapshot>,
    /// An input id that is used for keeping track of whether the input has changed.
    pub input_id: usize,
    // TODO: A `PathBuf` has the issue that the proxy may not have the same format.
    // TODO(minor): It might be nice to not require a path. LSPs cannot operate on scratch buffers
    // as of now, but they might be allowed in the future.
    pub path: PathBuf,
    /// The offset that the completion is/was started at. Used for positioning the completion elem
    pub offset: usize,
    /// The active completion index in the list of filtered items
    pub active: RwSignal<usize>,
    /// The current input that the user has typed which is being sent for consideration by the LSP
    pub input: String,
    /// `(Input, CompletionItems)`
    pub input_items: im::HashMap<String, im::Vector<ScoredCompletionItem>>,
    /// Snippets and buffer words, gathered once when the session starts.
    pub local_items: im::Vector<ScoredCompletionItem>,
    pub native_items: im::Vector<ScoredCompletionItem>,
    pub project_items: im::Vector<ScoredCompletionItem>,
    pub project_only: bool,
    pub project_kind: Option<crate::project_completion::Kind>,
    pub project_scan: crate::completion_rank::ProjectScanState,
    pub project_generation: u64,
    pub project_wait_since: Option<std::time::Instant>,
    pub native_state: Option<String>,
    pub native_generation: u64,
    pub php_context: Option<lapce_php::CursorContext>,
    /// The filtered items that are being displayed to the user
    pub filtered_items: im::Vector<ScoredCompletionItem>,
    /// The size of the completion element.  
    /// This is used for positioning the element.  
    /// As well, it is needed for some movement commands like page up/down that need to know the
    /// height to compute how far to move.
    pub layout_rect: Rect,
    /// The editor id that was most recently used to trigger a completion.
    pub latest_editor_id: Option<EditorId>,
    /// Matcher for filtering the completion items
    matcher: RwSignal<nucleo::Matcher>,
    config: ReadSignal<Arc<LapceConfig>>,
}

impl CompletionData {
    pub fn new(cx: Scope, config: ReadSignal<Arc<LapceConfig>>) -> Self {
        let active = cx.create_rw_signal(0);
        Self {
            status: CompletionStatus::Inactive,
            request_id: 0,
            source_guard: None,
            session_snapshot: None,
            input_id: 0,
            path: PathBuf::new(),
            offset: 0,
            active,
            input: "".to_string(),
            input_items: im::HashMap::new(),
            local_items: im::Vector::new(),
            native_items: im::Vector::new(),
            project_items: im::Vector::new(),
            project_only: false,
            project_kind: None,
            project_scan: Default::default(),
            project_generation: 0,
            project_wait_since: None,
            native_state: None,
            native_generation: 0,
            php_context: None,
            filtered_items: im::Vector::new(),
            layout_rect: Rect::ZERO,
            matcher: cx
                .create_rw_signal(nucleo::Matcher::new(nucleo::Config::DEFAULT)),
            latest_editor_id: None,
            config,
        }
    }

    /// Handle the response to a completion request.
    pub fn receive(
        &mut self,
        request_id: usize,
        input: &str,
        resp: &CompletionResponse,
        plugin_id: PluginId,
    ) {
        // If we've been canceled or the request id is old, ignore the response.
        if self.status == CompletionStatus::Inactive || self.request_id != request_id
        {
            return;
        }

        if self
            .source_guard
            .as_ref()
            .is_some_and(|guard| !guard.current())
        {
            self.cancel();
            return;
        }

        let items = match resp {
            CompletionResponse::Array(items) => items,
            // TODO: Possibly handle the 'is_incomplete' field on List.
            CompletionResponse::List(list) => &list.items,
        };
        let items: im::Vector<ScoredCompletionItem> = items
            .iter()
            .map(|i| ScoredCompletionItem {
                item: i.to_owned(),
                plugin_id,
                source: CompletionSource::Lsp,
                score: 0,
                label_score: 0,
                indices: Vec::new(),
                show_on_empty: false,
            })
            .collect();
        self.input_items.insert(input.to_string(), items);
        self.filter_items();
    }

    /// Request for completion items wit the current request id.
    pub fn request(
        &mut self,
        editor_id: EditorId,
        proxy_rpc: &ProxyRpcHandler,
        path: PathBuf,
        input: String,
        position: Position,
    ) {
        self.latest_editor_id = Some(editor_id);
        self.input_items.insert(input.clone(), im::Vector::new());
        proxy_rpc.completion(self.request_id, path, input, position);
    }

    /// Close the completion, clearing all the data.
    pub fn cancel(&mut self) {
        if self.status == CompletionStatus::Inactive {
            return;
        }
        self.status = CompletionStatus::Inactive;
        self.source_guard = None;
        self.session_snapshot = None;
        self.input_id = 0;
        self.latest_editor_id = None;
        self.active.set(0);
        self.input.clear();
        self.input_items.clear();
        self.local_items.clear();
        self.native_items.clear();
        self.project_items.clear();
        self.project_only = false;
        self.project_kind = None;
        self.project_generation = self.project_generation.wrapping_add(1);
        self.project_wait_since = None;
        self.native_generation += 1;
        self.native_state = None;
        self.php_context = None;
        self.filtered_items.clear();
    }

    pub fn update_input(&mut self, input: String) {
        if self.status == CompletionStatus::Inactive {
            return;
        }
        self.input = input;
        // TODO: If the user types a letter that continues the current active item, we should
        // try keeping that item active. Possibly give this a setting.
        // ex: `p` has `print!` and `println!` has options. If you select the second, then type
        // `r` then it should stay on `println!` even as the overall filtering of the list changes.
        self.active.set(0);
        self.filter_items();
    }

    fn lsp_items(&self) -> im::Vector<ScoredCompletionItem> {
        self.input_items
            .get(&self.input)
            .cloned()
            .filter(|items| !items.is_empty())
            .unwrap_or_else(move || {
                self.input_items.get("").cloned().unwrap_or_default()
            })
    }

    /// LSP items plus the local sources. Local items are only offered once
    /// something has been typed, and buffer words need a little more. A label
    /// offered by several sources is kept only for the highest-priority one;
    /// Blade snippets always keep their label (see
    /// `dedupe_keeping_blade_snippets`).
    fn all_items(&self) -> im::Vector<ScoredCompletionItem> {
        if self.project_only {
            return self.project_items.clone();
        }
        let blade = keeps_blade_snippets(&self.path);
        let mut items = self.lsp_items();
        items.extend(self.native_items.clone());
        items.extend(self.project_items.clone());
        if self.input.is_empty() {
            let locals = empty_input_locals(&self.local_items);
            if locals.is_empty() {
                return dedupe_keeping_blade_snippets(
                    items.into_iter().collect(),
                    blade,
                )
                .into_iter()
                .collect();
            }
            let mut all: Vec<ScoredCompletionItem> = items.into_iter().collect();
            all.extend(locals);
            return dedupe_keeping_blade_snippets(all, blade)
                .into_iter()
                .collect();
        }
        let typed = self.input.chars().count();
        let mut all: Vec<ScoredCompletionItem> = items.into_iter().collect();
        all.extend(typed_input_locals(&self.local_items, typed));
        dedupe_keeping_blade_snippets(all, blade)
            .into_iter()
            .collect()
    }

    pub fn filter_items(&mut self) {
        self.input_id += 1;
        if self.input.is_empty() {
            let mut items = self.all_items();
            self.sort_php(&mut items);
            self.filtered_items = items;
            return;
        }

        // Filter the items by the fuzzy matching with the input text.
        let mut items: im::Vector<ScoredCompletionItem> = self
            .matcher
            .try_update(|matcher| {
                let pattern = nucleo::pattern::Pattern::parse(
                    self.input.trim_start_matches('\\'),
                    nucleo::pattern::CaseMatching::Ignore,
                    nucleo::pattern::Normalization::Smart,
                );
                self.all_items()
                    .iter()
                    .filter_map(|i| {
                        let filter_text =
                            i.item.filter_text.as_ref().unwrap_or(&i.item.label);
                        if !php_magic_candidate(
                            &self.input,
                            filter_text,
                            crate::project_completion::php_completion_path(
                                &self.path,
                            ),
                            i.source == CompletionSource::Lsp,
                        ) {
                            return None;
                        }
                        let shift = i
                            .item
                            .label
                            .match_indices(filter_text)
                            .next()
                            .map(|(shift, _)| shift)
                            .unwrap_or(0);
                        let mut indices = Vec::new();
                        let mut filter_text_buf = Vec::new();
                        let filter_text =
                            Utf32Str::new(filter_text, &mut filter_text_buf);
                        if let Some(score) =
                            pattern.indices(filter_text, matcher, &mut indices)
                        {
                            if shift > 0 {
                                for idx in indices.iter_mut() {
                                    *idx += shift as u32;
                                }
                            }
                            let mut item = i.clone();
                            let filter_text =
                                i.item.filter_text.as_ref().unwrap_or(&i.item.label);
                            let prefix = if has_prefix_ignore_case(
                                filter_text,
                                self.input.trim_start_matches('\\'),
                            ) {
                                64
                            } else {
                                0
                            };
                            let preselect =
                                if i.item.preselect == Some(true) { 8 } else { 0 };
                            item.score = score + prefix + preselect;
                            item.label_score = score;
                            item.indices =
                                indices.into_iter().map(|i| i as usize).collect();

                            let mut label_buf = Vec::new();
                            let label_text =
                                Utf32Str::new(&i.item.label, &mut label_buf);
                            if let Some(score) = pattern.score(label_text, matcher) {
                                item.label_score = score;
                            }
                            Some(item)
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap();
        // Source priority first (LSP, project, snippets, keywords, buffer
        // words), then match quality, `sortText` and label length.
        items.sort_by(|a, b| compare(&rank_of(a), &rank_of(b)));
        self.sort_php(&mut items);
        self.filtered_items = items;
    }

    pub fn set_project_context(
        &mut self,
        kind: Option<crate::project_completion::Kind>,
        tag_only: bool,
    ) {
        if self.project_kind != kind || self.project_only != tag_only {
            self.project_items.clear();
        }
        self.project_kind = kind;
        self.project_only = tag_only;
        self.filter_items();
    }

    pub fn receive_native(&mut self, request_id: usize, items: Vec<CompletionItem>) {
        if self.status == CompletionStatus::Inactive || self.request_id != request_id
        {
            return;
        }
        self.native_items = items
            .into_iter()
            .map(|item| ScoredCompletionItem {
                item,
                plugin_id: PluginId(0),
                source: CompletionSource::Native,
                score: 0,
                label_score: 0,
                indices: vec![],
                show_on_empty: true,
            })
            .collect();
        self.filter_items();
    }
    fn sort_php(&self, items: &mut im::Vector<ScoredCompletionItem>) {
        sort_php_items(&self.php_context, &self.input, items);
    }

    /// Move down in the list of items.
    pub fn next(&mut self) {
        let active = self.active.get_untracked();
        let new =
            Movement::Down.update_index(active, self.filtered_items.len(), 1, true);
        self.active.set(new);
    }

    /// Move up in the list of items.
    pub fn previous(&mut self) {
        let active = self.active.get_untracked();
        let new =
            Movement::Up.update_index(active, self.filtered_items.len(), 1, true);
        self.active.set(new);
    }

    /// The amount of items that can be displayed in the current layout.
    fn display_count(&self) -> usize {
        let config = self.config.get_untracked();
        ((self.layout_rect.size().height / (config.editor.line_height() * 2) as f64)
            .floor() as usize)
            .saturating_sub(1)
    }

    /// Move to the next page of items.
    pub fn next_page(&mut self) {
        let count = self.display_count();
        let active = self.active.get_untracked();
        let new = Movement::Down.update_index(
            active,
            self.filtered_items.len(),
            count,
            false,
        );
        self.active.set(new);
    }

    /// Move to the previous page of items.
    pub fn previous_page(&mut self) {
        let count = self.display_count();
        let active = self.active.get_untracked();
        let new = Movement::Up.update_index(
            active,
            self.filtered_items.len(),
            count,
            false,
        );
        self.active.set(new);
    }

    /// The currently selected/active item.
    pub fn current_item(&self) -> Option<&ScoredCompletionItem> {
        self.filtered_items.get(self.active.get_untracked())
    }

    /// Update the completion lens of the document with the active completion item.  
    pub fn update_document_completion(
        &self,
        editor_data: &EditorData,
        cursor_offset: usize,
    ) {
        let doc = editor_data.doc();

        if doc.projection.get_untracked().is_some() {
            let valid = self.status != CompletionStatus::Inactive
                && self.latest_editor_id == Some(editor_data.id())
                && self
                    .source_guard
                    .as_ref()
                    .is_some_and(|guard| guard.current())
                && self.config.get_untracked().editor.enable_completion_lens;
            let lens =
                valid
                    .then(|| self.current_item())
                    .flatten()
                    .and_then(|item| {
                        editor_data.projection_completion_preview(&item.item)
                    });
            if let Some(lens) = lens {
                let (line, col) =
                    editor_data.editor.offset_to_line_col(cursor_offset);
                doc.set_completion_lens(lens, line, col);
            } else {
                doc.clear_completion_lens();
            }
            return;
        }

        if !doc.content.with_untracked(|content| content.is_file()) {
            return;
        }

        let config = self.config.get_untracked();

        if !config.editor.enable_completion_lens {
            doc.clear_completion_lens();
            return;
        }

        let completion_lens = completion_lens_text(
            doc.rope_text(),
            cursor_offset,
            self,
            doc.completion_lens().as_deref(),
        );
        match completion_lens {
            Some(Some(lens)) => {
                let offset = self.offset + self.input.len();
                // TODO: will need to be adjusted to use visual line.
                //   Could just store the offset in doc.
                let (line, col) = editor_data.editor.offset_to_line_col(offset);

                doc.set_completion_lens(lens, line, col);
            }
            // Unchanged
            Some(None) => {}
            None => {
                doc.clear_completion_lens();
            }
        }
    }
}

/// Local items offered before anything is typed: only the ones that asked
/// for it (component tag names after `<x-` / `<livewire:`).
/// Whether dedupe keeps Blade snippet labels for `path`: the same
/// case-insensitive filename rule as snippet routing.
fn keeps_blade_snippets(path: &std::path::Path) -> bool {
    crate::builtin_snippets::snippet_language(path, "php") == "blade"
}

/// Dedupe `all` by label, but in Blade files a snippet never loses its
/// label to another source: a bare LSP, keyword or project `foreach`
/// must not hide the directive snippet that expands the whole
/// `@foreach ... @endforeach` block. Snippets still dedupe among
/// themselves, and everywhere else the highest-priority source wins.
/// Coarse symbol class used to match a native item with a server item.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum MergeKind {
    Class,
    Callable,
    Property,
    Constant,
    Other,
}

fn merge_kind(item: &CompletionItem) -> MergeKind {
    use lsp_types::CompletionItemKind as K;
    let data_kind = item
        .data
        .as_ref()
        .and_then(|data| data.get("k"))
        .and_then(serde_json::Value::as_str);
    match data_kind {
        Some("class" | "interface" | "trait" | "enum") => return MergeKind::Class,
        Some("method" | "function") => return MergeKind::Callable,
        Some("property") => return MergeKind::Property,
        Some("constant" | "enum_case") => return MergeKind::Constant,
        _ => {}
    }
    match item.kind.as_ref() {
        Some(k) if *k == K::CLASS || *k == K::INTERFACE || *k == K::ENUM || *k == K::STRUCT => {
            MergeKind::Class
        }
        Some(k) if *k == K::METHOD || *k == K::FUNCTION || *k == K::CONSTRUCTOR => {
            MergeKind::Callable
        }
        Some(k) if *k == K::FIELD || *k == K::PROPERTY || *k == K::VARIABLE => {
            MergeKind::Property
        }
        Some(k) if *k == K::CONSTANT || *k == K::ENUM_MEMBER => MergeKind::Constant,
        _ => MergeKind::Other,
    }
}

/// The qualified name from a native item's
/// `native PHP: {qualified} ({path})` detail. For a member this is
/// `Class::member`; for a class-like symbol the FQCN.
fn native_qualified(item: &CompletionItem) -> Option<&str> {
    item.detail
        .as_deref()
        .and_then(|d| d.strip_prefix("native PHP: "))
        .map(|d| d.split(" (").next().unwrap_or(d))
}

/// Identity of a completion target: class-like items by fully qualified name
/// (never the bare label: the recorded server response offers four different
/// `User` classes under one label), members by kind + class + member name
/// (two classes can share a method name), everything else by kind and member
/// name. A server label such as `make()` matches the native label `make`
/// through the server's filter text.
fn merge_key(row: &ScoredCompletionItem) -> (MergeKind, String) {
    let item = &row.item;
    let kind = merge_kind(item);
    if kind == MergeKind::Class {
        let fqcn = if row.source == CompletionSource::Native {
            native_qualified(item)
                .map(str::to_owned)
                .or_else(|| item.insert_text.clone())
        } else {
            item.data
                .as_ref()
                .and_then(|data| data.get("m"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .or_else(|| item.detail.clone())
        };
        let key = fqcn
            .unwrap_or_else(|| item.label.clone())
            .trim_start_matches('\\')
            .to_lowercase();
        return (kind, key);
    }
    let name = item.filter_text.as_deref().unwrap_or(&item.label);
    let member = name
        .split('(')
        .next()
        .unwrap_or(name)
        .trim_start_matches('$')
        .to_lowercase();
    if kind == MergeKind::Callable {
        // PHPantom sends the defining class in data.c and the member in
        // data.m; a native row carries `Class::member` as the qualified
        // name in its detail. Qualify when either side names its class,
        // or `A::make` would merge with `B::make`. When one side has no
        // class info the keys diverge and the native row is KEPT: a
        // possible duplicate row is safe, a wrong drop is not.
        let data = item.data.as_ref();
        let class = data
            .and_then(|data| data.get("c"))
            .and_then(serde_json::Value::as_str)
            .filter(|c| !c.is_empty());
        if let Some(class) = class {
            let member = data
                .and_then(|data| data.get("m"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_lowercase)
                .unwrap_or(member);
            return (
                kind,
                format!("{}::{member}", class.trim_start_matches('\\').to_lowercase()),
            );
        }
        if row.source == CompletionSource::Native {
            if let Some(qualified) = native_qualified(item) {
                if qualified.contains("::") {
                    return (
                        kind,
                        qualified.trim_start_matches('\\').to_lowercase(),
                    );
                }
            }
        }
    }
    (kind, member)
}

/// Drop a native item only when a server item names the same target AND the
/// result stays correct:
///  - the server item carries its own `use` edit (it owns the import), or
///  - the native item is a short name with no edit (already imported or in the
///    same namespace), so the server's short name is equally correct.
/// A native item that carries the import, or that inserts an absolute `\Fqcn`
/// because the import planner was unsure, is kept when the server item has no
/// edit: the server's bare short name could land without any import. That can
/// show a duplicate row, which is safe; a wrong insert is not. The two edits
/// are never merged or applied together.
fn dedupe_native_lsp(all: Vec<ScoredCompletionItem>) -> Vec<ScoredCompletionItem> {
    let has_edit = |row: &ScoredCompletionItem| {
        row.item
            .additional_text_edits
            .as_ref()
            .is_some_and(|edits| !edits.is_empty())
    };
    // key -> does some server item with that key carry an import edit
    let mut lsp: std::collections::HashMap<(MergeKind, String), bool> =
        std::collections::HashMap::new();
    for row in all.iter().filter(|row| row.source == CompletionSource::Lsp) {
        let carries = has_edit(row);
        lsp.entry(merge_key(row))
            .and_modify(|v| *v |= carries)
            .or_insert(carries);
    }
    // Framework packs carry signatures and share the native source tier. Remove
    // only the same callable insertion, never distinct qualified native classes.
    let project = all
        .iter()
        .filter(|i| i.source == CompletionSource::Project)
        .map(|i| {
            (
                i.item.label.clone(),
                i.item
                    .insert_text
                    .as_deref()
                    .unwrap_or(&i.item.label)
                    .to_owned(),
            )
        })
        .collect::<std::collections::HashSet<_>>();
    all.into_iter()
        .filter(|i| {
            if i.source != CompletionSource::Native {
                return true;
            }
            if !has_edit(i)
                && project.contains(&(
                    i.item.label.clone(),
                    i.item
                        .insert_text
                        .as_deref()
                        .unwrap_or(&i.item.label)
                        .to_owned(),
                ))
            {
                return false;
            }
            match lsp.get(&merge_key(i)) {
                Some(server_has_edit) => {
                    let absolute = i
                        .item
                        .insert_text
                        .as_deref()
                        .is_some_and(|text| text.starts_with('\\'));
                    !*server_has_edit && (has_edit(i) || absolute)
                }
                None => true,
            }
        })
        .collect()
}
fn dedupe_keeping_blade_snippets(
    all: Vec<ScoredCompletionItem>,
    blade: bool,
) -> Vec<ScoredCompletionItem> {
    // Collapse only identical local actions, not overloads from a server or
    // candidates with distinct import edits/qualified insertions.
    let mut seen_local = std::collections::HashSet::new();
    let all = all
        .into_iter()
        .filter(|row| {
            if !matches!(
                row.source,
                CompletionSource::Native | CompletionSource::Snippet
            ) {
                return true;
            }
            let key = (
                row.source,
                row.item.label.clone(),
                row.item.insert_text.clone(),
                serde_json::to_string(&row.item.text_edit).unwrap_or_default(),
                serde_json::to_string(&row.item.additional_text_edits)
                    .unwrap_or_default(),
                serde_json::to_string(&row.item.insert_text_format)
                    .unwrap_or_default(),
            );
            seen_local.insert(key)
        })
        .collect();
    let all = dedupe_native_lsp(all);
    if !blade {
        return dedupe_across_sources(
            all,
            |i| {
                i.item
                    .insert_text
                    .as_deref()
                    .filter(|_| i.source == CompletionSource::Native)
                    .unwrap_or(&i.item.label)
            },
            |i| i.source.tier(),
        );
    }
    let (snips, rest): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|i| matches!(i.source, CompletionSource::Snippet));
    let mut out = dedupe_across_sources(
        rest,
        |i| {
            i.item
                .insert_text
                .as_deref()
                .filter(|_| i.source == CompletionSource::Native)
                .unwrap_or(&i.item.label)
        },
        |i| i.source.tier(),
    );
    // Snippets share one tier, and `dedupe_across_sources` keeps equal
    // tiers, so collapse repeated labels first-wins instead.
    let mut seen = std::collections::HashSet::new();
    out.extend(
        snips
            .into_iter()
            .filter(|i| seen.insert(i.item.label.clone())),
    );
    out
}

fn empty_input_locals(
    local_items: &im::Vector<ScoredCompletionItem>,
) -> im::Vector<ScoredCompletionItem> {
    local_items
        .iter()
        .filter(|l| l.show_on_empty)
        .cloned()
        .collect()
}

/// Local items offered once something has been typed: everything except
/// buffer words, which wait for `MIN_WORD_INPUT` characters. Project
/// items exist only in a recognised context (`route('...`, `wire:l`),
/// so they are relevant from the first character; keywords and snippets
/// match the usual one-character editor behaviour.
fn typed_input_locals(
    local_items: &im::Vector<ScoredCompletionItem>,
    typed: usize,
) -> im::Vector<ScoredCompletionItem> {
    local_items
        .iter()
        .filter(|l| {
            !matches!(l.source, CompletionSource::Word) || typed >= MIN_WORD_INPUT
        })
        .cloned()
        .collect()
}

fn sort_text(i: &ScoredCompletionItem) -> &str {
    i.item.sort_text.as_deref().unwrap_or(&i.item.label)
}

fn sort_php_items(
    context: &Option<lapce_php::CursorContext>,
    input: &str,
    items: &mut im::Vector<ScoredCompletionItem>,
) {
    if context.is_none() {
        return;
    }
    let exact_snippet = |i: &ScoredCompletionItem| {
        i.source == CompletionSource::Snippet
            && !input.is_empty()
            && crate::completion_rank::has_prefix_ignore_case(&i.item.label, input)
    };
    items.sort_by(|a, b| {
        exact_snippet(b)
            .cmp(&exact_snippet(a))
            .then_with(|| compare(&rank_of(a), &rank_of(b)))
    });
    // Reorder symbol slots only. Preserve snippet/keyword/project/word
    // positions and their established source priority.
    let symbol = |i: &ScoredCompletionItem| {
        matches!(i.source, CompletionSource::Lsp | CompletionSource::Native)
            && i.item.kind.is_some_and(|k| {
                k != lsp_types::CompletionItemKind::SNIPPET
                    && k != lsp_types::CompletionItemKind::KEYWORD
            })
    };
    let mut symbols = items
        .iter()
        .filter(|i| symbol(i))
        .cloned()
        .collect::<Vec<_>>();
    symbols.sort_by_cached_key(|i| {
        (
            crate::php_completion::hidden(&i.item.label, input),
            crate::php_completion::bucket(context, i.item.kind),
            std::cmp::Reverse(i.score),
            std::cmp::Reverse(crate::php_completion::boundary_bonus(
                &i.item.label,
                input,
            )),
            crate::php_completion::proximity(&i.item),
            i.item.label.to_lowercase(),
        )
    });
    let mut symbols = symbols.into_iter();
    for item in items.iter_mut() {
        if symbol(item) {
            *item = symbols.next().unwrap();
        }
    }
}

fn rank_of(i: &ScoredCompletionItem) -> Rank<'_> {
    Rank {
        tier: i.source.tier(),
        score: i.score,
        label_score: i.label_score,
        sort_text: sort_text(i),
        label_len: i.item.label.len(),
    }
}

/// Get the text of the completion lens for the given completion item.  
/// Returns `None` if the completion lens should be hidden.
/// Returns `Some(None)` if the completion lens should be shown, but not changed.
/// Returns `Some(Some(text))` if the completion lens should be shown and changed to the given text.
/// Preview only text extending the exact replaced prefix. Callers validate
/// canonical ranges and require the edit to end at the current caret.
pub(crate) fn projection_lens_suffix(
    item: &CompletionItem,
    prefix: &str,
) -> Option<String> {
    let Some(CompletionTextEdit::Edit(edit)) = &item.text_edit else {
        return None;
    };
    let text = match item
        .insert_text_format
        .unwrap_or(InsertTextFormat::PLAIN_TEXT)
    {
        InsertTextFormat::PLAIN_TEXT => edit.new_text.clone(),
        InsertTextFormat::SNIPPET => Snippet::from_str(&edit.new_text).ok()?.text(),
        _ => return None,
    };
    let suffix = text.strip_prefix(prefix)?.lines().next()?;
    (!suffix.is_empty()).then(|| suffix.to_string())
}

#[cfg(test)]
mod projection_lens_tests {
    use super::*;
    fn item(text: &str, snippet: bool) -> CompletionItem {
        CompletionItem {
            label: "not the inserted text".into(),
            text_edit: Some(CompletionTextEdit::Edit(lsp_types::TextEdit::new(
                lsp_types::Range::default(),
                text.into(),
            ))),
            insert_text_format: Some(if snippet {
                InsertTextFormat::SNIPPET
            } else {
                InsertTextFormat::PLAIN_TEXT
            }),
            ..Default::default()
        }
    }
    #[test]
    fn projection_lens_previews_exact_prefix_and_first_line() {
        assert_eq!(
            projection_lens_suffix(&item("BROKEN_FIXED\nnext", false), "BROKEN"),
            Some("_FIXED".into())
        );
        assert_eq!(
            projection_lens_suffix(&item("éclair", false), "é"),
            Some("clair".into())
        );
        assert_eq!(
            projection_lens_suffix(&item("value", false), ""),
            Some("value".into())
        );
    }
    #[test]
    fn projection_lens_uses_snippet_text_not_syntax() {
        assert_eq!(
            projection_lens_suffix(
                &item("BROKEN_${1:argument}($0)", true),
                "BROKEN"
            ),
            Some("_argument()".into())
        );
    }
    #[test]
    fn projection_lens_refuses_replaced_prefix_or_empty_extension() {
        assert_eq!(
            projection_lens_suffix(&item("FIXED", false), "BROKEN"),
            None
        );
        assert_eq!(
            projection_lens_suffix(&item("BROKEN", false), "BROKEN"),
            None
        );
        assert_eq!(
            projection_lens_suffix(&item("BROKEN\nnext", false), "BROKEN"),
            None
        );
        assert_eq!(projection_lens_suffix(&CompletionItem::default(), ""), None);
    }
}

fn completion_lens_text(
    rope_text: impl RopeText,
    cursor_offset: usize,
    completion: &CompletionData,
    current_completion: Option<&str>,
) -> Option<Option<String>> {
    let item = &completion.current_item()?.item;

    let item: Cow<str> = if let Some(edit) = &item.text_edit {
        // A text edit is used, because that is what will actually be inserted.

        let text_format = item
            .insert_text_format
            .unwrap_or(InsertTextFormat::PLAIN_TEXT);

        // We don't display insert and replace
        let CompletionTextEdit::Edit(edit) = edit else {
            return None;
        };
        // The completion offset can be different from the current cursor offset.
        let completion_offset = completion.offset;

        let start_offset = rope_text.prev_code_boundary(cursor_offset);
        let edit_start = rope_text.offset_of_position(&edit.range.start);

        // If the start of the edit isn't where the cursor currently is,
        // and it is not at the start of the completion, then we ignore it.
        // This captures most cases that we want, even if it skips over some
        // displayable edits.
        if start_offset != edit_start && completion_offset != edit_start {
            return None;
        }

        match text_format {
            InsertTextFormat::PLAIN_TEXT => {
                // This is not entirely correct because it assumes that the position is
                // `{start,end}_offset` when it may not necessarily be.
                Cow::Borrowed(&edit.new_text)
            }
            InsertTextFormat::SNIPPET => {
                // Parse the snippet. Bail if it's invalid.
                let snippet = Snippet::from_str(&edit.new_text).ok()?;

                let text = snippet.text();

                Cow::Owned(text)
            }
            _ => {
                // We don't know how to support this text format.
                return None;
            }
        }
    } else {
        // There's no specific text edit, so we just use the label.
        Cow::Borrowed(&item.label)
    };
    // We strip the prefix of the current input from the label.
    // So that, for example, `p` with a completion of `println` only sets the lens text to `rintln`.
    // If the text does not include a prefix in the expected position, then we do not display it.
    let item = item.as_ref().strip_prefix(&completion.input)?;

    // Get only the first line of text, because Lapce does not currently support
    // multi-line phantom text.
    let item = item.lines().next().unwrap_or(item);

    if Some(item) == current_completion {
        // If the item is the same as the current completion, then we don't display it.
        Some(None)
    } else {
        Some(Some(item.to_string()))
    }
}

#[cfg(test)]
mod blend_tests {
    use super::*;

    fn item(
        label: &str,
        source: CompletionSource,
        score: u32,
    ) -> ScoredCompletionItem {
        ScoredCompletionItem {
            item: CompletionItem {
                label: label.to_string(),
                ..Default::default()
            },
            plugin_id: PluginId(0),
            source,
            score,
            label_score: score,
            indices: Vec::new(),
            show_on_empty: false,
        }
    }

    #[test]
    fn project_rows_do_not_replace_snippets_and_tag_mode_stays_exclusive() {
        let scope = Scope::new();
        let config = scope.create_rw_signal(Arc::new(LapceConfig::default()));
        let mut completion = CompletionData::new(scope, config.read_only());
        completion.status = CompletionStatus::Started;
        completion.input = "r".into();
        completion.local_items.push_back(item(
            "routeSnippet",
            CompletionSource::Snippet,
            0,
        ));
        let mut project = item("routeName", CompletionSource::Project, 0);
        project.show_on_empty = true;
        completion.project_items.push_back(project);
        assert_eq!(completion.all_items().len(), 2);
        completion.update_input("ro".into());
        assert_eq!(completion.project_items.len(), 1);
        assert_eq!(completion.filtered_items.len(), 2);
        completion.update_input(String::new());
        assert_eq!(completion.filtered_items.len(), 1);
        completion.project_only = true;
        completion.filter_items();
        assert_eq!(completion.filtered_items.len(), 1);
        completion.update_input("routeN".into());
        assert_eq!(completion.filtered_items.len(), 1);
        assert_eq!(
            completion.filtered_items[0].source,
            CompletionSource::Project
        );
        assert_eq!(completion.all_items().len(), 1);
        assert_eq!(completion.all_items()[0].item.label, "routeName");
        completion.cancel();
        assert!(completion.project_items.is_empty());
        assert!(!completion.project_only);
    }

    #[test]
    fn project_context_change_clears_rows() {
        let scope = Scope::new();
        let config = scope.create_rw_signal(Arc::new(LapceConfig::default()));
        let mut completion = CompletionData::new(scope, config.read_only());
        completion.set_project_context(
            Some(crate::project_completion::Kind::Route),
            false,
        );
        completion.project_items.push_back(item(
            "native.example",
            CompletionSource::Project,
            0,
        ));
        completion.set_project_context(
            Some(crate::project_completion::Kind::Route),
            false,
        );
        assert_eq!(completion.project_items.len(), 1);
        completion
            .set_project_context(Some(crate::project_completion::Kind::View), false);
        assert!(completion.project_items.is_empty());
    }

    #[test]
    fn empty_input_offers_only_opted_in_locals() {
        let mut tag = item("forms.input", CompletionSource::Project, 0);
        tag.show_on_empty = true;
        let snip = item("foreach", CompletionSource::Snippet, 0);
        let locals: im::Vector<_> = vec![tag, snip].into_iter().collect();
        let got = empty_input_locals(&locals);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].item.label, "forms.input");
        assert!(empty_input_locals(&im::Vector::new()).is_empty());
    }

    #[test]
    fn blade_dedupe_follows_the_case_insensitive_snippet_rule() {
        use std::path::Path;
        assert!(keeps_blade_snippets(Path::new(
            "resources/views/VIEW.BLADE.PHP"
        )));
        assert!(keeps_blade_snippets(Path::new(
            "resources/views/show.blade.php"
        )));
        assert!(!keeps_blade_snippets(Path::new(
            "resources/views/show.blade.php.bak"
        )));
        assert!(!keeps_blade_snippets(Path::new("app/Models/User.php")));
    }

    #[test]
    fn blade_keeps_directive_snippet_beside_lsp_keyword() {
        let all = vec![
            item("foreach", CompletionSource::Lsp, 0),
            item("foreach", CompletionSource::Snippet, 0),
            item("foreach", CompletionSource::Word, 0),
        ];
        let got = dedupe_keeping_blade_snippets(all, true);
        // LSP and snippet both survive the shared label; the word is out.
        assert_eq!(got.len(), 2);
        assert!(
            got.iter()
                .any(|i| matches!(i.source, CompletionSource::Lsp))
        );
        assert!(
            got.iter()
                .any(|i| matches!(i.source, CompletionSource::Snippet))
        );
        // A project item and a snippet with the same label both survive
        // too (`isset` in `wire:model="..."`).
        let all = vec![
            item("isset", CompletionSource::Project, 0),
            item("isset", CompletionSource::Snippet, 0),
        ];
        let got = dedupe_keeping_blade_snippets(all, true);
        assert_eq!(got.len(), 2);
        // Duplicate snippets still dedupe among themselves.
        let all = vec![
            item("foreach", CompletionSource::Snippet, 0),
            item("foreach", CompletionSource::Snippet, 0),
        ];
        assert_eq!(dedupe_keeping_blade_snippets(all, true).len(), 1);
        // Outside Blade the highest-priority source keeps the label alone.
        let all = vec![
            item("foreach", CompletionSource::Lsp, 0),
            item("foreach", CompletionSource::Snippet, 0),
        ];
        let got = dedupe_keeping_blade_snippets(all, false);
        assert_eq!(got.len(), 1);
        assert!(matches!(got[0].source, CompletionSource::Lsp));
    }

    #[test]
    fn items_sort_by_source_then_score() {
        let mut v = vec![
            item("a", CompletionSource::Word, 500),
            item("b", CompletionSource::Keyword, 400),
            item("c", CompletionSource::Snippet, 300),
            item("d", CompletionSource::Lsp, 20),
            item("e", CompletionSource::Lsp, 90),
            item("f", CompletionSource::Project, 5),
        ];
        v.sort_by(|a, b| compare(&rank_of(a), &rank_of(b)));
        let labels: Vec<_> = v.iter().map(|i| i.item.label.as_str()).collect();
        // LSP first, then project, then snippets, keywords and words.
        assert_eq!(labels, ["e", "d", "f", "c", "b", "a"]);
    }

    #[test]
    fn typed_input_keeps_project_items_below_word_minimum() {
        let locals: im::Vector<_> = vec![
            item("loading", CompletionSource::Project, 0),
            item("foreach", CompletionSource::Snippet, 0),
            item("while", CompletionSource::Keyword, 0),
            item("login", CompletionSource::Word, 0),
        ]
        .into_iter()
        .collect();
        // One typed character (`wire:l`): project items, snippets and
        // keywords are offered; buffer words wait for MIN_WORD_INPUT.
        let got = typed_input_locals(&locals, 1);
        let labels: Vec<_> = got.iter().map(|i| i.item.label.as_str()).collect();
        assert_eq!(labels, ["loading", "foreach", "while"]);
        // Buffer words join from MIN_WORD_INPUT characters up.
        assert_eq!(typed_input_locals(&locals, MIN_WORD_INPUT).len(), 4);
    }
}

/// Honor the configured completion width, capped by the owning tab.
/// The default is a preference, not a hidden minimum overriding Settings.
pub fn popup_width(configured: usize, tab_width: f64) -> f64 {
    (configured.max(120) as f64).min((tab_width - 1.0).max(0.0))
}

#[cfg(test)]
mod popup_width_tests {
    use super::popup_width;
    #[test]
    fn configured_width_is_not_overridden_by_a_hidden_minimum() {
        assert_eq!(popup_width(320, 1443.0), 320.0);
        assert_eq!(popup_width(600, 1443.0), 600.0);
        assert_eq!(popup_width(1000, 850.0), 849.0);
        assert_eq!(popup_width(0, 850.0), 120.0);
        assert_eq!(popup_width(100, 80.0), 79.0);
        assert_eq!(popup_width(600, 0.0), 0.0);
        assert_eq!(popup_width(600, 1.0), 0.0);
    }
}

/// Keep a measured completion popup within its owning tab after above/below
/// placement. Size constraints are applied by the view separately.
pub fn clamp_popup_origin(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    tab_width: f64,
    tab_height: f64,
) -> (f64, f64) {
    (
        x.max(0.0).min((tab_width - width - 1.0).max(0.0)),
        y.max(0.0).min((tab_height - height).max(0.0)),
    )
}

/// True when a popup placed at `y` with `height` would run past `area_bottom`.
pub fn should_flip_above(y: f64, height: f64, area_bottom: f64) -> bool {
    y + height > area_bottom
}

/// The height the completion popup wants for `items` rows: one line per
/// row plus the 1px border on each side, capped at `max_height`.
pub fn desired_popup_height(items: usize, line_height: f64, max_height: f64) -> f64 {
    (items as f64 * line_height + 2.0).min(max_height)
}

/// Vertical placement for a popup anchored to a text line: its `y` and a
/// height cap. The popup goes below the line when it fits there or when
/// below has at least as much room as above; otherwise it flips above the
/// line. Either way it stays inside `area_top..area_bottom` and never
/// covers the line itself: the cap shrinks the popup to the room on the
/// chosen side (`min_height` keeps at least one row reachable), instead
/// of the old behaviour that flipped above whenever below was full and
/// then clamped a too-tall popup to the window top over the typed line.
///
/// `height` must be the height the popup WANTS (see
/// `desired_popup_height`), never a measured layout height: a measured
/// height is zero on the first open of a session (nothing rendered yet,
/// so "fits below" is seeded true) and after a capped render it equals
/// the cap, which makes any placement self-justifying.
pub fn popup_vertical_placement(
    line_top: f64,
    line_bottom: f64,
    height: f64,
    area_top: f64,
    area_bottom: f64,
    max_height: f64,
    min_height: f64,
) -> (f64, f64) {
    let space_below = (area_bottom - line_bottom).max(0.0);
    let space_above = (line_top - area_top).max(0.0);
    let fits_below = !should_flip_above(line_bottom, height, area_bottom);
    let above = !fits_below && space_above > space_below;
    let cap = max_height
        .min(if above { space_above } else { space_below })
        .max(min_height);
    let y = if above {
        (line_top - height.min(cap)).max(area_top)
    } else {
        line_bottom
    };
    (y, cap)
}

#[cfg(test)]
mod popup_geometry_tests {
    #[test]
    fn flips_when_popup_passes_editor_bottom() {
        use super::should_flip_above as flip;
        assert!(!flip(100.0, 200.0, 400.0));
        assert!(!flip(200.0, 200.0, 400.0));
        assert!(flip(201.0, 200.0, 400.0));
        assert!(flip(390.0, 20.0, 400.0));
    }

    #[test]
    fn desired_height_counts_rows_plus_border() {
        use super::desired_popup_height as want;
        assert_eq!(want(10, 20.0, 400.0), 202.0);
        assert_eq!(want(100, 20.0, 400.0), 400.0);
        assert_eq!(want(1, 20.0, 400.0), 22.0);
    }

    #[test]
    fn popup_vertical_cold_open_flips_on_desired_height() {
        use super::popup_vertical_placement as place;
        // First open of a session at the last visible line: the desired
        // (not yet measured) height does not fit below, so the popup
        // opens above at full size straight away.
        let (y, cap) = place(300.0, 320.0, 202.0, 0.0, 325.0, 400.0, 20.0);
        assert_eq!((y, cap), (98.0, 300.0));
    }

    #[test]
    fn popup_vertical_prefers_below_when_it_fits() {
        use super::popup_vertical_placement as place;
        // Plenty of room below: same spot, cap is the usual maximum.
        let (y, cap) = place(100.0, 120.0, 200.0, 0.0, 800.0, 400.0, 20.0);
        assert_eq!((y, cap), (120.0, 400.0));
    }

    #[test]
    fn popup_vertical_flips_above_only_when_above_has_more_room() {
        use super::popup_vertical_placement as place;
        // No room below (30), more above (300): flip, bottom touches the line.
        let (y, cap) = place(300.0, 320.0, 200.0, 0.0, 350.0, 400.0, 20.0);
        assert_eq!((y, cap), (100.0, 300.0));
        // No room below and above is even tighter: stay below, shrink to fit.
        let (y, cap) = place(50.0, 70.0, 200.0, 0.0, 130.0, 400.0, 20.0);
        assert_eq!((y, cap), (70.0, 60.0));
    }

    #[test]
    fn popup_vertical_never_covers_the_line() {
        use super::popup_vertical_placement as place;
        // Short viewport, more room above, tall popup: capped to the room
        // above, so it ends at the line top instead of overlapping the
        // line from the window edge.
        let (y, cap) = place(90.0, 110.0, 400.0, 0.0, 140.0, 400.0, 20.0);
        assert_eq!((y, cap), (0.0, 90.0));
        assert!(y + cap <= 90.0);
        // Degenerate no-room case: the min-height floor keeps a row usable.
        let (_, cap) = place(10.0, 12.0, 400.0, 10.0, 12.0, 400.0, 20.0);
        assert_eq!(cap, 20.0);
    }

    #[test]
    fn popup_origin_stays_in_tab_at_edges_and_tiny_sizes() {
        use super::clamp_popup_origin as clamp;
        assert_eq!(clamp(20.0, 30.0, 100.0, 80.0, 900.0, 600.0), (20.0, 30.0));
        assert_eq!(clamp(-10.0, -50.0, 100.0, 80.0, 900.0, 600.0), (0.0, 0.0));
        assert_eq!(
            clamp(880.0, 590.0, 100.0, 80.0, 900.0, 600.0),
            (799.0, 520.0)
        );
        assert_eq!(clamp(2.0, -300.0, 400.0, 400.0, 100.0, 60.0), (0.0, 0.0));
        assert_eq!(clamp(2.0, 2.0, 400.0, 400.0, 0.0, 0.0), (0.0, 0.0));
    }
}

/// Keep the insertion label separate from its owner/path and signature.
/// Provider control characters cannot create extra popup rows.
pub fn completion_description(item: &CompletionItem) -> String {
    let labels = item.label_details.as_ref();
    let mut parts: Vec<&str> = Vec::new();
    for value in [
        labels.and_then(|d| d.description.as_deref()),
        labels.and_then(|d| d.detail.as_deref()),
        item.detail.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let value = value.trim();
        if !value.is_empty() && !parts.contains(&value) {
            parts.push(value);
        }
    }
    let mut chars = parts
        .join(" | ")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<Vec<_>>();
    if chars.len() > 4096 {
        chars.truncate(4095);
        chars.push('…');
    }
    chars.into_iter().collect()
}
#[cfg(test)]
mod description_tests {
    use super::*;
    #[test]
    fn owner_and_signature_stay_separate_from_label_and_single_line() {
        let item = CompletionItem {
            label: "get".into(),
            detail: Some("get($uri)\nroute".into()),
            label_details: Some(lsp_types::CompletionItemLabelDetails {
                detail: None,
                description: Some("Illuminate\\Support\\Facades\\Route::get".into()),
            }),
            ..Default::default()
        };
        let d = completion_description(&item);
        assert!(d.contains("Route::get | get($uri) route"));
        assert!(!d.contains('\n'));
        assert_eq!(item.label, "get");
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;
    #[test]
    fn lsp_label_signature_is_kept_and_duplicates_are_removed() {
        let mut item = CompletionItem {
            label: "method".into(),
            label_details: Some(lsp_types::CompletionItemLabelDetails {
                detail: Some("(string $arg)".into()),
                description: Some("App\\Service::method".into()),
            }),
            detail: Some("(string $arg)".into()),
            ..Default::default()
        };
        assert_eq!(
            completion_description(&item),
            "App\\Service::method | (string $arg)"
        );
        item.detail = Some("x".repeat(6000));
        let text = completion_description(&item);
        assert_eq!(text.chars().count(), 4096);
        assert!(text.ends_with('…'));
        item.label_details = None;
        item.detail = Some("你好\n世界".into());
        assert_eq!(completion_description(&item), "你好 世界");
    }
}
#[cfg(test)]
mod native_merge_tests {
    use super::*;
    fn row(source: CompletionSource, doc: Option<&str>) -> ScoredCompletionItem {
        ScoredCompletionItem {
            item: CompletionItem {
                label: "User".into(),
                documentation: doc
                    .map(|s| lsp_types::Documentation::String(s.into())),
                ..Default::default()
            },
            plugin_id: PluginId(0),
            source,
            score: 0,
            label_score: 0,
            indices: vec![],
            show_on_empty: true,
        }
    }
    #[test]
    fn native_fallback_survives_server_absence_and_recovery() {
        let native = row(CompletionSource::Native, None);
        assert_eq!(
            dedupe_keeping_blade_snippets(vec![native.clone()], false).len(),
            1
        );
        let recovered = dedupe_keeping_blade_snippets(
            vec![
                native.clone(),
                row(
                    CompletionSource::Lsp,
                    Some("recovered server documentation"),
                ),
            ],
            false,
        );
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].source, CompletionSource::Lsp);
        assert_eq!(
            dedupe_keeping_blade_snippets(vec![native], false)[0].source,
            CompletionSource::Native
        );
    }
    #[test]
    fn lsp_metadata_wins_native_duplicate() {
        let out = dedupe_keeping_blade_snippets(
            vec![
                row(CompletionSource::Native, None),
                row(CompletionSource::Lsp, Some("server docs")),
            ],
            false,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].source, CompletionSource::Lsp);
        assert!(out[0].item.documentation.is_some());
    }
}

#[cfg(test)]
mod php_order_tests {
    use super::*;
    fn row(
        label: &str,
        source: CompletionSource,
        kind: lsp_types::CompletionItemKind,
        score: u32,
    ) -> ScoredCompletionItem {
        ScoredCompletionItem {
            item: CompletionItem {
                label: label.into(),
                kind: Some(kind),
                ..Default::default()
            },
            plugin_id: PluginId(0),
            source,
            score,
            label_score: score,
            indices: vec![],
            show_on_empty: true,
        }
    }
    #[test]
    fn snippets_and_lsp_word_tiers_survive_php_buckets() {
        use lsp_types::CompletionItemKind as K;
        let mut rows = vec![
            row("lv-class", CompletionSource::Snippet, K::SNIPPET, 500),
            row("Class", CompletionSource::Native, K::CLASS, 1),
            row("word", CompletionSource::Word, K::TEXT, 1000),
            row("server", CompletionSource::Lsp, K::FUNCTION, 2),
        ]
        .into_iter()
        .collect();
        sort_php_items(&Some(lapce_php::CursorContext::New), "lv-", &mut rows);
        let labels = rows
            .iter()
            .map(|r| r.item.label.as_str())
            .collect::<Vec<_>>();
        assert!(
            labels.iter().position(|s| *s == "server").unwrap()
                < labels.iter().position(|s| *s == "word").unwrap()
        );
        assert_eq!(labels[0], "lv-class");
    }
}
#[cfg(test)]
mod native_namespace_dedupe_tests {
    use super::*;
    #[test]
    fn identical_local_actions_collapse_but_distinct_edits_survive() {
        let row = |source| ScoredCompletionItem {
            item: CompletionItem {
                label: "ScopeUser".into(),
                insert_text: Some("\\App\\ScopeUser".into()),
                ..Default::default()
            },
            plugin_id: PluginId(0),
            source,
            score: 0,
            label_score: 0,
            indices: vec![],
            show_on_empty: true,
        };
        for source in [CompletionSource::Native, CompletionSource::Snippet] {
            assert_eq!(
                dedupe_keeping_blade_snippets(
                    vec![row(source), row(source), row(source)],
                    false
                )
                .len(),
                1
            );
        }
        let mut with_import = row(CompletionSource::Native);
        with_import.item.additional_text_edits = Some(vec![lsp_types::TextEdit {
            range: lsp_types::Range::default(),
            new_text: "use App\\ScopeUser;".into(),
        }]);
        assert_eq!(
            dedupe_keeping_blade_snippets(
                vec![row(CompletionSource::Native), with_import],
                false
            )
            .len(),
            2
        );
    }
    #[test]
    fn facade_pack_and_native_method_dedupe() {
        let row = |source| ScoredCompletionItem {
            item: CompletionItem {
                label: "get".into(),
                insert_text: Some("get".into()),
                ..Default::default()
            },
            plugin_id: PluginId(0),
            source,
            score: 0,
            label_score: 0,
            indices: vec![],
            show_on_empty: true,
        };
        assert_eq!(
            dedupe_keeping_blade_snippets(
                vec![
                    row(CompletionSource::Native),
                    row(CompletionSource::Project)
                ],
                false
            )
            .len(),
            1
        );
    }
    #[test]
    fn native_distinct_insert_and_import_edit_survive_project_label() {
        let row = |source, insert: &str| ScoredCompletionItem {
            item: CompletionItem {
                label: "User".into(),
                insert_text: Some(insert.into()),
                ..Default::default()
            },
            plugin_id: PluginId(0),
            source,
            score: 0,
            label_score: 0,
            indices: vec![],
            show_on_empty: true,
        };
        assert_eq!(
            dedupe_keeping_blade_snippets(
                vec![
                    row(CompletionSource::Native, "\\Domain\\User"),
                    row(CompletionSource::Project, "User")
                ],
                false
            )
            .len(),
            2
        );
        let mut native = row(CompletionSource::Native, "User");
        native.item.additional_text_edits = Some(vec![lsp_types::TextEdit {
            range: lsp_types::Range::default(),
            new_text: "use Domain\\User;".into(),
        }]);
        assert_eq!(
            dedupe_keeping_blade_snippets(
                vec![native, row(CompletionSource::Project, "User")],
                false
            )
            .len(),
            2
        );
    }
    #[test]
    fn same_short_name_different_namespace_survives() {
        let row = |qualified: &str| ScoredCompletionItem {
            item: CompletionItem {
                label: "User".into(),
                insert_text: Some(qualified.into()),
                ..Default::default()
            },
            plugin_id: PluginId(0),
            source: CompletionSource::Native,
            score: 0,
            label_score: 0,
            indices: vec![],
            show_on_empty: true,
        };
        let out = dedupe_keeping_blade_snippets(
            vec![row("\\App\\User"), row("\\Vendor\\User")],
            false,
        );
        assert_eq!(out.len(), 2);
    }
}

#[cfg(test)]
mod native_region_tests {
    use super::*;
    #[test]
    fn project_string_rows_remain_when_native_is_suppressed() {
        let mut rows = im::Vector::new();
        rows.push_back(ScoredCompletionItem {
            item: CompletionItem {
                label: "named.route".into(),
                ..Default::default()
            },
            plugin_id: PluginId(0),
            source: CompletionSource::Project,
            score: 0,
            label_score: 0,
            indices: vec![],
            show_on_empty: true,
        });
        let native = crate::php_completion::request(
            "route('na",
            Some(lapce_php::CursorContext::NonPhp(lapce_php::Context::Php)),
            None,
        );
        assert!(crate::php_completion::candidates(&native, vec![]).is_empty());
        assert_eq!(rows[0].item.label, "named.route");
    }
}

/// Late project scans never reopen a dismissed or replaced session.
pub(crate) fn project_result_current(
    active: bool,
    expected_session: usize,
    session: usize,
    expected_revision: u64,
    revision: u64,
    expected_input: &str,
    input: &str,
) -> bool {
    active
        && expected_session == session
        && expected_revision == revision
        && expected_input == input
}

#[cfg(test)]
mod project_guard_tests {
    use super::project_result_current as current;
    #[test]
    fn rejects_old_input_revision_session_and_cancel() {
        assert!(current(true, 1, 1, 2, 2, "ab", "ab"));
        assert!(!current(false, 1, 1, 2, 2, "ab", "ab"));
        assert!(!current(true, 1, 2, 2, 2, "ab", "ab"));
        assert!(!current(true, 1, 1, 2, 3, "ab", "ab"));
        assert!(!current(true, 1, 1, 2, 2, "ab", "abc"));
    }
}

#[cfg(test)]
mod native_lsp_merge_tests {
    use super::*;
    use lsp_types::CompletionItemKind as K;

    fn row(source: CompletionSource, item: CompletionItem) -> ScoredCompletionItem {
        ScoredCompletionItem {
            item,
            plugin_id: PluginId(0),
            source,
            score: 0,
            label_score: 0,
            indices: vec![],
            show_on_empty: true,
        }
    }
    fn edit(text: &str) -> Option<Vec<lsp_types::TextEdit>> {
        Some(vec![lsp_types::TextEdit {
            range: lsp_types::Range::default(),
            new_text: text.into(),
        }])
    }
    fn native_class(fqcn: &str, short: &str, import: bool) -> ScoredCompletionItem {
        row(
            CompletionSource::Native,
            CompletionItem {
                label: short.into(),
                kind: Some(K::CLASS),
                insert_text: Some(if import { short.into() } else { format!("\\{fqcn}") }),
                additional_text_edits: if import { edit(&format!("use {fqcn};")) } else { None },
                detail: Some(format!("native PHP: {fqcn} (src/x.php)")),
                ..Default::default()
            },
        )
    }
    fn lsp_class(fqcn: &str, short: &str, import: bool) -> ScoredCompletionItem {
        row(
            CompletionSource::Lsp,
            CompletionItem {
                label: short.into(),
                kind: Some(K::CLASS),
                detail: Some(fqcn.into()),
                additional_text_edits: if import { edit(&format!("use {fqcn};")) } else { None },
                data: Some(serde_json::json!({"c": "", "m": fqcn, "k": "class"})),
                ..Default::default()
            },
        )
    }
    /// Native class whose short name is already usable (imported or same
    /// namespace): short insert text, no edit.
    fn native_short_class(fqcn: &str, short: &str) -> ScoredCompletionItem {
        let mut item = native_class(fqcn, short, false);
        item.item.insert_text = Some(short.into());
        item
    }
    fn native_method(name: &str) -> ScoredCompletionItem {
        row(
            CompletionSource::Native,
            CompletionItem {
                label: name.into(),
                kind: Some(K::METHOD),
                insert_text: Some(name.into()),
                ..Default::default()
            },
        )
    }
    fn lsp_method(name: &str) -> ScoredCompletionItem {
        row(
            CompletionSource::Lsp,
            CompletionItem {
                label: format!("{name}()"),
                filter_text: Some(name.into()),
                kind: Some(K::METHOD),
                insert_text: Some(format!("{name}()$0")),
                data: Some(serde_json::json!({"k": "method", "m": name})),
                ..Default::default()
            },
        )
    }
    /// Native method whose detail carries the qualified `Class::member`,
    /// as php_completion builds it.
    fn native_method_in(fqcn_class: &str, name: &str) -> ScoredCompletionItem {
        row(
            CompletionSource::Native,
            CompletionItem {
                label: name.into(),
                kind: Some(K::METHOD),
                insert_text: Some(name.into()),
                detail: Some(format!("native PHP: {fqcn_class}::{name} (src/x.php)")),
                ..Default::default()
            },
        )
    }
    /// Server method row with the recorded PHPantom shape: the defining
    /// class in data.c, the member in data.m.
    fn lsp_method_in(fqcn_class: &str, name: &str) -> ScoredCompletionItem {
        row(
            CompletionSource::Lsp,
            CompletionItem {
                label: format!("{name}()"),
                filter_text: Some(name.into()),
                kind: Some(K::METHOD),
                insert_text: Some(format!("{name}()$0")),
                data: Some(serde_json::json!({"c": fqcn_class, "m": name, "k": "method"})),
                ..Default::default()
            },
        )
    }
    fn count(items: &[ScoredCompletionItem], source: CompletionSource) -> usize {
        items.iter().filter(|i| i.source == source).count()
    }

    #[test]
    fn server_method_label_with_parens_collapses_the_native_duplicate() {
        let out = dedupe_native_lsp(vec![native_method("make"), lsp_method("make")]);
        assert_eq!(count(&out, CompletionSource::Native), 0);
        assert_eq!(count(&out, CompletionSource::Lsp), 1);
    }
    #[test]
    fn same_short_name_with_two_fqcns_keeps_the_other_native_class() {
        let out = dedupe_native_lsp(vec![
            native_class("App\\Models\\User", "User", true),
            native_class("Domain\\User", "User", true),
            lsp_class("App\\Models\\User", "User", true),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 1);
        assert!(out.iter().any(|i| i.source == CompletionSource::Native
            && i.item.detail.as_deref().unwrap().contains("Domain\\User")));
    }
    #[test]
    fn native_with_import_survives_a_server_item_without_one() {
        let out = dedupe_native_lsp(vec![
            native_class("App\\User", "User", true),
            lsp_class("App\\User", "User", false),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 1);
        assert_eq!(count(&out, CompletionSource::Lsp), 1);
    }
    #[test]
    fn server_import_owns_the_edit_and_native_is_dropped() {
        let out = dedupe_native_lsp(vec![
            native_class("App\\User", "User", true),
            lsp_class("App\\User", "User", true),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 0);
        let lsp = out.iter().find(|i| i.source == CompletionSource::Lsp).unwrap();
        assert_eq!(lsp.item.additional_text_edits.as_ref().unwrap().len(), 1);
    }
    #[test]
    fn short_native_without_edit_is_dropped_for_a_server_item() {
        let out = dedupe_native_lsp(vec![
            native_short_class("App\\User", "User"),
            lsp_class("App\\User", "User", false),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 0);
        assert_eq!(count(&out, CompletionSource::Lsp), 1);
    }
    #[test]
    fn absolute_native_is_kept_when_the_server_item_has_no_import() {
        // The planner was unsure and inserted \App\User. The server would
        // insert a bare `User` with no import, so the native row must stay.
        let out = dedupe_native_lsp(vec![
            native_class("App\\User", "User", false),
            lsp_class("App\\User", "User", false),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 1);
        assert_eq!(count(&out, CompletionSource::Lsp), 1);
    }
    #[test]
    fn absolute_native_is_dropped_when_the_server_item_has_the_import() {
        let out = dedupe_native_lsp(vec![
            native_class("App\\User", "User", false),
            lsp_class("App\\User", "User", true),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 0);
    }
    #[test]
    fn method_and_class_with_one_name_do_not_collide() {
        let out = dedupe_native_lsp(vec![
            native_class("App\\User", "User", false),
            native_method("User"),
            lsp_method("User"),
        ]);
        // The method duplicate goes, the native class stays (no server class).
        assert_eq!(count(&out, CompletionSource::Native), 1);
        assert_eq!(merge_kind(&out.iter().find(|i| i.source == CompletionSource::Native).unwrap().item), MergeKind::Class);
    }
    #[test]
    fn native_items_are_unchanged_without_any_server_items() {
        let out = dedupe_native_lsp(vec![native_method("make"), native_class("App\\User", "User", true)]);
        assert_eq!(out.len(), 2);
    }
    #[test]
    fn native_method_without_class_info_keeps_both_rows() {
        // A native method whose detail has no `Class::` keys member-only,
        // so a class-qualified server row never matches or drops it.
        let out = dedupe_native_lsp(vec![
            native_method("make"),
            lsp_method_in("App\\B", "make"),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 1);
        assert_eq!(count(&out, CompletionSource::Lsp), 1);
    }
    #[test]
    fn a_method_of_another_class_does_not_drop_the_native_method() {
        // A::make (native) and B::make (server) are different targets:
        // the merge key is (kind, class, member), not the member alone.
        let out = dedupe_native_lsp(vec![
            native_method_in("App\\A", "make"),
            lsp_method_in("App\\B", "make"),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 1);
        assert_eq!(count(&out, CompletionSource::Lsp), 1);
    }
    #[test]
    fn same_class_method_drops_the_native_duplicate() {
        let out = dedupe_native_lsp(vec![
            native_method_in("App\\A", "make"),
            lsp_method_in("App\\A", "make"),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 0);
        assert_eq!(count(&out, CompletionSource::Lsp), 1);
    }
    #[test]
    fn four_same_label_classes_key_by_fqcn() {
        // Recorded PHPantom response: four classes share the label `User`.
        // Class keys are FQCNs, never labels, so only the native App\User
        // collapses into the server row that owns its import.
        let out = dedupe_native_lsp(vec![
            native_class("App\\User", "User", true),
            lsp_class("App\\Other\\Use1", "Use1", true),
            lsp_class("App\\User", "User", true),
            lsp_class("http\\Client\\Curl\\User", "User", true),
            lsp_class("Couchbase\\User", "User", true),
        ]);
        assert_eq!(count(&out, CompletionSource::Native), 0);
        assert_eq!(count(&out, CompletionSource::Lsp), 4);
    }
    #[test]
    fn keyword_class_row_keys_by_label_and_neither_row_is_dropped() {
        // The recorded `class` keyword row: kind Keyword, no data. It
        // cannot be FQCN-deduped and falls to the label-only path.
        let server_keyword = row(
            CompletionSource::Lsp,
            CompletionItem {
                label: "class".into(),
                kind: Some(K::KEYWORD),
                detail: Some("class-string".into()),
                filter_text: Some("class".into()),
                insert_text: Some("class".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            merge_key(&server_keyword),
            (MergeKind::Other, "class".to_string())
        );
        // A native `class` constant (Foo::class) is a different kind of
        // target: neither row is dropped.
        let native_const = row(
            CompletionSource::Native,
            CompletionItem {
                label: "class".into(),
                kind: Some(K::CONSTANT),
                insert_text: Some("class".into()),
                ..Default::default()
            },
        );
        let out = dedupe_native_lsp(vec![native_const, server_keyword]);
        assert_eq!(out.len(), 2);
    }
    #[test]
    fn recorded_server_use_edit_replaces_the_native_edit_not_adds_to_it() {
        // The recorded PHPantom class row owns the import: the native row
        // is dropped, so its own use edit is never applied in addition.
        let mut server = lsp_class("App\\User", "User", true);
        server.item.additional_text_edits = edit("\nuse App\\User;\n");
        let out = dedupe_native_lsp(vec![native_class("App\\User", "User", true), server]);
        assert_eq!(count(&out, CompletionSource::Native), 0);
        let rows_with_edits = out
            .iter()
            .filter(|i| {
                i.item
                    .additional_text_edits
                    .as_ref()
                    .is_some_and(|edits| !edits.is_empty())
            })
            .count();
        assert_eq!(rows_with_edits, 1);
        let server = out
            .iter()
            .find(|i| i.source == CompletionSource::Lsp)
            .unwrap();
        assert_eq!(
            server.item.additional_text_edits.as_ref().unwrap()[0].new_text,
            "\nuse App\\User;\n"
        );
    }
}
#[cfg(test)]
mod rev_snapshot_tests {
    use super::*;
    fn snap() -> RevSnapshot {
        RevSnapshot { rev: 5, line_start: 40, prefix_hash: hash_text("above") }
    }
    #[test]
    fn same_revision_always_applies() {
        assert!(snap().evaluate(5, None, &[100]));
    }
    #[test]
    fn typing_after_the_cursor_keeps_edits_above_valid() {
        // Prefix unchanged, the use edit ends before the cursor's line.
        assert!(snap().evaluate(9, Some(hash_text("above")), &[12]));
    }
    #[test]
    fn an_edit_above_the_use_line_refuses_the_accept() {
        assert!(!snap().evaluate(9, Some(hash_text("above changed")), &[12]));
    }
    #[test]
    fn an_edit_ending_on_or_after_the_cursor_line_is_refused() {
        assert!(snap().evaluate(9, Some(hash_text("above")), &[40]));
        assert!(!snap().evaluate(9, Some(hash_text("above")), &[41]));
    }
    #[test]
    fn typing_earlier_on_the_cursor_line_keeps_an_edit_above_valid() {
        // Lines above are untouched, so the hash is unchanged and the use
        // edit (ending above the line) still applies.
        assert!(snap().evaluate(7, Some(hash_text("above")), &[10]));
    }
    #[test]
    fn an_edit_on_or_below_the_cursor_line_after_a_keystroke_is_refused() {
        // A method-stub or inline edit that ends past the line start is safe
        // only while the buffer is unchanged.
        assert!(!snap().evaluate(6, Some(hash_text("above")), &[55]));
        assert!(snap().evaluate(5, Some(hash_text("above")), &[55]));
    }
    #[test]
    fn inserting_or_deleting_a_line_above_is_refused() {
        assert!(!snap().evaluate(6, Some(hash_text("abov")), &[10]));
        assert!(!snap().evaluate(6, Some(hash_text("above\n")), &[10]));
    }
    #[test]
    fn edit_above_then_undo_applies_again() {
        // Rev moved twice, but the text above is the same again.
        assert!(snap().evaluate(7, Some(hash_text("above")), &[10]));
    }
    #[test]
    fn multibyte_and_crlf_prefixes_hash_by_content_and_length() {
        let text = "é\r\nuse A;\r\n";
        assert_eq!(hash_text(text), hash_chunks(["é\r", "\nuse A;", "\r\n"].into_iter(), text.len()));
        assert_ne!(hash_text(text), hash_text("e\r\nuse A;\r\n"));
        assert_ne!(hash_text("a"), hash_text("a\0"));
    }
    #[test]
    fn an_uncomparable_prefix_is_refused() {
        assert!(!snap().evaluate(9, None, &[12]));
    }
}

#[cfg(test)]
mod rev_snapshot_buffer_tests {
    use super::*;
    use lapce_core::{
        buffer::{rope_text::RopeText, Buffer},
        editor::EditType,
        selection::Selection,
    };

    /// CRLF line endings and a multibyte character above the cursor line.
    const TEXT: &str = "<?php\r\nnamespace Ü;\r\n\r\n$x = Us";

    fn insert(buffer: &mut Buffer, at: usize, text: &str) {
        buffer.edit([(&Selection::caret(at), text)], EditType::Other);
    }
    /// Start of the blank line after the namespace: where a `use` edit would end.
    fn use_line_end(buffer: &Buffer) -> usize {
        buffer.offset_of_line(2)
    }

    #[test]
    fn typing_after_the_cursor_keeps_the_use_edit_valid() {
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let end = use_line_end(&buffer);
        let at = buffer.len();
        insert(&mut buffer, at, "er");
        assert!(snap.edits_still_valid(&buffer, &[end]));
    }
    #[test]
    fn typing_earlier_on_the_cursor_line_keeps_the_use_edit_valid() {
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let end = use_line_end(&buffer);
        let line = buffer.offset_of_line(buffer.line_of_offset(buffer.len()));
        insert(&mut buffer, line + 1, "y");
        assert!(snap.edits_still_valid(&buffer, &[end]));
    }
    #[test]
    fn inserting_a_line_above_refuses_and_leaves_the_buffer_alone() {
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let end = use_line_end(&buffer);
        insert(&mut buffer, 7, "// new\r\n");
        let before = buffer.to_string();
        assert!(!snap.edits_still_valid(&buffer, &[end]));
        assert_eq!(buffer.to_string(), before);
    }
    #[test]
    fn a_character_change_above_refuses() {
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let end = use_line_end(&buffer);
        insert(&mut buffer, 7, "x");
        assert!(!snap.edits_still_valid(&buffer, &[end]));
    }
    #[test]
    fn edit_above_then_undo_applies_again() {
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let end = use_line_end(&buffer);
        insert(&mut buffer, 7, "x");
        buffer.do_undo().unwrap();
        assert_eq!(buffer.to_string(), TEXT);
        assert!(snap.edits_still_valid(&buffer, &[end]));
    }
    #[test]
    fn an_edit_on_the_cursor_line_after_a_keystroke_is_refused() {
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let on_cursor_line = buffer.len();
        let at = buffer.len();
        insert(&mut buffer, at, "e");
        assert!(!snap.edits_still_valid(&buffer, &[on_cursor_line]));
    }
    #[test]
    fn an_unchanged_buffer_always_applies() {
        let buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        assert!(snap.edits_still_valid(&buffer, &[buffer.len()]));
    }
}

#[cfg(test)]
mod accept_gate_tests {
    use super::*;
    use lapce_core::{
        buffer::{rope_text::RopeText, Buffer},
        editor::EditType,
        selection::Selection,
    };

    const TEXT: &str = "<?php\nnamespace App;\n\nMail::";

    fn insert(buffer: &mut Buffer, at: usize, text: &str) {
        buffer.edit(&[(&Selection::caret(at), text)], EditType::Other);
    }
    /// Where the recorded PHPantom `use` edit ends: line 2, col 0.
    fn use_edit_ends(buffer: &Buffer) -> Vec<usize> {
        vec![buffer.offset_of_line(2)]
    }

    #[test]
    fn accept_path_refuses_after_an_edit_above_the_line() {
        // The select_completion accept path: session snapshot taken, then
        // the user inserts a line above the cursor. Nothing is applied; the
        // caller re-requests (one update_completion(true) on that branch).
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let ends = use_edit_ends(&buffer);
        insert(&mut buffer, 0, "// lead\n");
        assert_eq!(
            accept_gate(CompletionSource::Lsp, false, false, Some(snap), &buffer, &ends),
            AcceptGate::RefuseReRequest
        );
    }
    #[test]
    fn accept_path_applies_when_only_the_cursor_line_changed() {
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let ends = use_edit_ends(&buffer);
        let at = buffer.len();
        insert(&mut buffer, at, "er");
        assert_eq!(
            accept_gate(CompletionSource::Lsp, false, false, Some(snap), &buffer, &ends),
            AcceptGate::Apply
        );
    }
    #[test]
    fn accept_path_skips_native_guarded_and_projected_items() {
        // Native items carry their own strict revision check; a source
        // guard or a projection does its own freshness checking. All skip
        // the gate even with a stale prefix.
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let ends = use_edit_ends(&buffer);
        insert(&mut buffer, 0, "// lead\n");
        assert_eq!(
            accept_gate(CompletionSource::Native, false, false, Some(snap), &buffer, &ends),
            AcceptGate::Apply
        );
        assert_eq!(
            accept_gate(CompletionSource::Lsp, true, false, Some(snap), &buffer, &ends),
            AcceptGate::Apply
        );
        assert_eq!(
            accept_gate(CompletionSource::Lsp, false, true, Some(snap), &buffer, &ends),
            AcceptGate::Apply
        );
    }
    fn class_fix(source: &str, insert: &str, edit: Option<&str>, hint: Option<&str>) -> Option<ClassImportFix> {
        class_import_fix(source, insert, edit, hint, false)
    }

    #[test]
    fn stale_plain_edit_with_class_already_imported_drops_the_redundant_use() {
        // (a) didChange landed; the stale row still carries the plain edit.
        let fix = class_fix(
            "<?php\nnamespace App;\nuse Illuminate\\Support\\Str;\nclass C {}\n",
            "Str()$0",
            Some("\nuse Illuminate\\Support\\Str;\n"),
            None,
        )
        .unwrap();
        assert!(fix.drop_edit);
        assert_eq!(fix.insert, None, "bound alias IS Str; insert unchanged");
    }

    #[test]
    fn different_fqcn_collision_inserts_absolute() {
        // (b) the h03 race shape: buffer has Dotenv\Util\Str, the stale
        // plain edit would collide.
        let fix = class_fix(
            "<?php\nnamespace App;\nuse Dotenv\\Util\\Str;\nclass C {}\n",
            "Str()$0",
            Some("\nuse Illuminate\\Support\\Str;\n"),
            None,
        )
        .unwrap();
        assert!(fix.drop_edit);
        assert_eq!(fix.insert.as_deref(), Some("\\Illuminate\\Support\\Str()$0"));
    }

    #[test]
    fn alias_already_bound_inserts_the_bound_alias() {
        // (c)
        let fix = class_fix(
            "<?php\nnamespace App;\nuse Illuminate\\Support\\Str as SupportStr;\nclass C {}\n",
            "Str()$0",
            Some("\nuse Illuminate\\Support\\Str;\n"),
            None,
        )
        .unwrap();
        assert!(fix.drop_edit);
        assert_eq!(fix.insert.as_deref(), Some("SupportStr()$0"));
    }

    #[test]
    fn use_function_is_not_a_class_collision() {
        // (d) a function import binds in the function namespace only.
        assert!(class_fix(
            "<?php\nnamespace App;\nuse function Dotenv\\Util\\Str;\nclass C {}\n",
            "Str()$0",
            Some("\nuse Illuminate\\Support\\Str;\n"),
            None,
        )
        .is_none());
    }

    #[test]
    fn collision_match_is_case_insensitive() {
        // (e)
        let fix = class_fix(
            "<?php\nnamespace App;\nuse Dotenv\\Util\\STR;\nclass C {}\n",
            "Str()$0",
            Some("\nuse Illuminate\\Support\\Str;\n"),
            None,
        )
        .unwrap();
        assert_eq!(fix.insert.as_deref(), Some("\\Illuminate\\Support\\Str()$0"));
    }

    #[test]
    fn crlf_buffer_collision_inserts_absolute() {
        // (f)
        let fix = class_fix(
            "<?php\r\nnamespace App;\r\nuse Dotenv\\Util\\Str;\r\nclass C {}\r\n",
            "Str()$0",
            Some("\nuse Illuminate\\Support\\Str;\n"),
            None,
        )
        .unwrap();
        assert!(fix.drop_edit);
        assert_eq!(fix.insert.as_deref(), Some("\\Illuminate\\Support\\Str()$0"));
    }

    #[test]
    fn edit_less_class_row_with_wrong_binding_goes_absolute() {
        // The Race11 anomaly: bare row, no edit; `Str` would bind to
        // Illuminate's class with no error.
        let fix = class_fix(
            "<?php\nnamespace App;\nuse Illuminate\\Support\\Str;\nclass C {}\n",
            "Str",
            None,
            Some("Psy\\Util\\Str"),
        )
        .unwrap();
        assert!(!fix.drop_edit);
        assert_eq!(fix.insert.as_deref(), Some("\\Psy\\Util\\Str"));
    }

    #[test]
    fn alias_aware_server_edit_applies_as_is() {
        assert!(class_fix(
            "<?php\nnamespace App;\nuse Dotenv\\Util\\Str;\nclass C {}\n",
            "SupportStr()$0",
            Some("use Illuminate\\Support\\Str as SupportStr;\n"),
            None,
        )
        .is_none());
    }

    #[test]
    fn clean_server_edit_applies_as_is() {
        assert!(class_fix(
            "<?php\nnamespace App;\nclass C {}\n",
            "Str()$0",
            Some("\nuse Illuminate\\Support\\Str;\n"),
            None,
        )
        .is_none());
    }

    #[test]
    fn snippet_format_escapes_the_absolute_name() {
        let fix = class_import_fix(
            "<?php\nnamespace App;\nuse Dotenv\\Util\\Str;\nclass C {}\n",
            "Str()$0",
            Some("\nuse Illuminate\\Support\\Str;\n"),
            None,
            true,
        )
        .unwrap();
        assert_eq!(fix.insert.as_deref(), Some("\\\\Illuminate\\\\Support\\\\Str()$0"));
    }

    #[test]
    fn ambiguous_header_falls_back_to_absolute() {
        let fix = class_fix(
            "<?php\nnamespace A;\nnamespace B;\nclass C {}\n",
            "Str()$0",
            Some("\nuse Illuminate\\Support\\Str;\n"),
            None,
        )
        .unwrap();
        assert!(fix.drop_edit);
        assert_eq!(fix.insert.as_deref(), Some("\\Illuminate\\Support\\Str()$0"));
    }

    #[test]
    fn edit_disagreeing_with_row_identity_goes_absolute() {
        let fix = class_fix(
            "<?php\nnamespace App;\nclass C {}\n",
            "Str()$0",
            Some("\nuse Other\\Str;\n"),
            Some("Illuminate\\Support\\Str"),
        )
        .unwrap();
        assert!(fix.drop_edit);
        assert_eq!(fix.insert.as_deref(), Some("\\Illuminate\\Support\\Str()$0"));
    }

    /// The recorded PHPantom 1.0.0 probe pair (probe_psy_standalone.py):
    /// the listed Psy\Util\Str row is alias-aware; its resolve response is
    /// the WRONG symbol (Illuminate) with a bare insert and no edits.
    const PSY_BUFFER: &str = "<?php\nnamespace App;\nuse Illuminate\\Support\\Str;\nclass PsyProbe {\n    public function first(): void {\n        Str::make();\n    }\n    public function second(): void {\n        new St\n    }\n}\n";

    fn psy_listed_row() -> CompletionItem {
        let mut item = CompletionItem::default();
        item.label = "Str".to_string();
        item.kind = Some(lsp_types::CompletionItemKind::CLASS);
        item.detail = Some("Psy\\Util\\Str".to_string());
        item.insert_text = Some("UtilStr()$0".to_string());
        item.insert_text_format = Some(InsertTextFormat::SNIPPET);
        item.additional_text_edits = Some(vec![lsp_types::TextEdit::new(
            lsp_types::Range::default(),
            "use Psy\\Util\\Str as UtilStr;\n".to_string(),
        )]);
        item.data = Some(serde_json::json!({
            "c": "", "m": "Psy\\Util\\Str", "k": "class",
            "u": "file:///probe/PsyProbe.php"
        }));
        item
    }

    fn psy_resolved_row() -> CompletionItem {
        let mut item = CompletionItem::default();
        item.label = "Str".to_string();
        item.detail = Some("Illuminate\\Support\\Str".to_string());
        item.insert_text = Some("Str()$0".to_string());
        item.insert_text_format = Some(InsertTextFormat::SNIPPET);
        item.documentation =
            Some(lsp_types::Documentation::String("docs".to_string()));
        item
    }

    #[test]
    fn resolve_merge_keeps_the_listed_row_identity_and_edits() {
        let merged = merge_resolved_item(&psy_listed_row(), psy_resolved_row());
        // Insert, edits, detail and data stay the LISTED row's.
        assert_eq!(merged.insert_text.as_deref(), Some("UtilStr()$0"));
        assert_eq!(merged.detail.as_deref(), Some("Psy\\Util\\Str"));
        assert_eq!(
            merged.additional_text_edits.as_ref().map(|e| e.len()),
            Some(1)
        );
        assert_eq!(
            merged
                .data
                .as_ref()
                .and_then(|d| d.get("m"))
                .and_then(serde_json::Value::as_str),
            Some("Psy\\Util\\Str")
        );
        // The resolved detail names a DIFFERENT class, so its
        // documentation is dropped too: it describes the wrong symbol.
        assert!(merged.documentation.is_none());
        // When the resolved detail confirms the same class, docs enrich.
        let mut matching = psy_resolved_row();
        matching.detail = Some("Psy\\Util\\Str".to_string());
        let merged = merge_resolved_item(&psy_listed_row(), matching);
        assert!(matches!(
            merged.documentation,
            Some(lsp_types::Documentation::String(_))
        ));
        // The merged row passes the apply-time guard unchanged.
        let guarded =
            guard_class_item(&merged, CompletionSource::Lsp, false, PSY_BUFFER);
        assert_eq!(guarded.insert_text.as_deref(), Some("UtilStr()$0"));
        assert_eq!(
            guarded.additional_text_edits.as_ref().map(|e| e.len()),
            Some(1)
        );
    }

    #[test]
    fn resolve_merge_adopts_resolved_edits_for_other_rows() {
        // Non-class row: resolve is the legitimate lazy source of edits
        // (rust-analyzer / typescript-language-server style).
        let mut listed = CompletionItem::default();
        listed.label = "make".to_string();
        listed.kind = Some(lsp_types::CompletionItemKind::METHOD);
        let mut resolved = listed.clone();
        resolved.text_edit = Some(CompletionTextEdit::Edit(lsp_types::TextEdit::new(
            lsp_types::Range::default(),
            "make()".to_string(),
        )));
        resolved.additional_text_edits = Some(vec![lsp_types::TextEdit::new(
            lsp_types::Range::default(),
            "use Psy\\Util\\Str;\n".to_string(),
        )]);
        let merged = merge_resolved_item(&listed, resolved);
        assert_eq!(
            merged.additional_text_edits.as_ref().map(|e| e.len()),
            Some(1)
        );
        assert!(matches!(merged.text_edit, Some(CompletionTextEdit::Edit(_))));
        // A class-kind row WITHOUT the PHPantom data.m marker also follows
        // the resolved item.
        let mut listed = CompletionItem::default();
        listed.label = "Str".to_string();
        listed.kind = Some(lsp_types::CompletionItemKind::CLASS);
        let mut resolved = listed.clone();
        resolved.additional_text_edits = Some(vec![lsp_types::TextEdit::new(
            lsp_types::Range::default(),
            "use Vendor\\Package\\Str;\n".to_string(),
        )]);
        let merged = merge_resolved_item(&listed, resolved);
        assert_eq!(
            merged.additional_text_edits.unwrap()[0].new_text,
            "use Vendor\\Package\\Str;\n"
        );
    }

    #[test]
    fn resolve_merge_restores_listed_edits_when_resolve_returns_bare() {
        let mut listed = CompletionItem::default();
        listed.label = "make".to_string();
        listed.kind = Some(lsp_types::CompletionItemKind::METHOD);
        listed.additional_text_edits = Some(vec![lsp_types::TextEdit::new(
            lsp_types::Range::default(),
            "use A\\B;\n".to_string(),
        )]);
        let mut resolved = CompletionItem::default();
        resolved.label = "make".to_string();
        let merged = merge_resolved_item(&listed, resolved);
        assert_eq!(
            merged.additional_text_edits.unwrap()[0].new_text,
            "use A\\B;\n"
        );
    }

    #[test]
    fn guard_item_fixes_the_anomaly_shape() {
        // The old wholesale-merge shape: the listed alias edit with the
        // resolved bare insert.
        let mut bad = psy_listed_row();
        bad.insert_text = Some("Str()$0".to_string());
        let guarded =
            guard_class_item(&bad, CompletionSource::Lsp, false, PSY_BUFFER);
        assert!(guarded.additional_text_edits.is_none());
        assert_eq!(
            guarded.insert_text.as_deref(),
            Some("\\\\Psy\\\\Util\\\\Str()$0")
        );
    }

    #[test]
    fn guard_item_insert_always_resolves_to_the_row_class() {
        // Post-condition, all four shapes: after the guard, the insert's
        // leading name must resolve to the row's own FQCN (data.m) in the
        // current buffer, counting a surviving use edit as applied. This
        // replaces the stricter "a dropped edit implies an absolute
        // insert" rule, which was wrong for case (a): when the buffer
        // already imports the row's class, the duplicate edit MUST be
        // dropped (a repeated `use` is a PHP fatal) and the short insert
        // is correct because the name already binds the right class.
        let mut anomaly = psy_listed_row();
        anomaly.insert_text = Some("Str()$0".to_string());
        let mut stale_plain = psy_listed_row();
        stale_plain.detail = Some("Illuminate\\Support\\Str".to_string());
        stale_plain.insert_text = Some("Str()$0".to_string());
        stale_plain.additional_text_edits = Some(vec![lsp_types::TextEdit::new(
            lsp_types::Range::default(),
            "use Illuminate\\Support\\Str;\n".to_string(),
        )]);
        stale_plain.data = Some(serde_json::json!({
            "c": "", "m": "Illuminate\\Support\\Str", "k": "class",
            "u": "file:///probe/PsyProbe.php"
        }));
        let mut edit_less = psy_listed_row();
        edit_less.insert_text = Some("Str()$0".to_string());
        edit_less.additional_text_edits = None;
        let consistent = psy_listed_row();
        let cases = [
            ("anomaly", anomaly),
            ("stale-plain", stale_plain),
            ("edit-less", edit_less),
            ("consistent", consistent),
        ];
        let mut guarded_inserts: Vec<(&str, String)> = Vec::new();
        for (case, item) in cases {
            let guarded =
                guard_class_item(&item, CompletionSource::Lsp, false, PSY_BUFFER);
            let insert = guarded
                .text_edit
                .as_ref()
                .map(|te| match te {
                    CompletionTextEdit::Edit(e) => e.new_text.clone(),
                    CompletionTextEdit::InsertAndReplace(e) => e.new_text.clone(),
                })
                .or_else(|| guarded.insert_text.clone())
                .unwrap_or_else(|| guarded.label.clone());
            let hint = guarded
                .data
                .as_ref()
                .and_then(|d| d.get("m"))
                .and_then(serde_json::Value::as_str)
                .expect("guarded class rows carry data.m");
            let extra = guarded.additional_text_edits.as_ref().and_then(|edits| {
                edits.iter().find_map(|e| match parse_use_edit(&e.new_text) {
                    Some(UseEdit::ClassImport(fq, alias)) => Some((fq, alias)),
                    _ => None,
                })
            });
            // Snippet rows carry escaped backslashes (a doubled backslash
            // renders as one); resolve models PHP source text, so unescape
            // before splitting. The escaped form itself is asserted below:
            // it is what the editor must insert through the snippet
            // parser, which drops lone backslashes.
            let name_source =
                if guarded.insert_text_format == Some(InsertTextFormat::SNIPPET) {
                    insert.replace("\\\\", "\\")
                } else {
                    insert.clone()
                };
            let (name, _) = split_leading_name(&name_source);
            let resolved = ImportContext::parse(PSY_BUFFER).resolve(
                name,
                extra.as_ref()
                    .map(|(fq, alias)| (fq.as_str(), alias.as_str())),
            );
            assert!(
                resolved
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case(hint.trim_start_matches('\\'))),
                "case {case}: guarded insert `{insert}` resolves to {resolved:?}, not the row's {hint}"
            );
            guarded_inserts.push((case, insert));
        }
        // The anomaly and edit-less shapes must come out absolute.
        for (case, insert) in &guarded_inserts {
            if *case == "anomaly" || *case == "edit-less" {
                assert_eq!(
                    insert.as_str(),
                    "\\\\Psy\\\\Util\\\\Str()$0",
                    "case {case}: expected the absolute fallback"
                );
            }
        }
    }

    #[test]
    fn guard_item_rewrites_insert_and_replace_text_edits() {
        let mut item = psy_listed_row();
        item.insert_text = None;
        item.additional_text_edits = None;
        item.text_edit = Some(CompletionTextEdit::InsertAndReplace(
            lsp_types::InsertReplaceEdit {
                new_text: "Str()$0".to_string(),
                insert: lsp_types::Range::default(),
                replace: lsp_types::Range::default(),
            },
        ));
        let guarded =
            guard_class_item(&item, CompletionSource::Lsp, false, PSY_BUFFER);
        // insert_text must NOT be set: text_edit has apply precedence.
        assert!(guarded.insert_text.is_none());
        let Some(CompletionTextEdit::InsertAndReplace(edit)) = guarded.text_edit
        else {
            panic!("text_edit variant changed");
        };
        assert_eq!(edit.new_text, "\\\\Psy\\\\Util\\\\Str()$0");
    }

    #[test]
    fn guard_item_logs_the_fix_at_info_level() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        // The Race11 anomaly row: edit-less, `Str` bound to Illuminate.
        let mut item = psy_resolved_row();
        item.data = Some(serde_json::json!({
            "c": "", "m": "Psy\\Util\\Str", "k": "class",
            "u": "file:///probe/PsyProbe.php"
        }));
        let capture = Capture::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .without_time()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let dispatch = tracing::Dispatch::new(subscriber);
        let guarded = tracing::dispatch::with_default(&dispatch, || {
            guard_class_item(&item, CompletionSource::Lsp, false, PSY_BUFFER)
        });
        assert_eq!(
            guarded.insert_text.as_deref(),
            Some("\\\\Psy\\\\Util\\\\Str()$0")
        );
        let captured = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(
            captured.contains("completion class-row fix"),
            "expected the info-level fix line, captured: {captured}"
        );
    }

    #[test]
    fn guard_item_skips_non_lsp_sources_projections_and_non_class_rows() {
        let mut bad = psy_listed_row();
        bad.insert_text = Some("Str()$0".to_string());
        for (source, projected) in [
            (CompletionSource::Native, false),
            (CompletionSource::Lsp, true),
        ] {
            let guarded = guard_class_item(&bad, source, projected, PSY_BUFFER);
            assert_eq!(guarded.insert_text.as_deref(), Some("Str()$0"));
            assert_eq!(
                guarded.additional_text_edits.as_ref().map(|e| e.len()),
                Some(1)
            );
        }
        let mut non_class = psy_listed_row();
        non_class.kind = Some(lsp_types::CompletionItemKind::METHOD);
        non_class.data = None;
        non_class.insert_text = Some("Str()$0".to_string());
        let guarded =
            guard_class_item(&non_class, CompletionSource::Lsp, false, PSY_BUFFER);
        assert_eq!(guarded.insert_text.as_deref(), Some("Str()$0"));
    }

    #[test]
    fn second_request_in_the_same_session_after_an_edit_above_is_refused() {
        // The session is kept across requests (same offset and path), so
        // the SAME snapshot gates every item the session serves, from the
        // first response and from a second request after the edit.
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let first_request_ends = use_edit_ends(&buffer);
        insert(&mut buffer, 0, "// lead\n");
        assert_eq!(
            accept_gate(
                CompletionSource::Lsp,
                false,
                false,
                Some(snap),
                &buffer,
                &first_request_ends
            ),
            AcceptGate::RefuseReRequest
        );
        // The refusal starts a new session: its fresh snapshot applies
        // edits at the current positions again (the use line moved down).
        let snap2 = RevSnapshot::capture(&buffer, buffer.len());
        let ends2 = vec![buffer.offset_of_line(3)];
        assert_eq!(
            accept_gate(CompletionSource::Lsp, false, false, Some(snap2), &buffer, &ends2),
            AcceptGate::Apply
        );
    }
    #[test]
    fn resolve_callback_refuses_edits_that_arrive_only_on_resolve() {
        // The listed item carried no edits, so the accept path had nothing
        // to refuse; the resolved item brings the import edit (positions in
        // request-time coordinates) and is gated against the same snapshot.
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let resolved_ends = use_edit_ends(&buffer);
        insert(&mut buffer, 0, "// lead\n");
        assert_eq!(
            accept_gate(CompletionSource::Lsp, false, false, Some(snap), &buffer, &[]),
            AcceptGate::Apply
        );
        assert_eq!(
            accept_gate(
                CompletionSource::Lsp,
                false,
                false,
                Some(snap),
                &buffer,
                &resolved_ends
            ),
            AcceptGate::RefuseReRequest
        );
    }
    #[test]
    fn recorded_use_edit_lands_at_line_start_with_its_blank_line() {
        // The recorded PHPantom edit: "\nuse App\\User;\n" inserted at
        // line 2, col 0. The gate treats an edit ending at/before the
        // cursor's line start as valid, and applying it keeps one blank
        // line between the namespace and the use block.
        let mut buffer = Buffer::new(TEXT);
        let snap = RevSnapshot::capture(&buffer, buffer.len());
        let at = buffer.offset_of_line(2);
        assert!(snap.edits_still_valid(&buffer, &[at]));
        insert(&mut buffer, at, "\nuse App\\User;\n");
        assert_eq!(
            buffer.to_string(),
            "<?php\nnamespace App;\n\nuse App\\User;\n\nMail::"
        );
    }
}

#[cfg(test)]
mod rev_snapshot_timing {
    use super::*;
    use lapce_core::buffer::{rope_text::RopeText, Buffer};

    fn time(label: &str, text: String) {
        let buffer = Buffer::new(&text);
        let cursor = buffer.len();
        let runs = 200;
        let start = std::time::Instant::now();
        let mut sink = 0u64;
        for _ in 0..runs {
            sink ^= RevSnapshot::capture(&buffer, cursor).prefix_hash;
        }
        let per_call = start.elapsed().as_secs_f64() * 1000.0 / runs as f64;
        println!(
            "rev snapshot capture: {label}: {} bytes, {per_call:.3} ms/call (sink {sink})",
            text.len()
        );
    }

    /// On demand: `cargo test -p lapce-app --release rev_snapshot_timing -- --ignored --nocapture`
    /// Budget from review: about 1 ms per call. Measured by the host on a
    /// loaded machine: 0.40 ms (1 MiB single line), 0.58 ms (50k lines).
    #[test]
    #[ignore = "timing measurement, run on demand"]
    fn prefix_hash_cost_on_large_buffers() {
        // The cursor sits on the last line, so the whole text above is hashed.
        time("1 MiB single line", format!("{}\n$x = Us", "a".repeat(1024 * 1024)));
        time(
            "50k lines",
            format!("{}$x = Us", "<?php // line of ordinary php code;\n".repeat(50_000)),
        );
    }
}
