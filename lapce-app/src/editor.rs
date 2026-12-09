use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    str::FromStr,
    sync::Arc,
    time::Duration,
};

use floem::{
    ViewId,
    action::{TimerToken, exec_after, show_context_menu},
    ext_event::create_ext_action,
    keyboard::Modifiers,
    kurbo::{Point, Rect, Vec2},
    menu::{Menu, MenuItem},
    pointer::{MouseButton, PointerInputEvent, PointerMoveEvent},
    prelude::SignalTrack,
    reactive::{
        ReadSignal, RwSignal, Scope, SignalGet, SignalUpdate, SignalWith, batch,
        use_context,
    },
    views::editor::{
        Editor,
        command::CommandExecuted,
        id::EditorId,
        movement,
        text::Document,
        view::{
            DiffSection, DiffSectionKind, LineInfo, ScreenLines, ScreenLinesBase,
        },
        visual_line::{ConfigId, Lines, TextLayoutProvider, VLine, VLineInfo},
    },
};
use itertools::Itertools;
use lapce_core::{
    buffer::{
        InvalLines,
        diff::DiffLines,
        rope_text::{RopeText, RopeTextVal},
    },
    command::{
        EditCommand, FocusCommand, MotionModeCommand, MultiSelectionCommand,
        ScrollCommand,
    },
    cursor::{Cursor, CursorMode},
    editor::EditType,
    mode::{Mode, MotionMode},
    rope_text_pos::RopeTextPosition,
    selection::{InsertDrift, SelRegion, Selection},
};
use lapce_rpc::{buffer::BufferId, plugin::PluginId, proxy::ProxyResponse};
use lapce_xi_rope::{Rope, RopeDelta, Transformer, spans::Spans};
use lsp_types::{
    CodeActionResponse, CompletionItem, CompletionTextEdit, GotoDefinitionResponse,
    HoverContents, InlayHint, InlayHintLabel, InlineCompletionTriggerKind, Location,
    MarkedString, MarkupKind, Range, TextEdit,
};
use nucleo::Utf32Str;
use serde::{Deserialize, Serialize};
use view::StickyHeaderInfo;

use self::{
    diff::DiffInfo,
    location::{EditorLocation, EditorPosition},
};
use crate::{
    command::{CommandKind, InternalCommand, LapceCommand, LapceWorkbenchCommand},
    completion::CompletionStatus,
    config::LapceConfig,
    db::LapceDb,
    doc::{Doc, DocContent, DocumentHighlight},
    editor_tab::EditorTabChild,
    id::{DiffEditorId, EditorTabId},
    inline_completion::{EditHistory, InlineCompletionItem, InlineCompletionStatus},
    keypress::{KeyPressFocus, condition::Condition},
    lsp::path_from_url,
    main_split::{Editors, MainSplitData, SplitDirection, SplitMoveDirection},
    markdown::{
        MarkdownContent, from_marked_string, from_plaintext, parse_markdown,
    },
    panel::{
        call_hierarchy_view::CallHierarchyItemData,
        implementation_view::{init_implementation_root, map_to_location},
        kind::PanelKind,
    },
    snippet::Snippet,
    tracing::*,
    window_tab::{CommonData, Focus, WindowTabData},
};

pub mod diff;
pub mod gutter;
pub mod location;
pub mod view;

#[derive(Clone, Debug)]
pub enum InlineFindDirection {
    Left,
    Right,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EditorInfo {
    pub content: DocContent,
    pub unsaved: Option<String>,
    pub offset: usize,
    pub scroll_offset: (f64, f64),
    pub confirmed: Option<bool>,
}

impl EditorInfo {
    pub fn to_data(
        &self,
        data: MainSplitData,
        editor_tab_id: EditorTabId,
    ) -> EditorId {
        let editors = &data.editors;
        let common = data.common.clone();
        match &self.content {
            DocContent::File { path, .. } => {
                let (doc, new_doc) =
                    data.get_doc(path.clone(), self.unsaved.clone());
                let editor = editors.make_from_doc(
                    data.scope,
                    doc,
                    Some(editor_tab_id),
                    None,
                    self.confirmed
                        .map(|confirmed| data.scope.create_rw_signal(confirmed)),
                    common,
                );
                editor.go_to_location(
                    EditorLocation {
                        path: path.clone(),
                        position: Some(EditorPosition::Offset(self.offset)),
                        scroll_offset: Some(Vec2::new(
                            self.scroll_offset.0,
                            self.scroll_offset.1,
                        )),
                        ignore_unconfirmed: false,
                        same_editor_tab: false,
                    },
                    new_doc,
                    None,
                );

                editor.id()
            }
            DocContent::Local => editors.new_local(data.scope, common),
            DocContent::History(_) => editors.new_local(data.scope, common),
            DocContent::Scratch {
                name, read_only, ..
            } => {
                let doc = data
                    .scratch_docs
                    .try_update(|scratch_docs| {
                        if let Some(doc) = scratch_docs.get(name) {
                            return doc.clone();
                        }
                        let content = DocContent::Scratch {
                            id: BufferId::next(),
                            name: name.to_string(),
                            read_only: *read_only,
                        };
                        let doc = Doc::new_content(
                            data.scope,
                            content,
                            data.editors,
                            data.common.clone(),
                        );
                        let doc = Rc::new(doc);
                        if let Some(unsaved) = &self.unsaved {
                            doc.reload(Rope::from(unsaved), false);
                        }
                        scratch_docs.insert(name.to_string(), doc.clone());
                        doc
                    })
                    .unwrap();

                editors.new_from_doc(
                    data.scope,
                    doc,
                    Some(editor_tab_id),
                    None,
                    None,
                    common,
                )
            }
        }
    }
}

#[derive(Clone)]
pub enum EditorViewKind {
    Normal,
    Diff(DiffInfo),
}

impl EditorViewKind {
    pub fn is_normal(&self) -> bool {
        matches!(self, EditorViewKind::Normal)
    }
}

/// Reject ambiguous completion batches before any source buffer is changed.
fn projection_completion_disjoint(
    ranges: impl IntoIterator<Item = lsp_types::Range>,
) -> bool {
    let mut ranges: Vec<_> = ranges.into_iter().collect();
    ranges.sort_by_key(|range| {
        (
            range.start.line,
            range.start.character,
            range.end.line,
            range.end.character,
        )
    });
    ranges.iter().all(|range| range.start <= range.end)
        && ranges.windows(2).all(|pair| {
            let left = pair[0];
            let right = pair[1];
            left.end < right.start
                || (left.end == right.start
                    && left.start != left.end
                    && right.start != right.end)
        })
}

#[cfg(test)]
mod projection_disjoint_completion_tests {
    use super::projection_completion_disjoint;
    use lsp_types::{Position, Range};
    fn r(start: u32, end: u32) -> Range {
        Range::new(Position::new(4, start), Position::new(4, end))
    }
    #[test]
    fn projection_disjoint_completion_accepts_adjacent_and_unsorted() {
        assert!(projection_completion_disjoint([r(9, 12), r(3, 6), r(6, 9)]));
        assert!(projection_completion_disjoint([r(3, 3), r(4, 5)]));
    }
    #[test]
    fn projection_disjoint_completion_refuses_overlap_duplicate_or_containment() {
        for ranges in [
            [r(3, 6), r(5, 9)],
            [r(3, 6), r(3, 6)],
            [r(3, 9), r(4, 6)],
            [r(3, 3), r(3, 3)],
            [r(3, 6), r(6, 6)],
            [r(3, 3), r(3, 6)],
            [r(6, 3), r(9, 12)],
        ] {
            assert!(!projection_completion_disjoint(ranges));
        }
    }
    #[test]
    fn projection_disjoint_completion_compares_lines_before_columns() {
        let mut other = r(0, 1);
        other.start.line = 5;
        other.end.line = 5;
        assert!(projection_completion_disjoint([r(3, 9), other]));
    }
}

/// A primary completion edit is a single-line range containing the request.
fn projection_completion_primary_range(
    range: lsp_types::Range,
    caret: lsp_types::Position,
) -> bool {
    range.start.line == caret.line
        && range.end.line == caret.line
        && range.start.character <= caret.character
        && caret.character <= range.end.character
}

#[cfg(test)]
mod projection_primary_range_tests {
    use super::projection_completion_primary_range;
    use lsp_types::{Position, Range};
    fn p(line: u32, col: u32) -> Position {
        Position::new(line, col)
    }
    #[test]
    fn projection_primary_range_accepts_exact_suffix_and_empty() {
        assert!(projection_completion_primary_range(
            Range::new(p(12, 3), p(12, 6)),
            p(12, 4)
        ));
        assert!(projection_completion_primary_range(
            Range::new(p(12, 4), p(12, 4)),
            p(12, 4)
        ));
    }
    #[test]
    fn projection_primary_range_refuses_reversed_multiline_or_remote() {
        for range in [
            Range::new(p(12, 5), p(12, 3)),
            Range::new(p(11, 3), p(12, 5)),
            Range::new(p(12, 3), p(13, 5)),
            Range::new(p(12, 5), p(12, 6)),
        ] {
            assert!(!projection_completion_primary_range(range, p(12, 4)));
        }
    }
}

/// Excerpts use the editor's replace-word acceptance behavior. A server's
/// insert/replace pair must still satisfy both LSP ranges before mapping.
fn projection_completion_replace_edit(
    edit: &lsp_types::InsertReplaceEdit,
    caret: lsp_types::Position,
) -> Option<lsp_types::TextEdit> {
    let insert = edit.insert;
    let replace = edit.replace;
    (insert.start == replace.start
        && insert.start.line == insert.end.line
        && replace.start.line == replace.end.line
        && insert.start.line == caret.line
        && insert.start.character <= caret.character
        && caret.character <= insert.end.character
        && insert.end.character <= replace.end.character)
        .then(|| lsp_types::TextEdit::new(replace, edit.new_text.clone()))
}

#[cfg(test)]
mod projection_insert_replace_tests {
    use super::projection_completion_replace_edit;
    use lsp_types::{InsertReplaceEdit, Position, Range};
    fn pos(character: u32) -> Position {
        Position::new(12342, character)
    }
    fn edit() -> InsertReplaceEdit {
        InsertReplaceEdit {
            new_text: "replacement".into(),
            insert: Range::new(pos(9), pos(12)),
            replace: Range::new(pos(9), pos(15)),
        }
    }
    #[test]
    fn projection_insert_replace_accepts_canonical_prefix_and_preserves_text() {
        let edit = edit();
        let mapped = projection_completion_replace_edit(&edit, pos(12)).unwrap();
        assert_eq!(mapped.range, edit.replace);
        assert_eq!(mapped.new_text, "replacement");
        assert!(projection_completion_replace_edit(&edit, pos(9)).is_some());
    }
    #[test]
    fn projection_insert_replace_accepts_equal_and_empty_ranges() {
        let mut edit = edit();
        edit.replace = edit.insert;
        assert!(projection_completion_replace_edit(&edit, pos(12)).is_some());
        edit.insert = Range::new(pos(9), pos(9));
        edit.replace = edit.insert;
        assert!(projection_completion_replace_edit(&edit, pos(9)).is_some());
    }
    #[test]
    fn projection_insert_replace_refuses_malformed_pairs() {
        let base = edit();
        for variant in 0..5 {
            let mut edit = base.clone();
            match variant {
                0 => edit.replace.start = pos(8),
                1 => edit.insert.end = pos(16),
                2 => edit.insert.end.line += 1,
                3 => edit.replace.end.line += 1,
                _ => edit.insert.end = pos(8),
            }
            assert!(
                projection_completion_replace_edit(&edit, pos(12)).is_none(),
                "variant {variant}"
            );
        }
    }
    #[test]
    fn projection_insert_replace_refuses_caret_outside_insert() {
        for caret in [pos(8), pos(13), Position::new(4, 12)] {
            assert!(projection_completion_replace_edit(&edit(), caret).is_none());
        }
    }
}

#[derive(Clone)]
pub struct OnScreenFind {
    pub active: bool,
    pub pattern: String,
    pub regions: Vec<SelRegion>,
}

pub type SnippetIndex = Vec<(usize, (usize, usize))>;

/// Shares data between cloned instances as long as the signals aren't swapped out.
#[derive(Clone, Debug)]
pub struct EditorData {
    pub scope: Scope,
    pub editor_tab_id: RwSignal<Option<EditorTabId>>,
    pub diff_editor_id: RwSignal<Option<(EditorTabId, DiffEditorId)>>,
    pub confirmed: RwSignal<bool>,
    pub snippet: RwSignal<Option<SnippetIndex>>,
    /// Linked copies of repeated snippet indices (`$1` used twice). Only
    /// meaningful while `snippet` is Some; see `sync_snippet_mirrors`.
    pub snippet_mirrors: RwSignal<SnippetIndex>,
    projection_highlights: RwSignal<Option<ProjectionHighlights>>,
    projection_highlight_active: RwSignal<bool>,
    pub inline_find: RwSignal<Option<InlineFindDirection>>,
    pub on_screen_find: RwSignal<OnScreenFind>,
    pub last_inline_find: RwSignal<Option<(InlineFindDirection, String)>>,
    pub find_focus: RwSignal<bool>,
    pub editor: Rc<Editor>,
    pub kind: RwSignal<EditorViewKind>,
    pub sticky_header_height: RwSignal<f64>,
    pub common: Rc<CommonData>,
    pub sticky_header_info: RwSignal<StickyHeaderInfo>,
    ai_generation: RwSignal<u64>,
    ai_gateway_cancel: RwSignal<Option<Arc<std::sync::atomic::AtomicBool>>>,
    /// Debounce token for automatic (Copilot-style) ghost text. A newer
    /// keystroke replaces it, so only the last typing pause fires.
    ai_auto_timer: RwSignal<TimerToken>,
    /// Bounded ring of recent edits feeding next-edit prediction.
    ai_edit_history: RwSignal<EditHistory>,
}

impl PartialEq for EditorData {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id()
    }
}

/// Word start for completion: the code boundary, extended in Blade files
/// over hyphenated snippet prefixes (`x-da`) and dotted component tag names
/// (`<x-forms.in`, `<livewire:admin.us`), over `.`-joined segments in
/// dotted-name contexts (`route('admin.us')`), and over `:`-joined
/// segments in colon-name contexts (`Artisan::call('reports:r')`) so
/// accepting a command completion replaces the whole typed name instead
/// of grafting the item onto the typed prefix (item 410). Every consumer
/// of the word start (filter input, snippet range, apply path, snippet
/// origin) uses this so the replace range and the inserted text agree.
/// Spans containing `offset`, boundary-inclusive, for the codeAction
/// request context: servers match quick fixes to the diagnostics sent
/// with the request, so the caret on a warning must send that warning.
/// The chunk scan is widened by one byte on each side because
/// `iter_chunks` over an empty `offset..offset` range yields nothing at
/// all - the request context used to go out empty every time.
pub(crate) fn containing_spans<T: Clone>(spans: &Spans<T>, offset: usize) -> Vec<T> {
    spans
        .iter_chunks(offset.saturating_sub(1)..offset + 1)
        .filter(|(iv, _)| iv.start <= offset && iv.end >= offset)
        .map(|(_, item)| item)
        .cloned()
        .collect()
}

pub(crate) fn completion_word_start(
    buffer: &lapce_core::buffer::Buffer,
    path: Option<&std::path::Path>,
    offset: usize,
) -> usize {
    let start = buffer.prev_code_boundary(offset);
    let Some(path) = path else { return start };
    if start == 0 {
        return start;
    }
    let blade = crate::builtin_snippets::snippet_language(path, "php") == "blade";
    let php = crate::project_completion::php_completion_path(path);
    if !php {
        return start;
    }
    // Native PHP FQCN/variables replace the full token, including its marker.
    // Keep member operators outside the edit range.
    let mut php_start = start;
    while php_start > 0 {
        let previous = buffer.text().prev_codepoint_offset(php_start).unwrap_or(0);
        let ch = buffer
            .slice_to_cow(previous..php_start)
            .chars()
            .next()
            .unwrap_or(' ');
        if ch == '\\' || ch == '$' || ch == '_' || ch.is_alphanumeric() {
            php_start = previous;
            if ch == '$' {
                break;
            }
        } else {
            break;
        }
    }
    if php_start < start
        && buffer.slice_to_cow(php_start..offset).contains(['\\', '$'])
    {
        return php_start;
    }
    let line_start = buffer.offset_of_line(buffer.line_of_offset(start));
    let before = buffer.slice_to_cow(line_start..start);
    // In a Blade component tag name the marker (`<x-` / `<livewire:`) stays
    // outside the word; in a quoted helper call (`route('admin.us')`) the
    // whole dotted name is the word; elsewhere in Blade a hyphenated
    // prefix (`x-da`, `wire-ta`) is one word.
    let ext = if blade && crate::builtin_snippets::tag_name_context(&before) {
        crate::builtin_snippets::tag_name_word_len(&before)
    } else {
        let before_cursor = buffer.slice_to_cow(line_start..offset);
        if crate::project_completion::colon_name_context(&before_cursor) {
            crate::project_completion::colon_word_len(&before)
        } else if crate::project_completion::dotted_name_context(&before_cursor) {
            crate::project_completion::dotted_word_len(&before)
        } else {
            let extension = crate::builtin_snippets::hyphen_word_len(&before);
            let full = buffer.slice_to_cow(start.saturating_sub(extension)..offset);
            if blade || full.starts_with("lv-") || full.starts_with("lw-") {
                extension
            } else {
                0
            }
        }
    };
    start - ext
}

/// Where a completion edit (and its snippet tab stops) begins: the earlier
/// of the word start and the edit range start. The tab stops are positioned
/// relative to this offset, so it must be the real start of the replaced text.
pub(crate) fn snippet_origin(word_start: usize, edit_start: usize) -> usize {
    word_start.min(edit_start)
}

/// Ranges of mirrors whose text differs from the active stop `(start, end)`,
/// plus that text. Mirrors that overlap the stop or lie outside `all` are
/// skipped. Pure, so the linking rule is unit-testable.
pub(crate) fn plan_mirror_edits(
    all: &str,
    tab: usize,
    (start, end): (usize, usize),
    mirrors: &[(usize, (usize, usize))],
) -> (String, Vec<(usize, usize)>) {
    let Some(text) = all.get(start..end) else {
        return (String::new(), Vec::new());
    };
    let mut edits = Vec::new();
    for (n, (a, b)) in mirrors {
        if *n != tab || a > b || *a < end && *b > start {
            continue;
        }
        match all.get(*a..*b) {
            Some(current) if current != text => edits.push((*a, *b)),
            _ => {}
        }
    }
    (text.to_owned(), edits)
}

/// Clamp snippet tab stops to a buffer of `len` bytes.
pub(crate) fn clamp_snippet_tabs(
    tabs: Vec<(usize, (usize, usize))>,
    len: usize,
) -> Vec<(usize, (usize, usize))> {
    tabs.into_iter()
        .map(|(n, (a, b))| (n, (a.min(len), b.min(len))))
        .collect()
}

#[cfg(test)]
mod completion_word_start_tests {
    use super::completion_word_start;
    use lapce_core::buffer::Buffer;
    use std::path::Path;

    fn php() -> Option<&'static Path> {
        Some(Path::new("probe.php"))
    }

    #[test]
    fn mirrors_copy_the_active_stop_and_skip_equal_or_other_tabs() {
        use super::plan_mirror_edits;
        // "ab" is the active $1 at 0..2; "x" at 3..4 and "ab" at 5..7 mirror it.
        let all = "ab x ab y";
        let mirrors = [(1, (3, 4)), (1, (5, 7)), (2, (8, 9))];
        let (text, edits) = plan_mirror_edits(all, 1, (0, 2), &mirrors);
        assert_eq!(text, "ab");
        assert_eq!(edits, vec![(3, 4)]);
        // Empty active stop clears differing mirrors.
        let (text, edits) = plan_mirror_edits("  x", 1, (0, 0), &[(1, (2, 3))]);
        assert_eq!((text.as_str(), edits), ("", vec![(2, 3)]));
        // Out-of-range or non-char-boundary ranges are ignored, not panics.
        assert!(plan_mirror_edits("é", 1, (0, 1), &[]).1.is_empty());
        assert!(plan_mirror_edits("ab", 1, (0, 1), &[(1, (5, 9))]).1.is_empty());
    }

    #[test]
    fn snippet_tail_replaces_only_the_typed_prefix() {
        use lapce_core::{
            buffer::rope_text::RopeText, editor::EditType, selection::Selection,
        };
        // The no-textEdit snippet tail in apply_completion_item_to_view
        // replaces completion_word_start..next_code_boundary. With
        // `ma| foo` the range is only `ma`: the text after the cursor is
        // untouched (the end must not swallow the next token).
        let mut buffer = Buffer::new("ma foo");
        let offset = 2;
        let start = completion_word_start(&buffer, php(), offset);
        let end = buffer.next_code_boundary(offset);
        assert_eq!((start, end), (0, 2));
        buffer.edit(&[(&Selection::region(start, end), "make()")], EditType::Other);
        assert_eq!(buffer.to_string(), "make() foo");
    }

    #[test]
    fn snippet_tail_after_a_member_operator_inserts_in_place() {
        use lapce_core::{
            buffer::rope_text::RopeText, editor::EditType, selection::Selection,
        };
        // `Mail::|` with nothing typed after the operator: the replace range
        // is empty, the receiver stays put, the member lands after it.
        let mut buffer = Buffer::new("Mail:: bar");
        let offset = 6;
        let start = completion_word_start(&buffer, php(), offset);
        let end = buffer.next_code_boundary(offset);
        assert_eq!((start, end), (6, 6));
        buffer.edit(&[(&Selection::region(start, end), "make()")], EditType::Other);
        assert_eq!(buffer.to_string(), "Mail::make() bar");
    }

    #[test]
    fn blade_name_ranges_follow_case_insensitive_language_routing() {
        for name in ["view.blade.php", "VIEW.BLADE.PHP", "view.Blade.Php"] {
            for (text, expected) in [("<x-forms.in", 3), ("<div wire-ta", 5)] {
                let b = Buffer::new(text);
                assert_eq!(
                    completion_word_start(&b, Some(Path::new(name)), text.len()),
                    expected,
                    "{name}: {text}"
                );
            }
        }
    }

    #[test]
    fn colon_context_covers_the_whole_typed_name() {
        // The item 410 hybrid: accepting with `reports:r` typed must
        // replace from the content start (index 15, right after the
        // opening quote at 14), not just the `r` segment. Caret after
        // the colon (23, before the final `r`) and after the final
        // `r` (24) both cover the whole typed name.
        let b = Buffer::new("Artisan::call('reports:r')");
        assert_eq!(completion_word_start(&b, php(), 23), 15);
        assert_eq!(completion_word_start(&b, php(), 24), 15);
    }

    #[test]
    fn php_cli_whole_name_ranges_match_the_offering_gate() {
        let command = Buffer::new("Artisan::call('reports:r')");
        let config = Buffer::new("config('app.na')");
        for name in [
            "artisan",
            "project/artisan",
            "bin/console",
            "project/bin/console",
            "probe.php",
            "view.blade.php",
        ] {
            let path = Some(Path::new(name));
            assert_eq!(completion_word_start(&command, path, 24), 15, "{name}");
            assert_eq!(completion_word_start(&config, path, 14), 8, "{name}");
        }
        for name in ["console", "scripts/console", "ARTISAN", "notes.txt"] {
            let path = Some(Path::new(name));
            assert_eq!(completion_word_start(&command, path, 24), 23, "{name}");
            assert_eq!(completion_word_start(&config, path, 14), 12, "{name}");
        }
    }

    #[test]
    fn php_variable_and_unicode_qualified_ranges() {
        for (source, expected) in [
            ("<?php $na", 6),
            ("<?php new \\Über\\Mo", 10),
            ("<?php $x->na", 10),
        ] {
            let buffer = Buffer::new(source);
            assert_eq!(
                completion_word_start(&buffer, php(), source.len()),
                expected,
                "{source}"
            );
        }
    }
    #[test]
    fn colon_context_without_colon_stays_at_the_boundary() {
        let b = Buffer::new("Artisan::call('re')");
        assert_eq!(completion_word_start(&b, php(), 17), 15);
    }

    #[test]
    fn dotted_context_is_unchanged() {
        let b = Buffer::new("route('admin.us')");
        assert_eq!(completion_word_start(&b, php(), 15), 7);
    }

    #[test]
    fn php_snippet_prefix_replaces_all_hyphenated_segments() {
        for prefix in ["lw-component", "lv-livewire-component", "lv-route-get"] {
            let text = format!("    {prefix}");
            let b = Buffer::new(&text);
            assert_eq!(completion_word_start(&b, php(), text.len()), 4, "{prefix}");
        }
        let b = Buffer::new("value-other");
        assert_eq!(completion_word_start(&b, php(), 11), 6);
    }

    #[test]
    fn plain_code_and_non_php_keep_the_code_boundary() {
        let b = Buffer::new("let repo = re");
        assert_eq!(completion_word_start(&b, php(), 13), 11);
        // Non-PHP: no colon extension, the boundary is the last
        // segment's start (23, before the final `r` at index 23).
        let b = Buffer::new("Artisan::call('reports:r')");
        let txt = Some(Path::new("probe.txt"));
        assert_eq!(completion_word_start(&b, txt, 24), 23);
    }
}

#[cfg(test)]
mod snippet_origin_tests {
    use super::{clamp_snippet_tabs, snippet_origin};

    #[test]
    fn origin_is_the_earlier_start() {
        // `x-d` typed: word start after the hyphen (2), item range start 0.
        assert_eq!(snippet_origin(2, 0), 0);
        assert_eq!(snippet_origin(2, 2), 2);
        assert_eq!(snippet_origin(2, 5), 2);
    }

    #[test]
    fn tab_stops_are_clamped_to_the_new_text() {
        let tabs = vec![(1, (3, 9)), (0, (20, 20))];
        assert_eq!(
            clamp_snippet_tabs(tabs, 10),
            vec![(1, (3, 9)), (0, (10, 10))]
        );
        assert!(clamp_snippet_tabs(Vec::new(), 0).is_empty());
    }
}

impl EditorData {
    fn new(
        cx: Scope,
        editor: Editor,
        editor_tab_id: Option<EditorTabId>,
        diff_editor_id: Option<(EditorTabId, DiffEditorId)>,
        confirmed: Option<RwSignal<bool>>,
        common: Rc<CommonData>,
    ) -> Self {
        let cx = cx.create_child();

        let confirmed = confirmed.unwrap_or_else(|| cx.create_rw_signal(false));
        let data = EditorData {
            scope: cx,
            editor_tab_id: cx.create_rw_signal(editor_tab_id),
            diff_editor_id: cx.create_rw_signal(diff_editor_id),
            confirmed,
            snippet: cx.create_rw_signal(None),
            snippet_mirrors: cx.create_rw_signal(Vec::new()),
            projection_highlights: cx.create_rw_signal(None),
            projection_highlight_active: cx.create_rw_signal(false),
            inline_find: cx.create_rw_signal(None),
            on_screen_find: cx.create_rw_signal(OnScreenFind {
                active: false,
                pattern: "".to_string(),
                regions: Vec::new(),
            }),
            last_inline_find: cx.create_rw_signal(None),
            find_focus: cx.create_rw_signal(false),
            editor: Rc::new(editor),
            kind: cx.create_rw_signal(EditorViewKind::Normal),
            sticky_header_height: cx.create_rw_signal(0.0),
            common,
            sticky_header_info: cx.create_rw_signal(StickyHeaderInfo::default()),
            ai_generation: cx.create_rw_signal(0),
            ai_gateway_cancel: cx.create_rw_signal(None),
            ai_auto_timer: cx.create_rw_signal(TimerToken::INVALID),
            ai_edit_history: cx.create_rw_signal(EditHistory::default()),
        };
        data.reveal_cursor_in_folds();
        let editor = data.clone();
        cx.create_effect(move |previous| {
            // Track document identity as well as its syntax. Preview-tab reuse
            // swaps the document without changing this EditorData instance.
            let doc = editor.doc_signal().get();
            let context_rev = doc.syntax.with(|s| {
                (
                    s.php_context_rev,
                    s.current_php_context().is_some_and(|p| p.analysis_ready),
                )
            });
            if previous != Some(context_rev)
                && context_rev.0 == Some(doc.rev())
                && editor.common.completion.with_untracked(|c| {
                    c.status != CompletionStatus::Inactive
                        && c.latest_editor_id == Some(editor.id())
                })
            {
                editor.update_completion(true);
            }
            context_rev
        });
        data
    }

    /// Unfold whatever hides the caret. Search, go to definition, goto line and horizontal
    /// movement can all land in folded text, and a caret that is not shown is never wanted.
    /// Fold commands move the caret to the fold header first, so they are not undone here.
    fn reveal_cursor_in_folds(&self) {
        let editor = self.clone();
        self.scope.create_effect(move |_| {
            let offset = editor.cursor().with(|c| c.offset());
            if !matches!(editor.kind.get_untracked(), EditorViewKind::Normal) {
                return;
            }
            let doc = editor.doc();
            let line = doc.buffer.with_untracked(|b| b.line_of_offset(offset));
            if doc.fold_state.with_untracked(|state| state.is_hidden(line))
                && doc.update_folds(|state| state.reveal(line))
            {
                // The lines moved, so run everything that follows the caret again.
                editor.cursor().update(|_| {});
            }
        });
    }

    /// Fold, unfold and toggle the block at the caret, or all blocks.
    fn run_fold_command(&self, cmd: &FocusCommand) {
        if !matches!(self.kind.get_untracked(), EditorViewKind::Normal) {
            return;
        }
        let doc = self.doc();
        let offset = self.cursor().get_untracked().offset();
        let line = doc.buffer.with_untracked(|b| b.line_of_offset(offset));
        let changed = doc.update_folds(|state| match cmd {
            FocusCommand::Fold => state.fold(line).is_some(),
            FocusCommand::Unfold => state.unfold(line),
            FocusCommand::ToggleFold => state.toggle(line),
            FocusCommand::FoldAll => state.fold_all(),
            FocusCommand::UnfoldAll => state.unfold_all(),
            _ => false,
        });
        if !changed {
            return;
        }
        // A caret inside newly hidden lines goes to the end of the fold header.
        let header = doc.fold_state.with_untracked(|state| {
            state.is_hidden(line).then(|| {
                let projection = state.projection();
                projection.buffer_line(projection.visible_line(line))
            })
        });
        if let Some(header) = header {
            let offset = doc
                .buffer
                .with_untracked(|b| b.line_end_offset(header, true));
            self.cursor()
                .update(|cursor| cursor.set_offset(offset, false, false));
        }
    }

    /// Create a new local editor.
    ///
    /// You should prefer calling [`Editors::make_local`] / [`Editors::new_local`] instead to
    /// register the editor.
    pub fn new_local(cx: Scope, editors: Editors, common: Rc<CommonData>) -> Self {
        Self::new_local_id(cx, EditorId::next(), editors, common)
    }

    /// Create a new local editor with the given id.
    ///
    /// You should prefer calling [`Editors::make_local`] / [`Editors::new_local`] instead to
    /// register the editor.
    pub fn new_local_id(
        cx: Scope,
        editor_id: EditorId,
        editors: Editors,
        common: Rc<CommonData>,
    ) -> Self {
        let cx = cx.create_child();
        let doc = Rc::new(Doc::new_local(cx, editors, common.clone()));
        let editor = doc.create_editor(cx, editor_id, true);
        Self::new(cx, editor, None, None, None, common)
    }

    /// Create a new editor with a specific doc.
    ///
    /// You should prefer calling [`Editors::new_editor_doc`] / [`Editors::make_from_doc`] instead.
    pub fn new_doc(
        cx: Scope,
        doc: Rc<Doc>,
        editor_tab_id: Option<EditorTabId>,
        diff_editor_id: Option<(EditorTabId, DiffEditorId)>,
        confirmed: Option<RwSignal<bool>>,
        common: Rc<CommonData>,
    ) -> Self {
        let editor = doc.create_editor(cx, EditorId::next(), false);
        Self::new(cx, editor, editor_tab_id, diff_editor_id, confirmed, common)
    }

    /// Swap out the document this editor is for
    pub fn update_doc(&self, doc: Rc<Doc>) {
        self.common.mouse_hover_timer.set(TimerToken::INVALID);
        self.common.hover.dismiss();
        let style = doc.styling();
        self.editor.update_doc(doc, Some(style));
    }

    /// Create a new editor using the same underlying [`Doc`]
    pub fn copy(
        &self,
        cx: Scope,
        editor_tab_id: Option<EditorTabId>,
        diff_editor_id: Option<(EditorTabId, DiffEditorId)>,
        confirmed: Option<RwSignal<bool>>,
    ) -> Self {
        let cx = cx.create_child();

        let confirmed = confirmed.unwrap_or_else(|| cx.create_rw_signal(true));

        let editor = Self::new_doc(
            cx,
            self.doc(),
            editor_tab_id,
            diff_editor_id,
            Some(confirmed),
            self.common.clone(),
        );
        editor.editor.cursor.set(self.editor.cursor.get_untracked());
        editor
            .editor
            .viewport
            .set(self.editor.viewport.get_untracked());
        editor.editor.scroll_to.set(Some(
            self.editor.viewport.get_untracked().origin().to_vec2(),
        ));
        editor
            .editor
            .last_movement
            .set(self.editor.last_movement.get_untracked());

        editor
    }

    pub fn id(&self) -> EditorId {
        self.editor.id()
    }

    pub fn editor_info(&self, _data: &WindowTabData) -> EditorInfo {
        let offset = self.cursor().get_untracked().offset();
        let scroll_offset = self.viewport().get_untracked().origin();
        let doc = self.doc();
        let is_pristine = doc.is_pristine();
        let unsaved = if is_pristine {
            None
        } else {
            Some(doc.buffer.with_untracked(|b| b.to_string()))
        };
        EditorInfo {
            content: self.doc().content.get_untracked(),
            unsaved,
            offset,
            scroll_offset: (scroll_offset.x, scroll_offset.y),
            confirmed: Some(self.confirmed.get_untracked()),
        }
    }

    pub fn cursor(&self) -> RwSignal<Cursor> {
        self.editor.cursor
    }

    pub fn viewport(&self) -> RwSignal<Rect> {
        self.editor.viewport
    }

    pub fn window_origin(&self) -> RwSignal<Point> {
        self.editor.window_origin
    }

    pub fn scroll_delta(&self) -> RwSignal<Vec2> {
        self.editor.scroll_delta
    }

    pub fn scroll_to(&self) -> RwSignal<Option<Vec2>> {
        self.editor.scroll_to
    }

    pub fn active(&self) -> RwSignal<bool> {
        self.editor.active
    }

    /// Get the line information for lines on the screen.
    pub fn screen_lines(&self) -> RwSignal<ScreenLines> {
        self.editor.screen_lines
    }

    pub fn doc(&self) -> Rc<Doc> {
        let doc = self.editor.doc();
        let Ok(doc) = (doc as Rc<dyn ::std::any::Any>).downcast() else {
            panic!("doc is not Rc<Doc>");
        };

        doc
    }

    /// The signal for the editor's document.
    pub fn doc_signal(&self) -> DocSignal {
        DocSignal {
            inner: self.editor.doc_signal(),
        }
    }

    pub fn text(&self) -> Rope {
        self.editor.text()
    }

    pub fn rope_text(&self) -> RopeTextVal {
        self.editor.rope_text()
    }

    fn run_edit_command(&self, cmd: &EditCommand) -> CommandExecuted {
        let doc = self.doc();
        let text = self.editor.rope_text();
        let is_local = doc.content.with_untracked(|content| content.is_local());
        let modal = self.editor.es.with_untracked(|s| s.modal()) && !is_local;
        let smart_tab = self
            .common
            .config
            .with_untracked(|config| config.editor.smart_tab);
        let doc_before_edit = text.text().clone();
        let mut cursor = self.editor.cursor.get_untracked();
        let mut register = self.common.register.get_untracked();

        let yank_data =
            if let lapce_core::cursor::CursorMode::Visual { .. } = &cursor.mode {
                Some(cursor.yank(&text))
            } else {
                None
            };

        let deltas =
            batch(|| doc.do_edit(&mut cursor, cmd, modal, &mut register, smart_tab));

        if !deltas.is_empty() {
            if let Some(data) = yank_data {
                register.add_delete(data);
            }
        }

        self.editor.cursor.set(cursor);
        self.editor.register.set(register);

        if show_completion(cmd, &doc_before_edit, &deltas) {
            self.update_completion(false);
        } else {
            self.cancel_completion();
        }

        if *cmd == EditCommand::InsertNewLine {
            // Cancel so that there's no flickering
            self.cancel_inline_completion();
            self.update_inline_completion(InlineCompletionTriggerKind::Automatic);
            self.quit_on_screen_find();
        } else if show_inline_completion(cmd) {
            self.update_inline_completion(InlineCompletionTriggerKind::Automatic);
        } else {
            self.cancel_inline_completion();
        }

        self.apply_deltas(&deltas);
        if !deltas.is_empty() {
            self.sync_snippet_mirrors();
        }
        if let EditCommand::NormalMode = cmd {
            self.snippet.set(None);
            self.quit_on_screen_find();
        }

        CommandExecuted::Yes
    }

    fn run_motion_mode_command(
        &self,
        cmd: &MotionModeCommand,
        count: Option<usize>,
    ) -> CommandExecuted {
        let count = count.unwrap_or(1);
        let motion_mode = match cmd {
            MotionModeCommand::MotionModeDelete => MotionMode::Delete { count },
            MotionModeCommand::MotionModeIndent => MotionMode::Indent,
            MotionModeCommand::MotionModeOutdent => MotionMode::Outdent,
            MotionModeCommand::MotionModeYank => MotionMode::Yank { count },
        };
        let mut cursor = self.editor.cursor.get_untracked();
        let mut register = self.common.register.get_untracked();

        movement::do_motion_mode(
            &self.editor,
            &*self.doc(),
            &mut cursor,
            motion_mode,
            &mut register,
        );

        self.editor.cursor.set(cursor);
        self.common.register.set(register);

        CommandExecuted::Yes
    }

    fn run_multi_selection_command(
        &self,
        cmd: &MultiSelectionCommand,
    ) -> CommandExecuted {
        let mut cursor = self.editor.cursor.get_untracked();
        let rope_text = self.rope_text();
        let doc = self.doc();
        let config = self.common.config.get_untracked();

        // This is currently special-cased in Lapce because floem editor does not have 'find'
        match cmd {
            MultiSelectionCommand::SelectAllCurrent => {
                if let CursorMode::Insert(mut selection) = cursor.mode.clone() {
                    if !selection.is_empty() {
                        let find = doc.find();

                        let first = selection.first().unwrap();
                        let (start, end) = if first.is_caret() {
                            rope_text.select_word(first.start)
                        } else {
                            (first.min(), first.max())
                        };
                        let search_str = rope_text.slice_to_cow(start..end);
                        let case_sensitive = find.case_sensitive(false);
                        let multicursor_case_sensitive =
                            config.editor.multicursor_case_sensitive;
                        let case_sensitive =
                            multicursor_case_sensitive || case_sensitive;
                        // let search_whole_word = config.editor.multicursor_whole_words;
                        find.set_case_sensitive(case_sensitive);
                        find.set_find(&search_str);
                        let mut offset = 0;
                        while let Some((start, end)) =
                            find.next(rope_text.text(), offset, false, false)
                        {
                            offset = end;
                            selection.add_region(SelRegion::new(start, end, None));
                        }
                    }
                    cursor.set_insert(selection);
                }
            }
            MultiSelectionCommand::SelectNextCurrent => {
                if let CursorMode::Insert(mut selection) = cursor.mode.clone() {
                    if !selection.is_empty() {
                        let mut had_caret = false;
                        for region in selection.regions_mut() {
                            if region.is_caret() {
                                had_caret = true;
                                let (start, end) =
                                    rope_text.select_word(region.start);
                                region.start = start;
                                region.end = end;
                            }
                        }
                        if !had_caret {
                            let find = doc.find();

                            let r = selection.last_inserted().unwrap();
                            let search_str =
                                rope_text.slice_to_cow(r.min()..r.max());
                            let case_sensitive = find.case_sensitive(false);
                            let case_sensitive =
                                config.editor.multicursor_case_sensitive
                                    || case_sensitive;
                            // let search_whole_word =
                            // config.editor.multicursor_whole_words;
                            find.set_case_sensitive(case_sensitive);
                            find.set_find(&search_str);
                            let mut offset = r.max();
                            let mut seen = HashSet::new();
                            while let Some((start, end)) =
                                find.next(rope_text.text(), offset, false, true)
                            {
                                if !selection
                                    .regions()
                                    .iter()
                                    .any(|r| r.min() == start && r.max() == end)
                                {
                                    selection.add_region(SelRegion::new(
                                        start, end, None,
                                    ));
                                    break;
                                }
                                if seen.contains(&end) {
                                    break;
                                }
                                offset = end;
                                seen.insert(offset);
                            }
                        }
                    }
                    cursor.set_insert(selection);
                }
            }
            MultiSelectionCommand::SelectSkipCurrent => {
                if let CursorMode::Insert(mut selection) = cursor.mode.clone() {
                    if !selection.is_empty() {
                        let r = selection.last_inserted().unwrap();
                        if r.is_caret() {
                            let (start, end) = rope_text.select_word(r.start);
                            selection.replace_last_inserted_region(SelRegion::new(
                                start, end, None,
                            ));
                        } else {
                            let find = doc.find();

                            let search_str =
                                rope_text.slice_to_cow(r.min()..r.max());
                            find.set_find(&search_str);
                            let mut offset = r.max();
                            let mut seen = HashSet::new();
                            while let Some((start, end)) =
                                find.next(rope_text.text(), offset, false, true)
                            {
                                if !selection
                                    .regions()
                                    .iter()
                                    .any(|r| r.min() == start && r.max() == end)
                                {
                                    selection.replace_last_inserted_region(
                                        SelRegion::new(start, end, None),
                                    );
                                    break;
                                }
                                if seen.contains(&end) {
                                    break;
                                }
                                offset = end;
                                seen.insert(offset);
                            }
                        }
                    }
                    cursor.set_insert(selection);
                }
            }
            _ => movement::do_multi_selection(&self.editor, &mut cursor, cmd),
        };

        self.editor.cursor.set(cursor);
        // self.cancel_signature();
        self.cancel_completion();
        self.cancel_inline_completion();
        CommandExecuted::Yes
    }

    fn run_move_command(
        &self,
        movement: &lapce_core::movement::Movement,
        count: Option<usize>,
        mods: Modifiers,
    ) -> CommandExecuted {
        self.common.hover.active.set(false);
        self.common.signature.dismiss();
        if movement.is_jump()
            && movement != &self.editor.last_movement.get_untracked()
        {
            let path = self
                .doc()
                .content
                .with_untracked(|content| content.path().cloned());
            if let Some(path) = path {
                let offset = self.cursor().with_untracked(|c| c.offset());
                let scroll_offset =
                    self.viewport().get_untracked().origin().to_vec2();
                self.common.internal_command.send(
                    InternalCommand::SaveJumpLocation {
                        path,
                        offset,
                        scroll_offset,
                    },
                );
            }
        }
        self.editor.last_movement.set(movement.clone());

        let mut cursor = self.cursor().get_untracked();
        self.common.register.update(|register| {
            movement::move_cursor(
                &self.editor,
                &*self.doc(),
                &mut cursor,
                movement,
                count.unwrap_or(1),
                movement_extends_selection(movement, mods),
                register,
            )
        });

        self.editor.cursor.set(cursor);

        if self.snippet.with_untracked(|s| s.is_some()) {
            self.snippet.update(|snippet| {
                let offset = self.editor.cursor.get_untracked().offset();
                let mut within_region = false;
                for (_, (start, end)) in snippet.as_mut().unwrap() {
                    if offset >= *start && offset <= *end {
                        within_region = true;
                        break;
                    }
                }
                if !within_region {
                    *snippet = None;
                }
            })
        }
        self.cancel_completion();
        CommandExecuted::Yes
    }

    pub fn run_scroll_command(
        &self,
        cmd: &ScrollCommand,
        count: Option<usize>,
        mods: Modifiers,
    ) -> CommandExecuted {
        let prev_completion_index = self
            .common
            .completion
            .with_untracked(|c| c.active.get_untracked());

        match cmd {
            ScrollCommand::PageUp => {
                self.editor.page_move(false, mods);
            }
            ScrollCommand::PageDown => {
                self.editor.page_move(true, mods);
            }
            ScrollCommand::ScrollUp => {
                self.scroll(false, count.unwrap_or(1), mods);
            }
            ScrollCommand::ScrollDown => {
                self.scroll(true, count.unwrap_or(1), mods);
            }
            // TODO:
            ScrollCommand::CenterOfWindow => {}
            ScrollCommand::TopOfWindow => {}
            ScrollCommand::BottomOfWindow => {}
        }

        let current_completion_index = self
            .common
            .completion
            .with_untracked(|c| c.active.get_untracked());

        if prev_completion_index != current_completion_index {
            self.common.completion.with_untracked(|c| {
                let cursor_offset = self.cursor().with_untracked(|c| c.offset());
                c.update_document_completion(self, cursor_offset);
            });
        }

        CommandExecuted::Yes
    }

    pub fn run_focus_command(
        &self,
        cmd: &FocusCommand,
        _count: Option<usize>,
        mods: Modifiers,
    ) -> CommandExecuted {
        // TODO(minor): Evaluate whether we should split this into subenums,
        // such as actions specific to the actual editor pane, movement, and list movement.
        let prev_completion_index = self
            .common
            .completion
            .with_untracked(|c| c.active.get_untracked());

        match cmd {
            FocusCommand::ModalClose => {
                self.cancel_completion();
            }
            FocusCommand::SplitVertical => {
                if let Some(editor_tab_id) =
                    self.editor_tab_id.read_only().get_untracked()
                {
                    self.common.internal_command.send(InternalCommand::Split {
                        direction: SplitDirection::Vertical,
                        editor_tab_id,
                    });
                } else if let Some((editor_tab_id, _)) =
                    self.diff_editor_id.get_untracked()
                {
                    self.common.internal_command.send(InternalCommand::Split {
                        direction: SplitDirection::Vertical,
                        editor_tab_id,
                    });
                } else {
                    return CommandExecuted::No;
                }
            }
            FocusCommand::SplitHorizontal => {
                if let Some(editor_tab_id) = self.editor_tab_id.get_untracked() {
                    self.common.internal_command.send(InternalCommand::Split {
                        direction: SplitDirection::Horizontal,
                        editor_tab_id,
                    });
                } else if let Some((editor_tab_id, _)) =
                    self.diff_editor_id.get_untracked()
                {
                    self.common.internal_command.send(InternalCommand::Split {
                        direction: SplitDirection::Horizontal,
                        editor_tab_id,
                    });
                } else {
                    return CommandExecuted::No;
                }
            }
            FocusCommand::SplitRight => {
                if let Some(editor_tab_id) = self.editor_tab_id.get_untracked() {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitMove {
                            direction: SplitMoveDirection::Right,
                            editor_tab_id,
                        });
                } else if let Some((editor_tab_id, _)) =
                    self.diff_editor_id.get_untracked()
                {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitMove {
                            direction: SplitMoveDirection::Right,
                            editor_tab_id,
                        });
                } else {
                    return CommandExecuted::No;
                }
            }
            FocusCommand::SplitLeft => {
                if let Some(editor_tab_id) = self.editor_tab_id.get_untracked() {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitMove {
                            direction: SplitMoveDirection::Left,
                            editor_tab_id,
                        });
                } else if let Some((editor_tab_id, _)) =
                    self.diff_editor_id.get_untracked()
                {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitMove {
                            direction: SplitMoveDirection::Left,
                            editor_tab_id,
                        });
                } else {
                    return CommandExecuted::No;
                }
            }
            FocusCommand::SplitUp => {
                if let Some(editor_tab_id) = self.editor_tab_id.get_untracked() {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitMove {
                            direction: SplitMoveDirection::Up,
                            editor_tab_id,
                        });
                } else if let Some((editor_tab_id, _)) =
                    self.diff_editor_id.get_untracked()
                {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitMove {
                            direction: SplitMoveDirection::Up,
                            editor_tab_id,
                        });
                } else {
                    return CommandExecuted::No;
                }
            }
            FocusCommand::SplitDown => {
                if let Some(editor_tab_id) = self.editor_tab_id.get_untracked() {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitMove {
                            direction: SplitMoveDirection::Down,
                            editor_tab_id,
                        });
                } else if let Some((editor_tab_id, _)) =
                    self.diff_editor_id.get_untracked()
                {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitMove {
                            direction: SplitMoveDirection::Down,
                            editor_tab_id,
                        });
                } else {
                    return CommandExecuted::No;
                }
            }
            FocusCommand::SplitExchange => {
                if let Some(editor_tab_id) = self.editor_tab_id.get_untracked() {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitExchange { editor_tab_id });
                } else if let Some((editor_tab_id, _)) =
                    self.diff_editor_id.get_untracked()
                {
                    self.common
                        .internal_command
                        .send(InternalCommand::SplitExchange { editor_tab_id });
                } else {
                    return CommandExecuted::No;
                }
            }
            FocusCommand::SplitClose => {
                if let Some(editor_tab_id) = self.editor_tab_id.get_untracked() {
                    self.common.internal_command.send(
                        InternalCommand::EditorTabChildClose {
                            editor_tab_id,
                            child: EditorTabChild::Editor(self.id()),
                        },
                    );
                } else if let Some((editor_tab_id, diff_editor_id)) =
                    self.diff_editor_id.get_untracked()
                {
                    self.common.internal_command.send(
                        InternalCommand::EditorTabChildClose {
                            editor_tab_id,
                            child: EditorTabChild::DiffEditor(diff_editor_id),
                        },
                    );
                } else {
                    return CommandExecuted::No;
                }
            }
            FocusCommand::ListNext => {
                self.common.completion.update(|c| {
                    c.next();
                });
            }
            FocusCommand::ListPrevious => {
                self.common.completion.update(|c| {
                    c.previous();
                });
            }
            FocusCommand::ListNextPage => {
                self.common.completion.update(|c| {
                    c.next_page();
                });
            }
            FocusCommand::ListPreviousPage => {
                self.common.completion.update(|c| {
                    c.previous_page();
                });
            }
            FocusCommand::ListSelect => {
                self.select_completion();
                self.cancel_inline_completion();
            }
            FocusCommand::JumpToNextSnippetPlaceholder => {
                self.snippet.update(|snippet| {
                    if let Some(snippet_mut) = snippet.as_mut() {
                        let mut current = 0;
                        let offset = self.cursor().get_untracked().offset();
                        for (i, (_, (start, end))) in snippet_mut.iter().enumerate()
                        {
                            if *start <= offset && offset <= *end {
                                current = i;
                                break;
                            }
                        }

                        let last_placeholder = current + 1 >= snippet_mut.len() - 1;

                        if let Some((_, (start, end))) = snippet_mut.get(current + 1)
                        {
                            let mut selection =
                                lapce_core::selection::Selection::new();
                            let region = lapce_core::selection::SelRegion::new(
                                *start, *end, None,
                            );
                            selection.add_region(region);
                            self.cursor().update(|cursor| {
                                cursor.set_insert(selection);
                            });
                        }

                        if last_placeholder {
                            *snippet = None;
                        }
                        // self.update_signature();
                        self.cancel_completion();
                        self.cancel_inline_completion();
                    }
                });
            }
            FocusCommand::JumpToPrevSnippetPlaceholder => {
                self.snippet.update(|snippet| {
                    if let Some(snippet_mut) = snippet.as_mut() {
                        let mut current = 0;
                        let offset = self.cursor().get_untracked().offset();
                        for (i, (_, (start, end))) in snippet_mut.iter().enumerate()
                        {
                            if *start <= offset && offset <= *end {
                                current = i;
                                break;
                            }
                        }

                        if current > 0 {
                            if let Some((_, (start, end))) =
                                snippet_mut.get(current - 1)
                            {
                                let mut selection =
                                    lapce_core::selection::Selection::new();
                                let region = lapce_core::selection::SelRegion::new(
                                    *start, *end, None,
                                );
                                selection.add_region(region);
                                self.cursor().update(|cursor| {
                                    cursor.set_insert(selection);
                                });
                            }
                            // self.update_signature();
                            self.cancel_completion();
                            self.cancel_inline_completion();
                        }
                    }
                });
            }
            FocusCommand::GotoDefinition => {
                self.go_to_definition();
            }
            FocusCommand::Fold
            | FocusCommand::Unfold
            | FocusCommand::ToggleFold
            | FocusCommand::FoldAll
            | FocusCommand::UnfoldAll => {
                self.run_fold_command(cmd);
            }
            FocusCommand::ShowCodeActions => {
                self.show_code_actions(false);
            }
            FocusCommand::SearchWholeWordForward => {
                self.search_whole_word_forward(mods);
            }
            FocusCommand::SearchForward => {
                self.search_forward(mods);
            }
            FocusCommand::SearchBackward => {
                self.search_backward(mods);
            }
            FocusCommand::Save => {
                self.save(true, || {});
            }
            FocusCommand::SaveWithoutFormatting => {
                self.save(false, || {});
            }
            FocusCommand::FormatDocument => {
                self.format();
            }
            FocusCommand::InlineFindLeft => {
                self.inline_find.set(Some(InlineFindDirection::Left));
            }
            FocusCommand::InlineFindRight => {
                self.inline_find.set(Some(InlineFindDirection::Right));
            }
            FocusCommand::OnScreenFind => {
                self.on_screen_find.update(|find| {
                    find.active = true;
                    find.pattern.clear();
                    find.regions.clear();
                });
            }
            FocusCommand::RepeatLastInlineFind => {
                if let Some((direction, c)) = self.last_inline_find.get_untracked() {
                    self.inline_find(direction, &c);
                }
            }
            FocusCommand::Rename => {
                self.rename();
            }
            FocusCommand::InlineAiEdit => {
                self.inline_ai_edit();
            }
            FocusCommand::ClearSearch => {
                self.clear_search();
            }
            FocusCommand::Search => {
                self.search();
            }
            FocusCommand::FocusFindEditor => {
                self.common.find.replace_focus.set(false);
            }
            FocusCommand::FocusReplaceEditor => {
                if !self.find_focus.get_untracked() {
                    self.search();
                }
                self.common.find.replace_active.set(true);
                self.common.find.replace_focus.set(true);
            }
            FocusCommand::InlineCompletionSelect => {
                self.select_inline_completion();
            }
            FocusCommand::InlineCompletionNext => {
                self.next_inline_completion();
            }
            FocusCommand::InlineCompletionPrevious => {
                self.previous_inline_completion();
            }
            FocusCommand::InlineCompletionCancel => {
                self.cancel_inline_completion();
            }
            FocusCommand::GetCompletion => {
                // Manual "trigger suggest" (ctrl+space): show the popup even
                // when no word has been typed yet.
                self.update_completion(true);
            }
            FocusCommand::InlineCompletionInvoke => {
                self.update_inline_completion(InlineCompletionTriggerKind::Invoked);
            }
            FocusCommand::ShowHover => {
                let start_offset = self.doc().buffer.with_untracked(|b| {
                    b.prev_code_boundary(self.cursor().get_untracked().offset())
                });
                self.update_hover(start_offset);
            }
            _ => {}
        }

        let current_completion_index = self
            .common
            .completion
            .with_untracked(|c| c.active.get_untracked());

        if prev_completion_index != current_completion_index {
            self.common.completion.with_untracked(|c| {
                let cursor_offset = self.cursor().with_untracked(|c| c.offset());
                c.update_document_completion(self, cursor_offset);
            });
        }

        CommandExecuted::Yes
    }

    /// Jump to the next/previous column on the line which matches the given text
    fn inline_find(&self, direction: InlineFindDirection, c: &str) {
        let offset = self.cursor().with_untracked(|c| c.offset());
        let doc = self.doc();
        let (line_content, line_start_offset) =
            doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                let line_content = buffer.line_content(line);
                let line_start_offset = buffer.offset_of_line(line);
                (line_content.to_string(), line_start_offset)
            });
        let index = offset - line_start_offset;
        if let Some(new_index) = match direction {
            InlineFindDirection::Left => line_content[..index].rfind(c),
            InlineFindDirection::Right => {
                if index + 1 >= line_content.len() {
                    None
                } else {
                    let index = index
                        + doc.buffer.with_untracked(|buffer| {
                            buffer.next_grapheme_offset(
                                offset,
                                1,
                                buffer.offset_line_end(offset, false),
                            )
                        })
                        - offset;
                    line_content[index..].find(c).map(|i| i + index)
                }
            }
        } {
            self.run_move_command(
                &lapce_core::movement::Movement::Offset(
                    new_index + line_start_offset,
                ),
                None,
                Modifiers::empty(),
            );
        }
    }

    fn quit_on_screen_find(&self) {
        if self.on_screen_find.with_untracked(|s| s.active) {
            self.on_screen_find.update(|f| {
                f.active = false;
                f.pattern.clear();
                f.regions.clear();
            })
        }
    }

    fn on_screen_find(&self, pattern: &str) -> Vec<SelRegion> {
        let screen_lines = self.screen_lines().get_untracked();
        let lines: HashSet<usize> =
            screen_lines.lines.iter().map(|l| l.line).collect();

        let mut matcher = nucleo::Matcher::new(nucleo::Config::DEFAULT);
        let pattern = nucleo::pattern::Pattern::parse(
            pattern,
            nucleo::pattern::CaseMatching::Ignore,
            nucleo::pattern::Normalization::Smart,
        );
        let mut indices = Vec::new();
        let mut filter_text_buf = Vec::new();
        let mut items = Vec::new();

        let buffer = self.doc().buffer;

        for line in lines {
            filter_text_buf.clear();
            indices.clear();

            buffer.with_untracked(|buffer| {
                let start = buffer.offset_of_line(line);
                let end = buffer.offset_of_line(line + 1);
                let text = buffer.text().slice_to_cow(start..end);
                let filter_text = Utf32Str::new(&text, &mut filter_text_buf);

                if let Some(score) =
                    pattern.indices(filter_text, &mut matcher, &mut indices)
                {
                    indices.sort();
                    let left =
                        start + indices.first().copied().unwrap_or(0) as usize;
                    let right =
                        start + indices.last().copied().unwrap_or(0) as usize + 1;
                    let right = if right == left { left + 1 } else { right };
                    items.push((score, left, right));
                }
            });
        }

        items.sort_by_key(|(score, _, _)| -(*score as i64));
        if let Some((_, offset, _)) = items.first().copied() {
            self.run_move_command(
                &lapce_core::movement::Movement::Offset(offset),
                None,
                Modifiers::empty(),
            );
        }

        items
            .into_iter()
            .map(|(_, start, end)| SelRegion::new(start, end, None))
            .collect()
    }

    /// Resolve projection coordinates before entering existing source-aware
    /// navigation paths (including framework resolvers and LSP fallback).
    fn navigation_source(&self) -> Option<(Rc<Doc>, usize)> {
        let doc = self.doc();
        let offset = self.cursor().with_untracked(|c| c.offset());
        if doc.projection.get_untracked().is_some() {
            doc.projection_navigation_source(offset)
        } else {
            Some((doc, offset))
        }
    }

    /// Freeze the request origin while leaving the response guard live. Each
    /// async stage rechecks it, including references/implementation resolution.
    fn navigation_request(&self) -> Option<(Rc<Doc>, usize, Rc<dyn Fn() -> bool>)> {
        let origin = self.doc();
        let origin_rev = origin.rev();
        let origin_id = origin.buffer_id;
        let (source, offset) = self.navigation_source()?;
        let source_id = source.buffer_id;
        let source_rev = source.rev();
        let editor = self.clone();
        let current = Rc::new(move || {
            let origin = editor.doc();
            if origin.buffer_id != origin_id || origin.rev() != origin_rev {
                return false;
            }
            let Some((source, current_offset)) = editor.navigation_source() else {
                return false;
            };
            source.buffer_id == source_id
                && source.rev() == source_rev
                && current_offset == offset
        });
        Some((source, offset, current))
    }

    fn go_to_definition(&self) {
        self.go_to_definition_native(true);
    }

    fn go_to_definition_native(&self, native: bool) {
        // Definition navigation preserves preview tabs. All destinations below
        // bypass preview replacement, while existing destination tabs are reused.
        // The source tooltip must not follow us to the destination, nor may
        // an already scheduled hover or late LSP response bring it back.
        self.common.mouse_hover_timer.set(TimerToken::INVALID);
        self.common.hover.dismiss();
        let Some((doc, offset, request_current)) = self.navigation_request() else {
            return;
        };
        let path = match if doc.loaded() {
            doc.content.with_untracked(|c| c.path().cloned())
        } else {
            None
        } {
            Some(path) => path,
            None => return,
        };

        // Exact indexed Laravel callable targets, including non-conventional
        // Composer roots. No basename fallback and no source parse on the UI.
        if native
            && crate::project_completion::php_completion_path(&path)
            && self.common.php_laravel.get_untracked()
        {
            let lookup = doc.syntax.with_untracked(|syntax| {
                let context = (syntax.rev == doc.rev())
                    .then(|| syntax.current_php_context())
                    .flatten()?;
                let (line, column) = doc.buffer.with_untracked(|buffer| {
                    let line = buffer.line_of_offset(offset);
                    (
                        buffer.line_content(line).to_string(),
                        offset - buffer.offset_of_line(line),
                    )
                });
                let (receiver, name) = crate::php_completion::definition_member(
                    true,
                    context.completion_allowed(offset),
                    &line,
                    column,
                )?;
                let scope = context.completion_scope(offset);
                let owner = match receiver.as_str() {
                    "self" | "static" => scope.class?,
                    "parent" => scope.parent?,
                    _ => lapce_php::resolve_completion_name(
                        &receiver,
                        &scope.namespace,
                        &scope.imports,
                    ),
                };
                Some((owner, name))
            });
            if let Some((owner, name)) = lookup {
                let editor = self.clone();
                let guard = request_current.clone();
                let expected = name.clone();
                let send = create_ext_action(
                    self.scope,
                    move |symbols: Vec<lapce_rpc::proxy::PhpIndexSymbol>| {
                        if !guard() {
                            return;
                        }
                        let mut targets = symbols
                            .into_iter()
                            .filter(|s| {
                                s.name == expected
                                    && s.attributes
                                        .iter()
                                        .any(|a| a.starts_with("laravel:"))
                            })
                            .collect::<Vec<_>>();
                        targets.sort_by_key(|s| (s.path.clone(), s.byte));
                        targets
                            .dedup_by(|a, b| a.path == b.path && a.byte == b.byte);
                        if targets.len() == 1 {
                            let target = targets.remove(0);
                            editor.common.internal_command.send(
                                InternalCommand::JumpToLocation {
                                    location: EditorLocation {
                                        path: target.path,
                                        position: Some(EditorPosition::Offset(
                                            target.byte,
                                        )),
                                        scroll_offset: None,
                                        ignore_unconfirmed: true,
                                        same_editor_tab: false,
                                    },
                                },
                            );
                        } else {
                            editor.go_to_definition_native(false);
                        }
                    },
                );
                self.common.proxy.request_async(
                    lapce_rpc::proxy::ProxyRequest::PhpCompletionQuery {
                        preferred_namespace: None,
                        preferred_imports: vec![],
                        token: name,
                        kinds: vec!["method".into()],
                        container: Some(owner),
                        receiver_property: None,
                        resolve_concrete: false,
                        receiver_function: None,
                        receiver_namespace: String::new(),
                        static_only: Some(true),
                        allow_nonpublic: false,
                        limit: 1000,
                    },
                    move |result| {
                        let symbols = match result {
                            Ok(ProxyResponse::PhpIndexQuery { symbols, .. }) => {
                                symbols
                            }
                            _ => vec![],
                        };
                        send(symbols);
                    },
                );
                return;
            }
        }

        // `$this->prop->member`, `fn(...)->member`, `collect(...)->member`: the
        // proxy resolves the receiver's class (the hover rules: concrete class
        // for a single binding), and exactly one symbol with that name is the
        // target. Unresolved, ambiguous or missing falls back to the usual
        // native lookup.
        if native && crate::php_this_hover::supports_path(&path) {
            let lookup = doc.syntax.with_untracked(|syntax| {
                let context = (syntax.rev == doc.rev())
                    .then(|| syntax.current_php_context())
                    .flatten()?;
                let (line, column) = doc.buffer.with_untracked(|buffer| {
                    let line = buffer.line_of_offset(offset);
                    (
                        buffer.line_content(line).to_string(),
                        offset - buffer.offset_of_line(line),
                    )
                });
                if line.len() > 8192 || !context.completion_allowed(offset) {
                    return None;
                }
                let (receiver, member) = crate::php_completion::call_member_at(&line, column)?;
                let scope = context.completion_scope(offset);
                Some((receiver, member, scope.class, scope.namespace))
            });
            if let Some((receiver, member, class, namespace)) = lookup {
                use crate::php_completion::MemberReceiver as R;
                let (container, receiver_property, receiver_function) = match receiver {
                    R::Property(p) => (class, Some(p), None),
                    R::Function(f) => (None, None, Some(f)),
                    R::Class(c) => (Some(c), None, None),
                };
                let property_without_class = receiver_property.is_some() && container.is_none();
                if !property_without_class {
                    let editor = self.clone();
                    let guard = request_current.clone();
                    let expected = member.clone();
                    let send = create_ext_action(
                        self.scope,
                        move |symbols: Vec<lapce_rpc::proxy::PhpIndexSymbol>| {
                            if !guard() {
                                return;
                            }
                            let mut targets = symbols
                                .into_iter()
                                .filter(|s| match s.kind.as_str() {
                                    "method" => s.name.eq_ignore_ascii_case(&expected),
                                    "property" => s.name.trim_start_matches('$') == expected,
                                    _ => false,
                                })
                                .filter(|s| !s.attributes.iter().any(|a| a == "phpdoc:member"))
                                .collect::<Vec<_>>();
                            targets.sort_by_key(|s| (s.path.clone(), s.byte));
                            targets.dedup_by(|a, b| a.path == b.path && a.byte == b.byte);
                            if targets.len() == 1 {
                                let target = targets.remove(0);
                                editor.common.internal_command.send(
                                    InternalCommand::JumpToLocation {
                                        location: EditorLocation {
                                            path: target.path,
                                            position: Some(EditorPosition::Offset(target.byte)),
                                            scroll_offset: None,
                                            ignore_unconfirmed: true,
                                            same_editor_tab: false,
                                        },
                                    },
                                );
                            } else {
                                editor.go_to_definition_native(false);
                            }
                        },
                    );
                    self.common.proxy.request_async(
                        lapce_rpc::proxy::ProxyRequest::PhpCompletionQuery {
                            preferred_namespace: None,
                            preferred_imports: vec![],
                            token: member,
                            kinds: vec!["method".into(), "property".into()],
                            container,
                            receiver_property,
                            resolve_concrete: true,
                            receiver_function,
                            receiver_namespace: namespace,
                            static_only: None,
                            allow_nonpublic: false,
                            limit: 1000,
                        },
                        move |result| {
                            let symbols = match result {
                                Ok(ProxyResponse::PhpIndexQuery { symbols, .. }) => symbols,
                                _ => vec![],
                            };
                            send(symbols);
                        },
                    );
                    return;
                }
            }
        }

        // A Blade/Twig template or component under the cursor opens directly,
        // before any language server is asked.
        if let Some(root) = self.common.workspace.path.as_ref() {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            // Minified or generated lines are not worth scanning.
            let line_text = if line_text.len() > 8192 {
                String::new()
            } else {
                line_text
            };
            if let Some(target) =
                crate::template_refs::resolve(root, &path, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: None,
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
            if self.common.workspace.kind.is_local() {
                if let Some(target) =
                    crate::file_refs::resolve(root, &path, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: None,
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // An attribute of a Blade component tag opens the component's
            // `@props` / constructor line (the tag may start on earlier lines).
            if crate::blade_props::supports_path(&path) {
                let (window, at) = doc.buffer.with_untracked(|buffer| {
                    let line = buffer.line_of_offset(offset);
                    let first = line.saturating_sub(30);
                    let from = buffer.offset_of_line(first);
                    let to = offset.min(from + 16_384).max(from);
                    let to_end =
                        buffer.offset_of_line(line + 1).min(from + 16_384).max(to);
                    (buffer.slice_to_cow(from..to_end).to_string(), to - from)
                });
                if let Some((target, line)) =
                    crate::blade_props::resolve(root, &path, &window, at)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `Inertia::render('Users/Index')` opens the page component.
            if let Some(target) =
                crate::inertia_pages::resolve(root, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: None,
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
            // `<UserCard` / `<user-card` in a Vue, Svelte or JSX file opens
            // the component file under `resources/js`.
            if path.extension().is_some_and(|e| {
                ["vue", "svelte", "tsx", "jsx"].iter().any(|k| e == *k)
            }) {
                if let Some(target) =
                    crate::vue_components::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: None,
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `import X from '@/Components/X.vue'` and relative imports in
            // JS / TS / Vue / Svelte files open the imported file.
            if crate::js_imports::supports_path(&path) {
                if let Some(target) =
                    crate::js_imports::resolve(root, &path, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: None,
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `->middleware('auth')` opens the alias line in
            // `bootstrap/app.php` or `app/Http/Kernel.php`.
            if crate::project_completion::php_completion_path(&path) {
                if let Some((target, line)) =
                    crate::middleware_alias::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `Storage::disk('s3')`, `Log::channel(..)`, `DB::connection(..)`
            // open the matching entry in `config/*.php`.
            if crate::project_completion::php_completion_path(&path) {
                if let Some((target, line)) =
                    crate::config_channels::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `Post::published()` opens `scopePublished` in the model.
            if crate::project_completion::php_completion_path(&path) {
                if let Some((target, line)) =
                    crate::eloquent_scopes::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `Post::factory()` opens `PostFactory` in database/factories.
            if crate::project_completion::php_completion_path(&path) {
                if let Some((target, line)) =
                    crate::eloquent_factories::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `@can('x')` / `Gate::allows('x')` opens `Gate::define('x'`.
            if crate::project_completion::php_completion_path(&path) {
                if let Some((target, line)) =
                    crate::gate_refs::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `PostSeeder::class` in `$this->call(...)` opens the seeder.
            if crate::project_completion::php_completion_path(&path) {
                if let Some((target, line)) =
                    crate::seeder_refs::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `@stack('x')` <-> `@push('x')`, `@yield('x')` <-> `@section('x')`.
            if crate::blade_slots::supports_path(&path) {
                if let Some((target, line)) =
                    crate::blade_slots::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `[PostController::class, 'show']` / `'PostController@show'`
            // open the controller method.
            if crate::project_completion::php_completion_path(&path) {
                if let Some((target, line)) =
                    crate::controller_actions::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `%app.admin_email%` / `getParameter('app.x')` open the Symfony
            // parameter declaration under `parameters:` in `config/`.
            if crate::symfony_params::supports_path(&path) {
                if let Some((target, line)) =
                    crate::symfony_params::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `asset('css/app.css')`, `mix(...)`, `@vite([...])` open the file.
            if let Some(target) =
                crate::asset_refs::resolve(root, &path, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: None,
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
            // Livewire view: `wire:click="save"` / `$wire.save()` opens the
            // component class at that method or property.
            if crate::livewire_handlers::supports_path(&path) {
                if let Some((target, line)) =
                    crate::livewire_handlers::resolve(root, &path, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // An env variable (`env('X')`, `%env(X)%`, `process.env.X`) opens
            // the `.env` line that defines it.
            if let Some((target, line)) =
                crate::env_refs::resolve(root, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: Some(EditorPosition::Line(line)),
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
            // WordPress: get_template_part(), get_header(), locate_template()
            // and `__DIR__ . '/x.php'` style includes open the file.
            if let Some(target) =
                crate::wp_templates::resolve(root, &path, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: None,
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
            // WordPress: hook callbacks and hook names (bounded text search).
            if let Some((target, line)) =
                crate::wp_hooks::resolve(root, &path, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: Some(EditorPosition::Line(line)),
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
            // Laravel config('a.b') and __('file.key') / __('Text').
            if let Some((target, line)) =
                crate::laravel_keys::resolve(root, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: Some(EditorPosition::Line(line)),
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
            // Named routes: route('x'), path('x'), generateUrl('x').
            if let Some((target, line)) =
                crate::route_names::resolve(root, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: Some(EditorPosition::Line(line)),
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
            // composer.json / composer.lock: a package name opens its
            // composer.json under vendor/.
            if let Some((target, line)) =
                crate::composer_pkg::resolve(root, &path, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: Some(EditorPosition::Line(line)),
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
            // `$request->input('title')` in a FormRequest opens the
            // `'title' => ...` line of rules().
            if crate::project_completion::php_completion_path(&path) {
                if let Some((target, line)) =
                    crate::request_fields::resolve(root, &path, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // Explicit PHP imports/namespace mapping also work without a PHP LSP.
            if crate::project_completion::php_completion_path(&path) {
                let source = doc.buffer.with_untracked(|buffer| buffer.to_string());
                if let Some((target, line)) =
                    crate::php_imports::definition_at(root, &source, offset)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // `Post::class` opens the one conventional `Post.php`
            // (Laravel/Symfony folders; several candidates do nothing).
            if crate::project_completion::php_completion_path(&path) {
                if let Some((target, line)) =
                    crate::class_const_refs::resolve(root, &line_text, col)
                {
                    self.common.internal_command.send(
                        InternalCommand::JumpToLocation {
                            location: EditorLocation {
                                path: target,
                                position: Some(EditorPosition::Line(line)),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            },
                        },
                    );
                    return;
                }
            }
            // Symfony: a class named in YAML/XML/Twig config opens its file.
            if let Some((target, line)) =
                crate::class_refs::resolve(root, &path, &line_text, col)
            {
                self.common
                    .internal_command
                    .send(InternalCommand::JumpToLocation {
                        location: EditorLocation {
                            path: target,
                            position: Some(EditorPosition::Line(line)),
                            scroll_offset: None,
                            ignore_unconfirmed: true,
                            same_editor_tab: false,
                        },
                    });
                return;
            }
        }
        let (start_position, position) = doc.buffer.with_untracked(|buffer| {
            let start_offset = buffer.prev_code_boundary(offset);
            let start_position = buffer.offset_to_position(start_offset);
            let position = buffer.offset_to_position(offset);
            (start_position, position)
        });

        enum DefinitionOrReference {
            Location(EditorLocation),
            References(Vec<Location>),
        }

        let internal_command = self.common.internal_command;
        let send = create_ext_action(self.scope, move |d| {
            if !request_current() {
                return;
            }

            match d {
                DefinitionOrReference::Location(location) => {
                    internal_command
                        .send(InternalCommand::JumpToLocation { location });
                }
                DefinitionOrReference::References(locations) => {
                    internal_command.send(InternalCommand::PaletteReferences {
                        references: locations
                            .into_iter()
                            .map(|l| EditorLocation {
                                path: path_from_url(&l.uri),
                                position: Some(EditorPosition::Position(
                                    l.range.start,
                                )),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            })
                            .collect(),
                    });
                }
            }
        });
        let proxy = self.common.proxy.clone();
        self.common.proxy.get_definition(
            offset,
            path.clone(),
            position,
            move |result| {
                if let Ok(ProxyResponse::GetDefinitionResponse {
                    definition, ..
                }) = result
                {
                    if let Some(location) = match definition {
                        GotoDefinitionResponse::Scalar(location) => Some(location),
                        GotoDefinitionResponse::Array(locations) => {
                            if !locations.is_empty() {
                                Some(locations[0].clone())
                            } else {
                                None
                            }
                        }
                        GotoDefinitionResponse::Link(location_links) => {
                            let Some(location_link) =
                                location_links.first().cloned()
                            else {
                                return;
                            };
                            Some(Location {
                                uri: location_link.target_uri,
                                range: location_link.target_selection_range,
                            })
                        }
                    } {
                        if definition_is_current_symbol(
                            &path,
                            start_position,
                            &location,
                        ) {
                            proxy.get_references(
                                path.clone(),
                                position,
                                move |result| {
                                    if let Ok(
                                        ProxyResponse::GetReferencesResponse {
                                            references,
                                        },
                                    ) = result
                                    {
                                        if references.is_empty() {
                                            return;
                                        }
                                        if references.len() == 1 {
                                            let location = &references[0];
                                            send(DefinitionOrReference::Location(
                                                EditorLocation {
                                                    path: path_from_url(
                                                        &location.uri,
                                                    ),
                                                    position: Some(
                                                        EditorPosition::Position(
                                                            location.range.start,
                                                        ),
                                                    ),
                                                    scroll_offset: None,
                                                    ignore_unconfirmed: true,
                                                    same_editor_tab: false,
                                                },
                                            ));
                                        } else {
                                            send(DefinitionOrReference::References(
                                                references,
                                            ));
                                        }
                                    }
                                },
                            );
                        } else {
                            let path = path_from_url(&location.uri);
                            send(DefinitionOrReference::Location(EditorLocation {
                                path,
                                position: Some(EditorPosition::Position(
                                    location.range.start,
                                )),
                                scroll_offset: None,
                                ignore_unconfirmed: true,
                                same_editor_tab: false,
                            }));
                        }
                    }
                }
            },
        );
    }

    pub fn call_hierarchy(&self, window_tab_data: WindowTabData) {
        let Some((doc, offset, request_current)) = self.navigation_request() else {
            return;
        };
        let path = match if doc.loaded() {
            doc.content.with_untracked(|c| c.path().cloned())
        } else {
            None
        } {
            Some(path) => path,
            None => return,
        };

        let (_start_position, position) = doc.buffer.with_untracked(|buffer| {
            let start_offset = buffer.prev_code_boundary(offset);
            let start_position = buffer.offset_to_position(start_offset);
            let position = buffer.offset_to_position(offset);
            (start_position, position)
        });
        let scope = window_tab_data.scope;
        let range = Range {
            start: _start_position,
            end: position,
        };
        self.common.proxy.show_call_hierarchy(
            path,
            position,
            create_ext_action(self.scope, move |result| {
                if !request_current() {
                    return;
                }
                if let Ok(ProxyResponse::ShowCallHierarchyResponse {
                    items, ..
                }) = result
                {
                    if let Some(item) = items.and_then(|x| x.into_iter().next()) {
                        let root = scope.create_rw_signal(CallHierarchyItemData {
                            view_id: ViewId::new(),
                            item: Rc::new(item),
                            from_range: range,
                            init: false,
                            open: scope.create_rw_signal(true),
                            children: scope.create_rw_signal(Vec::with_capacity(0)),
                        });
                        let item = root;
                        window_tab_data.call_hierarchy_data.root.update(|x| {
                            *x = Some(root);
                        });
                        window_tab_data.show_panel(PanelKind::CallHierarchy);
                        window_tab_data.common.internal_command.send(
                            InternalCommand::CallHierarchyIncoming {
                                item_id: item.get_untracked().view_id,
                            },
                        );
                    }
                }
            }),
        );
    }

    pub fn find_reference(&self, window_tab_data: WindowTabData) {
        let Some((doc, offset, request_current)) = self.navigation_request() else {
            return;
        };
        let path = match if doc.loaded() {
            doc.content.with_untracked(|c| c.path().cloned())
        } else {
            None
        } {
            Some(path) => path,
            None => return,
        };

        let (_start_position, position) = doc.buffer.with_untracked(|buffer| {
            let start_offset = buffer.prev_code_boundary(offset);
            let start_position = buffer.offset_to_position(start_offset);
            let position = buffer.offset_to_position(offset);
            (start_position, position)
        });
        let scope = window_tab_data.scope;
        let response_current = request_current.clone();
        let update_implementation = create_ext_action(self.scope, {
            let window_tab_data = window_tab_data.clone();
            move |result| {
                if !response_current() {
                    return;
                }
                if let Ok(ProxyResponse::ReferencesResolveResponse { items }) =
                    result
                {
                    window_tab_data
                        .main_split
                        .references
                        .update(|x| *x = init_implementation_root(items, scope));
                    window_tab_data.show_panel(PanelKind::References);
                }
            }
        });
        let proxy = self.common.proxy.clone();
        self.common.proxy.get_references(
            path,
            position,
            create_ext_action(self.scope, move |result| {
                if !request_current() {
                    return;
                }
                if let Ok(ProxyResponse::GetReferencesResponse { references }) =
                    result
                {
                    {
                        if !references.is_empty() {
                            proxy.references_resolve(
                                references,
                                update_implementation,
                            );
                        } else {
                            window_tab_data.show_panel(PanelKind::References);
                        }
                    }
                }
            }),
        );
    }

    pub fn go_to_implementation(&self, window_tab_data: WindowTabData) {
        let Some((doc, offset, request_current)) = self.navigation_request() else {
            return;
        };
        let path = match if doc.loaded() {
            doc.content.with_untracked(|c| c.path().cloned())
        } else {
            None
        } {
            Some(path) => path,
            None => return,
        };

        let (_start_position, position) = doc.buffer.with_untracked(|buffer| {
            let start_offset = buffer.prev_code_boundary(offset);
            let start_position = buffer.offset_to_position(start_offset);
            let position = buffer.offset_to_position(offset);
            (start_position, position)
        });
        let scope = window_tab_data.scope;
        let response_current = request_current.clone();
        let update_implementation = create_ext_action(self.scope, {
            let window_tab_data = window_tab_data.clone();
            move |result| {
                if !response_current() {
                    return;
                }
                if let Ok(ProxyResponse::ReferencesResolveResponse { items }) =
                    result
                {
                    window_tab_data
                        .main_split
                        .implementations
                        .update(|x| *x = init_implementation_root(items, scope));
                    window_tab_data.show_panel(PanelKind::Implementation);
                }
            }
        });
        let proxy = self.common.proxy.clone();
        self.common.proxy.go_to_implementation(
            path,
            position,
            create_ext_action(self.scope, {
                move |result| {
                    if !request_current() {
                        return;
                    }
                    if let Ok(ProxyResponse::GotoImplementationResponse {
                        resp,
                        ..
                    }) = result
                    {
                        let locations = map_to_location(resp);
                        if !locations.is_empty() {
                            proxy.references_resolve(
                                locations,
                                update_implementation,
                            );
                        } else {
                            window_tab_data.show_panel(PanelKind::Implementation);
                        }
                    }
                }
            }),
        );
    }

    fn scroll(&self, down: bool, count: usize, mods: Modifiers) {
        self.editor.scroll(
            self.sticky_header_height.get_untracked(),
            down,
            count,
            mods,
        )
    }

    fn select_inline_completion(&self) {
        if self
            .common
            .inline_completion
            .with_untracked(|c| c.status == InlineCompletionStatus::Inactive)
        {
            return;
        }

        let data = self
            .common
            .inline_completion
            .with_untracked(|c| (c.current_item().cloned(), c.start_offset));
        self.cancel_inline_completion();

        let (Some(item), start_offset) = data else {
            return;
        };

        // Tab-to-jump: a next-edit prediction anchored away from the
        // cursor applies in place and lands the caret just past the
        // inserted text, so repeated Tab walks the chain of predicted
        // edit locations.
        let jump_to = item.range.as_ref().and_then(|range| {
            (range.start != start_offset)
                .then_some(range.start + item.insert_text.len())
        });

        if let Err(err) = item.apply(self, start_offset) {
            tracing::error!("{:?}", err);
        } else {
            if let Some(offset) = jump_to {
                let offset = self.doc().buffer.with_untracked(|b| {
                    b.prev_code_boundary(offset.min(b.text().len()))
                });
                let config = self.common.config.get_untracked();
                self.cursor().set(if config.core.modal {
                    Cursor::new(CursorMode::Normal(offset), None, None)
                } else {
                    Cursor::new(
                        CursorMode::Insert(Selection::caret(offset)),
                        None,
                        None,
                    )
                });
            }
            // Supercomplete: an accepted suggestion chains into predicting
            // the next edit (ollama lane only; guarded inside).
            self.request_next_edit();
        }
    }

    /// Publish one bounded endpoint/error hint without writing model output
    /// into the chat lane or leaking credential/response bodies into status.
    fn native_ai_status_action(
        &self,
        generation: u64,
    ) -> impl FnOnce(String) + Send + 'static {
        let editor = self.clone();
        let config_id = self.common.config.get_untracked().id;
        create_ext_action(self.scope, move |notice: String| {
            if editor.ai_generation.get_untracked() == generation
                && editor.common.config.get_untracked().id == config_id
            {
                editor
                    .common
                    .inline_completion
                    .update(|data| data.provider_notice = notice);
            }
        })
    }

    fn next_inline_completion(&self) {
        if self
            .common
            .inline_completion
            .with_untracked(|c| c.status == InlineCompletionStatus::Inactive)
        {
            return;
        }

        self.common.inline_completion.update(|c| {
            c.next();
        });
    }

    fn previous_inline_completion(&self) {
        if self
            .common
            .inline_completion
            .with_untracked(|c| c.status == InlineCompletionStatus::Inactive)
        {
            return;
        }

        self.common.inline_completion.update(|c| {
            c.previous();
        });
    }

    pub fn cancel_inline_completion(&self) {
        self.ai_auto_timer.set(TimerToken::INVALID);
        if let Some(cancel) = self.ai_gateway_cancel.get_untracked() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        self.ai_generation.update(|g| *g = g.wrapping_add(1));
        self.common.proxy.notification(
            lapce_rpc::proxy::ProxyNotification::CancelInlineCompletion {},
        );
        if self
            .common
            .inline_completion
            .with_untracked(|c| c.status == InlineCompletionStatus::Inactive)
        {
            return;
        }

        self.common.inline_completion.update(|c| {
            c.cancel();
        });

        self.doc().clear_inline_completion();
    }

    /// Entry point shared by the manual command and the edit hooks. Manual
    /// invocation (Alt+Backslash) fires immediately; edit hooks only arm the
    /// debounce timer so inference starts after a typing pause.
    fn update_inline_completion(&self, trigger_kind: InlineCompletionTriggerKind) {
        let ai = self
            .common
            .config
            .get_untracked()
            .effective_ai_autocomplete();
        match trigger_kind {
            InlineCompletionTriggerKind::Invoked => {
                self.ai_auto_timer.set(TimerToken::INVALID);
                self.request_inline_completion(trigger_kind);
            }
            InlineCompletionTriggerKind::Automatic => {
                // Every typed character and edit lands here (receive_char,
                // run_edit_command). Keep a visible suggestion correct at
                // once, whether or not auto-trigger will request a new one.
                let session_active =
                    self.common.inline_completion.with_untracked(|c| {
                        c.status != InlineCompletionStatus::Inactive
                    });
                let plan = crate::inline_completion::automatic_edit_plan(
                    ai.enabled,
                    ai.auto_trigger,
                    session_active,
                );
                if plan.refresh_visible {
                    self.refresh_visible_inline_completion();
                }
                if plan.schedule_request {
                    self.schedule_auto_inline_completion(
                        ai.auto_trigger_debounce_ms,
                    );
                }
            }
            _ => {}
        }
    }

    /// Build the current auto-trigger context. Kept in one place so the
    /// scheduling and firing checks can never drift apart.
    fn auto_trigger_context(&self) -> crate::inline_completion::AutoTriggerContext {
        let config = self.common.config.get_untracked();
        let doc = self.doc();
        crate::inline_completion::AutoTriggerContext {
            ai_enabled: config.ai_autocomplete.enabled,
            auto_trigger: config.ai_autocomplete.auto_trigger,
            insert_mode: self.get_mode() == Mode::Insert,
            is_remote: self.common.workspace.kind.is_remote(),
            completion_popup_open: self.common.completion.with_untracked(|c| {
                c.status != crate::completion::CompletionStatus::Inactive
            }),
            has_file_path: doc.content.with_untracked(|c| c.path().is_some()),
            buffer_loaded: doc.loaded(),
        }
    }

    /// Arm (or re-arm) the debounce timer. Each keystroke supersedes the
    /// previous token, so only the final pause after a burst fires.
    fn schedule_auto_inline_completion(&self, debounce_ms: u64) {
        if !crate::inline_completion::auto_trigger_allowed(
            &self.auto_trigger_context(),
        ) {
            return;
        }
        let editor = self.clone();
        let timer = self.ai_auto_timer;
        let token = exec_after(
            Duration::from_millis(debounce_ms.clamp(50, 2000)),
            move |token| {
                if timer.try_get_untracked() == Some(token) {
                    editor.fire_auto_inline_completion();
                }
            },
        );
        self.ai_auto_timer.set(token);
    }

    /// The debounce elapsed without a newer keystroke. Re-validate everything:
    /// the popup may have opened or the mode may have changed meanwhile.
    fn fire_auto_inline_completion(&self) {
        self.ai_auto_timer.set(TimerToken::INVALID);
        if self.editor_tab_id.try_get_untracked().is_none() {
            return;
        }
        if !crate::inline_completion::auto_trigger_allowed(
            &self.auto_trigger_context(),
        ) {
            return;
        }
        self.request_inline_completion(InlineCompletionTriggerKind::Automatic);
    }

    /// Re-evaluate the ghost text already on screen against the buffer after
    /// an edit or cursor move, without requesting anything. A mismatch hides
    /// it; a matching typed prefix shrinks it.
    fn refresh_visible_inline_completion(&self) {
        if self.get_mode() != Mode::Insert {
            self.cancel_inline_completion();
            return;
        }
        let doc = self.doc();
        if !doc.loaded() {
            return;
        }
        let Some(path) = doc.content.with_untracked(|c| c.path().cloned()) else {
            return;
        };
        let offset = self.cursor().with_untracked(|c| c.offset());
        let line = doc.buffer.with_untracked(|b| b.line_of_offset(offset));
        let inline_completion = self.common.inline_completion;
        let relevant = inline_completion.with_untracked(|completion| {
            let c_line = doc
                .buffer
                .with_untracked(|b| b.line_of_offset(completion.start_offset));
            completion.status != InlineCompletionStatus::Inactive
                && line == c_line
                && completion.path == path
        });
        if relevant {
            let config = self.common.config.get_untracked();
            crate::inline_completion::update_batched(
                inline_completion,
                |completion| {
                    completion.update_inline_completion(&config, &doc, offset);
                },
            );
        } else if inline_completion
            .with_untracked(|c| c.status != InlineCompletionStatus::Inactive)
        {
            // A suggestion on another line or file no longer applies.
            self.cancel_inline_completion();
        }
    }

    /// Request local AI ghost text for the current cursor position. Automatic
    /// requests fail silently (they are speculative); manual ones cancel the
    /// visible completion on guard failures.
    fn request_inline_completion(&self, trigger_kind: InlineCompletionTriggerKind) {
        let automatic = trigger_kind == InlineCompletionTriggerKind::Automatic;
        let request_config_id = self.common.config.get_untracked().id;
        let ai = self
            .common
            .config
            .get_untracked()
            .effective_ai_autocomplete();
        if !ai.enabled {
            self.cancel_inline_completion();
            return;
        }
        if automatic && !ai.auto_trigger {
            // No new request, but a manual (Alt+\) suggestion may be on
            // screen: refresh or hide it for this edit instead of leaving
            // stale ghost text behind.
            self.refresh_visible_inline_completion();
            return;
        }

        if self.get_mode() != Mode::Insert {
            self.cancel_inline_completion();
            return;
        }

        let doc = self.doc();
        let path = match if doc.loaded() {
            doc.content.with_untracked(|c| c.path().cloned())
        } else {
            None
        } {
            Some(path) => path,
            None => return,
        };

        let offset = self.cursor().with_untracked(|c| c.offset());
        let line = doc
            .buffer
            .with_untracked(|buffer| buffer.line_of_offset(offset));
        let position = doc
            .buffer
            .with_untracked(|buffer| buffer.offset_to_position(offset));

        let inline_completion = self.common.inline_completion;
        let doc = self.doc();

        // Update the inline completion's text if it's already active to avoid flickering
        let has_relevant = inline_completion.with_untracked(|completion| {
            let c_line = doc.buffer.with_untracked(|buffer| {
                buffer.line_of_offset(completion.start_offset)
            });
            completion.status != InlineCompletionStatus::Inactive
                && line == c_line
                && completion.path == path
        });
        if has_relevant {
            let config = self.common.config.get_untracked();
            crate::inline_completion::update_batched(
                inline_completion,
                |completion| {
                    completion.update_inline_completion(&config, &doc, offset);
                },
            );
        }

        self.ai_generation.update(|g| *g = g.wrapping_add(1));
        let generation = self.ai_generation.get_untracked();
        let generation_signal = self.ai_generation;
        let rev = doc.rev();
        let editor = self.clone();
        // Bound UTF-8 context before tokenization or transport; no
        // entire-repository context. Slice bounds land on char boundaries.
        let (prefix, suffix) = doc.buffer.with_untracked(|b| {
            let rope = b.text();
            let start = rope
                .next_codepoint_offset(offset.saturating_sub(16384))
                .unwrap_or(0)
                .min(offset);
            let end = rope
                .prev_codepoint_offset((offset + 8193).min(rope.len()))
                .unwrap_or(rope.len())
                .max(offset);
            (
                rope.slice_to_cow(start..offset).into_owned(),
                rope.slice_to_cow(offset..end).into_owned(),
            )
        });
        let gateway_messages = if ai.backend == "openai" {
            Some(crate::ghost_gateway::messages(&prefix, &suffix))
        } else {
            None
        };
        let gateway_suffix = suffix.clone();
        let request = if ai.backend == "ollama" {
            // Native network lane, with bounded context and no local model.
            // Canonical primary/fallback transport is handled app-side below;
            // other key-less endpoints retain the existing worker path.
            // Unknown backend strings stay on the on-device lane.
            lapce_ai::Request {
                model: std::path::PathBuf::new(),
                tokenizer: std::path::PathBuf::new(),
                prefix,
                suffix,
                prefix_tokens: ai.prefix_tokens,
                suffix_tokens: ai.suffix_tokens,
                max_tokens: ai.max_tokens,
                // The dispatcher owns the worker job identity used for
                // cooperative cancellation; zero means untagged here.
                request_id: 0,
                messages: None,
                remote: Some(lapce_ai::ollama::RemoteFim {
                    endpoint: ai.endpoint.clone(),
                    model: ai.remote_model.clone(),
                    timeout_ms: ai.timeout_ms,
                }),
            }
        } else if gateway_messages.is_some() {
            lapce_ai::Request {
                model: Default::default(),
                tokenizer: Default::default(),
                prefix,
                suffix,
                prefix_tokens: 0,
                suffix_tokens: 0,
                max_tokens: ai.max_tokens,
                request_id: 0,
                messages: None,
                remote: None,
            }
        } else {
            let root = match lapce_core::directory::Directory::data_local_directory()
            {
                Some(p) => p.join("ai-models"),
                None => return,
            };
            if lapce_ai::catalog::find(&ai.local_model)
                .is_none_or(|entry| entry.chat)
                && ai.model_path.is_empty()
            {
                return;
            }
            let installed = std::fs::read(
                root.join(format!("installed-{}.json", ai.local_model)),
            )
            .or_else(|e| {
                if ai.local_model == "qwen-fim-1.5b" {
                    std::fs::read(root.join("installed.json"))
                } else {
                    Err(e)
                }
            })
            .ok()
            .and_then(|b| serde_json::from_slice::<lapce_ai::Installed>(&b).ok());
            let model = if ai.model_path.is_empty() {
                match installed.as_ref() {
                    Some(i) => i.model.clone(),
                    None => return,
                }
            } else {
                std::path::PathBuf::from(&ai.model_path)
            };
            let tokenizer = if ai.tokenizer_path.is_empty() {
                match installed.as_ref() {
                    Some(i) => i.tokenizer.clone(),
                    None => return,
                }
            } else {
                std::path::PathBuf::from(&ai.tokenizer_path)
            };
            lapce_ai::Request {
                model,
                tokenizer,
                prefix,
                suffix,
                prefix_tokens: ai.prefix_tokens,
                suffix_tokens: ai.suffix_tokens,
                max_tokens: ai.max_tokens,
                // The dispatcher owns the worker job identity used for
                // cooperative cancellation; zero means untagged here.
                request_id: 0,
                messages: None,
                remote: None,
            }
        };
        let ai_request = match serde_json::to_string(&request) {
            Ok(s) => s,
            Err(_) => return,
        };
        let path2 = path.clone();
        let send = create_ext_action(
            self.scope,
            move |items: Vec<lsp_types::InlineCompletionItem>| {
                let config = editor.common.config.get_untracked();
                if config.id != request_config_id
                    || generation_signal.get_untracked() != generation
                    || doc.rev() != rev
                    || editor.doc().buffer_id != doc.buffer_id
                    || editor.cursor().with_untracked(|c| c.offset()) != offset
                    || !config.ai_autocomplete.enabled
                    || (automatic && !config.ai_autocomplete.auto_trigger)
                    || (automatic
                        && editor.common.completion.with_untracked(|c| {
                            c.status != crate::completion::CompletionStatus::Inactive
                        }))
                {
                    return;
                }
                drop(config);

                let items = doc.buffer.with_untracked(|buffer| {
                    items
                        .into_iter()
                        .map(|item| InlineCompletionItem::from_lsp(buffer, item))
                        .collect()
                });
                crate::inline_completion::update_batched(inline_completion, |c| {
                    c.set_items(items, offset, path2);
                    c.update_doc(&doc, offset);
                });
            },
        );

        inline_completion.update(|c| c.status = InlineCompletionStatus::Started);

        if ai.backend == "ollama"
            && crate::chat::fallback_target(&ai.endpoint).is_some()
        {
            if let Some(old) = self.ai_gateway_cancel.get_untracked() {
                old.store(true, std::sync::atomic::Ordering::Release);
            }
            let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.ai_gateway_cancel.set(Some(cancelled.clone()));
            let status = self.native_ai_status_action(generation);
            std::thread::spawn(move || {
                let result =
                    crate::ghost_gateway::native_with_fallback(&request, cancelled);
                let items = match result {
                    Ok((text, source)) => {
                        status(if source != ai.endpoint {
                            "Ghost AI: llm fallback (auto)".into()
                        } else {
                            "Ghost AI: ai.izdrail.com".into()
                        });
                        let text = lapce_ai::ollama::clean(&text, &gateway_suffix);
                        if text.is_empty() {
                            Vec::new()
                        } else {
                            vec![lsp_types::InlineCompletionItem {
                                insert_text: text,
                                filter_text: None,
                                range: Some(lsp_types::Range::new(
                                    position, position,
                                )),
                                command: None,
                                insert_text_format: Some(
                                    lsp_types::InsertTextFormat::PLAIN_TEXT,
                                ),
                            }]
                        }
                    }
                    Err(error) => {
                        if error != "Cancelled" {
                            status("Ghost AI: request failed".into());
                        }
                        Vec::new()
                    }
                };
                send(items);
            });
            return;
        }
        if let Some(messages) = gateway_messages {
            if let Some(old) = self.ai_gateway_cancel.get_untracked() {
                old.store(true, std::sync::atomic::Ordering::Release);
            }
            let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.ai_gateway_cancel.set(Some(cancelled.clone()));
            let status = self.native_ai_status_action(generation);
            std::thread::spawn(move || {
                let result = crate::ghost_gateway::complete_with_source(
                    &ai.endpoint,
                    &ai.remote_model,
                    &messages,
                    ai.max_tokens,
                    ai.timeout_ms,
                    cancelled,
                );
                let text = match result {
                    Ok((text, source)) => {
                        if crate::chat::fallback_target(&ai.endpoint).is_some() {
                            status(if source != ai.endpoint {
                                "Ghost AI: llm fallback (auto)".into()
                            } else {
                                "Ghost AI: ai.izdrail.com".into()
                            });
                        }
                        Some(text)
                    }
                    Err(error) => {
                        if error != "Cancelled"
                            && crate::chat::fallback_target(&ai.endpoint).is_some()
                        {
                            status("Ghost AI: request failed".into());
                        }
                        None
                    }
                };
                let items = text
                    .map(|text| lapce_ai::ollama::clean(&text, &gateway_suffix))
                    .filter(|text| !text.is_empty())
                    .map(|text| {
                        vec![lsp_types::InlineCompletionItem {
                            insert_text: text,
                            filter_text: None,
                            range: Some(lsp_types::Range::new(position, position)),
                            command: None,
                            insert_text_format: Some(
                                lsp_types::InsertTextFormat::PLAIN_TEXT,
                            ),
                        }]
                    })
                    .unwrap_or_default();
                send(items);
            });
            return;
        }

        self.common.proxy.get_inline_completions(
            path,
            position,
            trigger_kind,
            ai_request,
            move |res| {
                if let Ok(ProxyResponse::GetInlineCompletions {
                    completions: items,
                }) = res
                {
                    let items = match items {
                        lsp_types::InlineCompletionResponse::Array(items) => items,
                        // Currently does not have any relevant extra fields
                        lsp_types::InlineCompletionResponse::List(items) => {
                            items.items
                        }
                    };
                    send(items);
                } else {
                    tracing::warn!("Local AI completion failed (check model installation and paths)");
                    send(Vec::new());
                }
            },
        );
    }

    /// Supercomplete: after an accepted ghost text, ask the model to
    /// predict the next edit anywhere in the bounded context. Ollama lane
    /// only; the raw reply is parsed and located editor-side, so the worker
    /// and RPC layers carry no next-edit knowledge. v1 surfaces the
    /// prediction through the existing ghost-text machinery at the located
    /// range; accepting applies the replacement in place (no cursor jump).
    fn request_next_edit(&self) {
        let request_config_id = self.common.config.get_untracked().id;
        let ai = self
            .common
            .config
            .get_untracked()
            .effective_ai_autocomplete();
        if !ai.enabled
            || !ai.next_edit
            || !["ollama", "openai"].contains(&ai.backend.as_str())
        {
            return;
        }
        if self.get_mode() != Mode::Insert {
            return;
        }
        let doc = self.doc();
        if !doc.loaded() {
            return;
        }
        let Some(path) = doc.content.with_untracked(|c| c.path().cloned()) else {
            return;
        };
        let offset = self.cursor().with_untracked(|c| c.offset());
        let position = doc
            .buffer
            .with_untracked(|buffer| buffer.offset_to_position(offset));
        // Same char-bounded window the ghost-text lane sends; the model's
        // <old> anchor must come from inside it, and we locate it there.
        let window_bounds = move |buffer: &lapce_core::buffer::Buffer| {
            let rope = buffer.text();
            let start = rope
                .next_codepoint_offset(offset.saturating_sub(16384))
                .unwrap_or(0)
                .min(offset);
            let end = rope
                .prev_codepoint_offset((offset + 8193).min(rope.len()))
                .unwrap_or(rope.len())
                .max(offset);
            (start, end)
        };
        let (prefix, suffix) = doc.buffer.with_untracked(|buffer| {
            let (start, end) = window_bounds(buffer);
            let rope = buffer.text();
            (
                rope.slice_to_cow(start..offset).into_owned(),
                rope.slice_to_cow(offset..end).into_owned(),
            )
        });
        let history: Vec<crate::inline_completion::EditRecord> = self
            .ai_edit_history
            .get_untracked()
            .records()
            .cloned()
            .collect();
        let language = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_string();
        let messages = crate::inline_completion::next_edit_messages(
            &language, &prefix, &suffix, &history,
        );
        let request = lapce_ai::Request {
            model: std::path::PathBuf::new(),
            tokenizer: std::path::PathBuf::new(),
            // Chat lane: prefix/suffix ride inside the user message instead.
            prefix: String::new(),
            suffix: String::new(),
            prefix_tokens: 0,
            suffix_tokens: 0,
            max_tokens: 256,
            // The dispatcher owns the worker job identity used for
            // cooperative cancellation; zero means untagged here.
            request_id: 0,
            messages: Some(messages.clone()),
            remote: Some(lapce_ai::ollama::RemoteFim {
                endpoint: ai.endpoint.clone(),
                model: ai.remote_model.clone(),
                timeout_ms: ai.timeout_ms,
            }),
        };
        let ai_request = match serde_json::to_string(&request) {
            Ok(s) => s,
            Err(_) => return,
        };
        self.ai_generation.update(|g| *g = g.wrapping_add(1));
        let generation = self.ai_generation.get_untracked();
        let rev = doc.rev();
        let buffer_id = doc.buffer_id;
        let editor = self.clone();
        let inline_completion = self.common.inline_completion;
        let path_for_items = path.clone();
        // Proxy callbacks must be Send: all Rc state lives in the ext
        // action, which runs back on the UI thread; the outer closure only
        // carries the raw reply text across.
        let send = create_ext_action(self.scope, move |raw: String| {
            let Some(edit) = crate::inline_completion::parse_next_edit(&raw) else {
                return;
            };
            let doc = editor.doc();
            // Anchor offsets are only valid against the exact buffer the
            // model saw; any edit since discards the prediction.
            if !crate::inline_completion::prediction_is_current(
                generation,
                editor.ai_generation.get_untracked(),
                offset,
                editor.cursor().with_untracked(|c| c.offset()),
            ) || editor.get_mode() != Mode::Insert
                || editor.common.config.get_untracked().id != request_config_id
                || doc.buffer_id != buffer_id
                || doc.rev() != rev
            {
                return;
            }
            let item = doc.buffer.with_untracked(|buffer| {
                let (start, end) = window_bounds(buffer);
                let window = buffer.text().slice_to_cow(start..end).into_owned();
                let span = if edit.old.is_empty() {
                    offset..offset
                } else {
                    let mut matches = window.match_indices(&edit.old);
                    let Some((first, _)) = matches.next() else {
                        return None;
                    };
                    if matches.next().is_some() {
                        // Anchor is not unique: refuse to guess.
                        return None;
                    }
                    start + first..start + first + edit.old.len()
                };
                Some(InlineCompletionItem {
                    insert_text: edit.new.clone(),
                    filter_text: None,
                    range: Some(span),
                    command: None,
                    insert_text_format: Some(
                        lsp_types::InsertTextFormat::PLAIN_TEXT,
                    ),
                })
            });
            let Some(item) = item else {
                return;
            };
            crate::inline_completion::update_batched(inline_completion, |c| {
                c.set_items(im::vector![item], offset, path_for_items);
                c.update_doc(&doc, offset);
            });
        });
        if ai.backend == "ollama"
            && crate::chat::fallback_target(&ai.endpoint).is_some()
        {
            if let Some(old) = self.ai_gateway_cancel.get_untracked() {
                old.store(true, std::sync::atomic::Ordering::Release);
            }
            let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.ai_gateway_cancel.set(Some(cancelled.clone()));
            let status = self.native_ai_status_action(generation);
            std::thread::spawn(move || {
                match crate::ghost_gateway::native_with_fallback(&request, cancelled)
                {
                    Ok((raw, source)) => {
                        status(if source != ai.endpoint {
                            "Ghost AI: llm fallback (auto)".into()
                        } else {
                            "Ghost AI: ai.izdrail.com".into()
                        });
                        send(raw);
                    }
                    Err(error) => {
                        if error != "Cancelled" {
                            status("Ghost AI: request failed".into());
                        }
                    }
                }
            });
            return;
        }
        if ai.backend == "openai" {
            if let Some(old) = self.ai_gateway_cancel.get_untracked() {
                old.store(true, std::sync::atomic::Ordering::Release);
            }
            let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
            self.ai_gateway_cancel.set(Some(cancelled.clone()));
            let status = self.native_ai_status_action(generation);
            std::thread::spawn(move || {
                match crate::ghost_gateway::complete_with_source(
                    &ai.endpoint,
                    &ai.remote_model,
                    &messages,
                    256,
                    ai.timeout_ms,
                    cancelled,
                ) {
                    Ok((raw, source)) => {
                        if crate::chat::fallback_target(&ai.endpoint).is_some() {
                            status(if source != ai.endpoint {
                                "Ghost AI: llm fallback (auto)".into()
                            } else {
                                "Ghost AI: ai.izdrail.com".into()
                            });
                        }
                        send(raw);
                    }
                    Err(error) => {
                        if error != "Cancelled"
                            && crate::chat::fallback_target(&ai.endpoint).is_some()
                        {
                            status("Ghost AI: request failed".into());
                        }
                    }
                }
            });
            return;
        }
        self.common.proxy.get_inline_completions(
            path,
            position,
            InlineCompletionTriggerKind::Invoked,
            ai_request,
            move |res| {
                // The dispatcher wraps the raw reply as one item at the
                // cursor; only its text (the model contract) matters here.
                let Ok(ProxyResponse::GetInlineCompletions {
                    completions: lsp_types::InlineCompletionResponse::Array(items),
                }) = res
                else {
                    return;
                };
                let Some(raw) = items.into_iter().next().map(|i| i.insert_text)
                else {
                    return;
                };
                send(raw);
            },
        );
    }

    /// Check if there are inline completions that are being rendered
    fn has_inline_completions(&self) -> bool {
        self.common.inline_completion.with_untracked(|completion| {
            completion.status != InlineCompletionStatus::Inactive
                && !completion.items.is_empty()
        })
    }

    /// The stale-edit gate for one accept of `item`, shared by the accept
    /// path and the resolve callback. Server `additionalTextEdits` are
    /// positions in the buffer at request time; the decision itself lives
    /// in `crate::completion::accept_gate` (unit-tested there).
    fn accept_gate_for(
        &self,
        source: crate::completion_sources::CompletionSource,
        has_source_guard: bool,
        snapshot: Option<crate::completion::RevSnapshot>,
        item: &CompletionItem,
    ) -> crate::completion::AcceptGate {
        let doc = self.doc();
        let is_projection = doc.projection.get_untracked().is_some();
        doc.buffer.with_untracked(|buffer| {
            let ends: Vec<usize> = item
                .additional_text_edits
                .as_ref()
                .into_iter()
                .flatten()
                .map(|edit| buffer.offset_of_position(&edit.range.end))
                .collect();
            crate::completion::accept_gate(
                source,
                has_source_guard,
                is_projection,
                snapshot,
                buffer,
                &ends,
            )
        })
    }

    pub fn select_completion(&self) {
        let source_guard = self
            .common
            .completion
            .with_untracked(|completion| completion.source_guard.clone());
        if source_guard.as_ref().is_some_and(|guard| !guard.current())
            || self.common.completion.with_untracked(|completion| {
                completion.source_guard.is_some()
                    && completion.latest_editor_id != Some(self.id())
            })
        {
            self.cancel_completion();
            return;
        }
        let item = self
            .common
            .completion
            .with_untracked(|c| c.current_item().cloned());
        let snapshot = self
            .common
            .completion
            .with_untracked(|c| c.session_snapshot);
        self.cancel_completion();
        let doc = self.doc();
        if let Some(item) = item {
            // Projected (Blade) sessions keep their own freshness check, the
            // source guard: their edit ranges are in source coordinates, not
            // in this buffer's.
            // Native items carry their own strict revision check
            // (native_php_revision, enforced in apply). Every other source
            // goes through this gate, so a future source that sets
            // additionalTextEdits is never left ungated.
            if self.accept_gate_for(
                item.source,
                source_guard.is_some(),
                snapshot,
                &item.item,
            ) == crate::completion::AcceptGate::RefuseReRequest
            {
                // The text above the cursor changed since the server
                // computed its import edit: applying it would land in the
                // wrong place. Refuse and ask the server again.
                tracing::debug!("stale completion edit refused; re-requesting");
                self.update_completion(true);
                return;
            }
            if item.source == crate::completion_sources::CompletionSource::Lsp
                && item.item.data.is_some()
            {
                let editor = self.clone();
                let rev = doc.buffer.with_untracked(|buffer| buffer.rev());
                let path = doc.content.with_untracked(|c| c.path().cloned());
                let offset = self.cursor().with_untracked(|c| c.offset());
                let buffer = doc.buffer;
                let content = doc.content;
                let send = create_ext_action(self.scope, move |item| {
                    if source_guard.as_ref().is_some_and(|guard| !guard.current()) {
                        return;
                    }
                    if editor.cursor().with_untracked(|c| c.offset() != offset) {
                        return;
                    }
                    if buffer.with_untracked(|b| b.rev()) != rev
                        || content.with_untracked(|content| {
                            content.path() != path.as_ref()
                        })
                    {
                        return;
                    }
                    // Servers often deliver additionalTextEdits only in the
                    // resolved item: check those too against the session
                    // snapshot before anything is applied.
                    if editor.accept_gate_for(
                        crate::completion_sources::CompletionSource::Lsp,
                        source_guard.is_some(),
                        snapshot,
                        &item,
                    ) == crate::completion::AcceptGate::RefuseReRequest
                    {
                        tracing::debug!("stale resolved completion edit refused; re-requesting");
                        editor.update_completion(true);
                        return;
                    }
                    if let Some(guard) = source_guard {
                        editor.common.internal_command.send(
                            InternalCommand::ApplyProjectionCompletion {
                                editor_id: editor.id(),
                                item,
                                guard,
                            },
                        );
                        return;
                    }
                    let item = editor.class_row_import_guard(&item);
                    if let Err(err) = editor.apply_completion_item(&item) {
                        tracing::error!("{:?}", err);
                    }
                });
                self.common.proxy.completion_resolve(
                    item.plugin_id,
                    item.item.clone(),
                    move |result| {
                        let resolved =
                            if let Ok(ProxyResponse::CompletionResolveResponse {
                                item,
                            }) = result
                            {
                                *item
                            } else {
                                item.item.clone()
                            };
                        // PHPantom 1.0.0's resolve can return a class row
                        // with the WRONG symbol's identity and stripped
                        // edits; merge_resolved_item keeps the listed
                        // identity for those rows and adopts the resolved
                        // item for every other row (the gate re-checks the
                        // merged edits before apply).
                        let item =
                            crate::completion::merge_resolved_item(&item.item, resolved);
                        send(item);
                    },
                );
            } else {
                let item = if item.source
                    == crate::completion_sources::CompletionSource::Lsp
                {
                    self.class_row_import_guard(&item.item)
                } else {
                    item.item.clone()
                };
                if let Err(err) = self.apply_completion_item(&item) {
                    tracing::error!("{:?}", err);
                }
            }
        }
    }

    pub fn cancel_completion(&self) {
        if self.common.completion.with_untracked(|c| c.status)
            == CompletionStatus::Inactive
        {
            return;
        }
        self.common.completion.update(|c| {
            c.cancel();
        });

        self.doc().clear_completion_lens()
    }

    /// Snippets (imported from VS Code extensions) and words from this
    /// buffer, offered next to the LSP results.
    fn local_completion_items(
        &self,
        path: &std::path::Path,
        start_offset: usize,
        offset: usize,
    ) -> im::Vector<crate::completion::ScoredCompletionItem> {
        self.local_completion_items_for(&self.doc(), path, start_offset, offset)
    }

    fn local_completion_items_for(
        &self,
        doc: &Doc,
        path: &std::path::Path,
        start_offset: usize,
        offset: usize,
    ) -> im::Vector<crate::completion::ScoredCompletionItem> {
        use crate::{
            completion::ScoredCompletionItem,
            completion_sources::{
                CompletionSource, MAX_SCAN_BYTES, buffer_words, leading_indent,
                php_variable_items, profile_items, snippet_items, word_items,
            },
        };
        let (
            words,
            snippets,
            keywords,
            blade_vars,
            alpine_props,
            json_items,
            yaml_items,
        ) = doc.syntax.with_untracked(|syntax| {
            doc.buffer.with_untracked(|buffer| {
                let end_offset = buffer.next_code_boundary(offset);
                let len = buffer.len();
                // Leave the word being typed out so it does not suggest itself.
                let mut text = String::new();
                text.push_str(&buffer.slice_to_cow(
                    start_offset.saturating_sub(MAX_SCAN_BYTES / 2)..start_offset,
                ));
                text.push(' ');
                text.push_str(&buffer.slice_to_cow(
                    end_offset..len.min(end_offset + MAX_SCAN_BYTES / 2),
                ));
                let lang = lapce_proxy::buffer::language_id_from_path(path);
                let is_blade =
                    crate::builtin_snippets::snippet_language(path, "php")
                        == "blade";
                let mut words = word_items(&buffer_words(&text));
                if lang == Some("php") && !is_blade {
                    words.extend(php_variable_items(&text));
                }
                // The syntax worker refreshes this snapshot when project markers
                // change. Never scan directories or read composer.lock on the UI
                // thread just because the user started a completion session.
                let project = &syntax.project;
                let before_cursor = buffer.slice_to_cow(0..offset);
                let keywords = lang
                    .map(|l| profile_items(l, &project, &before_cursor))
                    .unwrap_or_default();
                if lang == Some("php") {
                    if let Some(items) = crate::laravel_completion::facade_items(
                        &before_cursor,
                        project.laravel,
                    ) {
                        return (
                            Vec::new(),
                            Vec::new(),
                            items,
                            Vec::new(),
                            Vec::new(),
                            Vec::new(),
                            Vec::new(),
                        );
                    }
                }
                // theme.json / block.json schema keys and values.
                let json_items = crate::project_completion::json_schema_items(
                    path,
                    &before_cursor,
                );
                // Symfony config/services/routes YAML schema keys and values.
                let yaml_items =
                    crate::project_completion::symfony_yaml_schema_items(
                        self.common.workspace.path.as_deref(),
                        path,
                        &before_cursor,
                    );

                let line = buffer.line_of_offset(start_offset);
                let line_text = buffer.line_content(line);
                let indent = leading_indent(&line_text).to_string();
                // Text of the current line up to the cursor, for
                // project-aware contexts like `route('...')`.
                let line_before = buffer
                    .slice_to_cow(buffer.offset_of_line(line)..offset)
                    .to_string();
                // `.blade.php` is PHP for imported snippets but has its own bundled pack.
                let snippet_lang =
                    lang.map(|l| crate::builtin_snippets::snippet_language(path, l));
                // Snippet bodies for Blade start with `@` or `<`; replace the one typed.
                let range_start = if start_offset > 0
                    && crate::builtin_snippets::replaces_leading_char(
                        snippet_lang.unwrap_or(""),
                        buffer
                            .slice_to_cow(start_offset - 1..start_offset)
                            .chars()
                            .next(),
                    ) {
                    start_offset - 1
                } else {
                    start_offset
                };
                let range = lsp_types::Range {
                    start: buffer.offset_to_position(range_start),
                    end: buffer.offset_to_position(offset),
                };
                let snippets = match lang {
                    Some(lang) => {
                        let loaded = lapce_core::textmate::loaded();
                        let mut all = loaded.snippets_for(lang);
                        all.extend(crate::builtin_snippets::for_context(
                            snippet_lang.unwrap_or(lang),
                            &project,
                        ));
                        let mut items = snippet_items(&all, &indent, range);
                        if lang == "php" && !is_blade {
                            // The accepted lexer identifies a PHP-only buffer;
                            // a snippet inside it does not need another open tag.
                            crate::completion_sources::php_snippet_open_tag(
                                &mut items,
                                lapce_core::lexilla::is_pure_php(&before_cursor),
                            );
                        }
                        items
                    }
                    None => Vec::new(),
                };
                // Blade views: variables the view defines above the
                // cursor (assignments, loop variables, @props, @inject).
                let blade_vars = if is_blade {
                    crate::project_completion::blade_variables(
                        &before_cursor,
                        &line_before,
                    )
                } else {
                    Vec::new()
                };
                // Alpine: properties of the nearest enclosing x-data,
                // inside an Alpine expression attribute value.
                let alpine_props =
                    crate::project_completion::alpine_data_property_items(
                        &before_cursor,
                        &line_before,
                        self.common.workspace.path.as_deref(),
                    );
                (
                    words,
                    snippets,
                    keywords,
                    blade_vars,
                    alpine_props,
                    json_items,
                    yaml_items,
                )
            })
        });
        let wrap = |item, source| ScoredCompletionItem {
            item,
            plugin_id: lapce_rpc::plugin::PluginId(0),
            source,
            score: 0,
            label_score: 0,
            indices: Vec::new(),
            show_on_empty: false,
        };
        snippets
            .into_iter()
            .map(|i| wrap(i, CompletionSource::Snippet))
            .chain(keywords.into_iter().map(|i| {
                let member = i
                    .label_details
                    .as_ref()
                    .and_then(|d| d.description.as_ref())
                    .is_some_and(|d| {
                        d.starts_with("Illuminate\\Support\\Facades\\")
                    });
                let mut w = wrap(
                    i,
                    if member {
                        CompletionSource::Project
                    } else {
                        CompletionSource::Keyword
                    },
                );
                w.show_on_empty = member;
                w
            }))
            .chain(
                blade_vars
                    .into_iter()
                    .map(|i| wrap(i, CompletionSource::Project)),
            )
            .chain(
                alpine_props
                    .into_iter()
                    .map(|i| wrap(i, CompletionSource::Project)),
            )
            .chain(json_items.into_iter().map(|i| {
                // Schema keys/values are context-exact: offer them on the
                // bare quote too.
                let mut w = wrap(i, CompletionSource::Project);
                w.show_on_empty = true;
                w
            }))
            .chain(yaml_items.into_iter().map(|i| {
                // Same context-exact offering as the JSON schema items.
                let mut w = wrap(i, CompletionSource::Project);
                w.show_on_empty = true;
                w
            }))
            .chain(words.into_iter().map(|i| wrap(i, CompletionSource::Word)))
            .collect()
    }

    /// Update the displayed autocompletion box
    /// Sends a request to the LSP for completion information
    fn update_completion(&self, display_if_empty_input: bool) {
        if self.doc().projection.get_untracked().is_some() {
            self.update_projection_completion(display_if_empty_input);
            return;
        }
        if self.get_mode() != Mode::Insert {
            self.cancel_completion();
            return;
        }

        let doc = self.doc();
        let path = match if doc.loaded() {
            doc.content.with_untracked(|c| c.path().cloned())
        } else {
            None
        } {
            Some(path) => path,
            None => return,
        };

        let offset = self.cursor().with_untracked(|c| c.offset());
        let ws_root = self.common.workspace.path.clone();
        let (start_offset, input, char, tag_ctx, project_ctx, json_ctx, yaml_ctx) =
            doc.buffer.with_untracked(|buffer| {
                // Blade words cover hyphenated snippet prefixes (`x-da`) and
                // dotted component tag names (`<x-forms.in`, `<livewire:admin.us`).
                let start_offset =
                    completion_word_start(buffer, Some(&path), offset);
                let end_offset = buffer.next_code_boundary(offset);
                let input =
                    buffer.slice_to_cow(start_offset..end_offset).to_string();
                let char = if start_offset == 0 {
                    "".to_string()
                } else {
                    buffer
                        .slice_to_cow(start_offset - 1..start_offset)
                        .to_string()
                };
                // `<x-` ends in `-`, which is not a trigger char, but the
                // component list should open there too.
                let tag_ctx =
                    crate::builtin_snippets::snippet_language(&path, "php")
                        == "blade"
                        && start_offset > 0
                        && {
                            let line_start = buffer
                                .offset_of_line(buffer.line_of_offset(start_offset));
                            crate::builtin_snippets::tag_name_context(
                                &buffer.slice_to_cow(line_start..start_offset),
                            )
                        };
                // `route('`, `@include('`, `wire:model="..."` and friends: the
                // project has items for an empty quoted argument, so open on
                // the bare quote too.
                let project_ctx =
                    crate::project_completion::php_completion_path(&path) && {
                        let line_start =
                            buffer.offset_of_line(buffer.line_of_offset(offset));
                        crate::project_completion::context(
                            &buffer.slice_to_cow(line_start..offset),
                        )
                        .is_some()
                    };
                // theme.json / block.json complete schema keys on the bare
                // quote and enum values after the colon.
                let json_ctx = crate::project_completion::json_schema_path(&path);
                // Symfony YAML config files complete schema keys and values.
                let yaml_ctx = crate::project_completion::symfony_yaml_schema_path(
                    ws_root.as_deref(),
                    &path,
                );
                (
                    start_offset,
                    input,
                    char,
                    tag_ctx,
                    project_ctx,
                    json_ctx,
                    yaml_ctx,
                )
            });
        let php_request = if crate::project_completion::php_completion_path(&path)
            && !path.to_string_lossy().ends_with(".blade.php")
        {
            let prefix = doc.buffer.with_untracked(|b| {
                let start = b
                    .text()
                    .at_or_next_codepoint_boundary(offset.saturating_sub(256))
                    .unwrap_or(offset);
                b.slice_to_cow(start..offset).to_string()
            });
            let current = doc.syntax.with_untracked(|s| {
                if s.rev == doc.rev() {
                    s.current_php_context()
                        .map(|c| c.completion_allowed(offset))
                } else {
                    None
                }
            });
            let allowed = current == Some(true);
            let (context, scope) = doc.syntax.with_untracked(|s| {
                (s.rev == doc.rev())
                    .then(|| s.current_php_context())
                    .flatten()
                    .map(|context| {
                        (
                            context.cursor_context(offset),
                            context.completion_scope(offset),
                        )
                    })
                    .unwrap_or_default()
            });
            let context = if allowed {
                context
            } else {
                Some(lapce_php::CursorContext::NonPhp(lapce_php::Context::Html))
            };
            let mut request = crate::php_completion::request(
                &prefix,
                context,
                scope.class.clone(),
            );
            request.revision = Some(doc.rev());
            request.current_namespace = scope.namespace.clone();
            request.imports = scope.imports.clone();
            // Proxy reports canonical workspace paths; canonical root is
            // attached by the background response path, not via UI-thread I/O.
            request.workspace_root = ws_root.clone();
            if crate::php_completion::class_position(&request) {
                request.source = doc.buffer.with_untracked(|buffer| {
                    (buffer.text().len() <= 256 * 1024)
                        .then(|| std::sync::Arc::<str>::from(buffer.text().slice_to_cow(..).into_owned()))
                });
                request.import_context = request.source.as_deref().map(lapce_php::import::ImportContext::parse);
            }
            let receiver = crate::php_completion::receiver(&prefix);
            let property_receiver = crate::php_completion::this_property_receiver(&prefix)
                .zip(scope.class.clone());
            if matches!(
                request.context,
                Some(
                    lapce_php::CursorContext::InstanceMember
                        | lapce_php::CursorContext::StaticMember
                )
            ) {
                request.owner = match receiver {
                    "$this" | "self" | "static" => scope.class,
                    "parent" => scope.parent,
                    _ if receiver.starts_with('$') => {
                        scope.variable_types.get(receiver).and_then(|ty| {
                            (!matches!(
                                ty.name.to_ascii_lowercase().as_str(),
                                "int"
                                    | "string"
                                    | "float"
                                    | "bool"
                                    | "array"
                                    | "mixed"
                                    | "object"
                                    | "callable"
                                    | "iterable"
                                    | "void"
                                    | "null"
                                    | "false"
                                    | "true"
                                    | "never" | "boolean" | "integer" | "double" | "resource"
                            ))
                            .then(|| match ty.name.to_ascii_lowercase().as_str() {
                                "self" | "static" => scope.class.clone(),
                                "parent" => scope.parent.clone(),
                                _ => Some(lapce_php::resolve_completion_name(&ty.name, &scope.namespace, &scope.imports)),
                            }).flatten()
                        })
                    }
                    _ if !receiver.is_empty() && !receiver.starts_with('$') => {
                        Some(lapce_php::resolve_completion_name(
                            receiver,
                            &scope.namespace,
                            &scope.imports,
                        ))
                    }
                    _ => None,
                };
            }
            crate::php_completion::apply_call_receiver(
                &mut request,
                &prefix,
                receiver,
                property_receiver,
            );
            request.variables = scope.variables;
            request.unsaved = doc.syntax.with_untracked(|s| {
                s.current_php_context()
                    .filter(|_| s.rev == doc.rev())
                    .map(|context| {
                        context
                            .completion_declarations()
                            .into_iter()
                            .map(|(name, qualified, kind)| {
                                lapce_rpc::proxy::PhpIndexSymbol {
                                    path: path.clone(),
                                    name,
                                    qualified,
                                    kind,
                                    namespace: String::new(),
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
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            });
            let members = doc.syntax.with_untracked(|s| {
                s.current_php_context()
                    .filter(|_| s.rev == doc.rev())
                    .map(|context| request.owner.as_deref().map(|owner|context.completion_members_for(offset,owner)).unwrap_or_default())
                    .unwrap_or_default()
            });
            request.unsaved.extend(
                members
                    .into_iter()
                    .filter(|(_, owner, _, _, _)| {
                        request.owner.as_deref() == Some(owner.as_str())
                    })
                    .map(|(name, owner, kind, is_static, visibility)| {
                        lapce_rpc::proxy::PhpIndexSymbol {
                            path: path.clone(),
                            qualified: format!("{owner}::{name}"),
                            name,
                            kind,
                            namespace: String::new(),
                            container: Some(owner),
                            visibility,
                            is_static,
                            alias: None,
                            target: None,
                            attributes: vec![],
                            byte: 0,
                            end: 0,
                            line: 0,
                            column: 0,
                        }
                    }),
            );
            Some((
                request,
                crate::php_completion::trigger_session(&prefix, current),
            ))
        } else {
            None
        };
        if !display_if_empty_input
            && input.is_empty()
            && char != "."
            && char != ":"
            && !tag_ctx
            && !project_ctx
            && !json_ctx
            && !yaml_ctx
            && !php_request.as_ref().is_some_and(|(_, trigger)| *trigger)
        {
            self.cancel_completion();
            return;
        }

        if self.common.completion.with_untracked(|completion| {
            completion.status != CompletionStatus::Inactive
                && completion.offset == start_offset
                && completion.path == path
        }) {
            self.common.completion.update(|completion| {
                completion.update_input(input.clone());

                if !completion.input_items.contains_key("") {
                    let start_pos = doc.buffer.with_untracked(|buffer| {
                        buffer.offset_to_position(start_offset)
                    });
                    completion.request(
                        self.id(),
                        &self.common.proxy,
                        path.clone(),
                        "".to_string(),
                        start_pos,
                    );
                }

                if !completion.input_items.contains_key(&input) {
                    let position = doc
                        .buffer
                        .with_untracked(|buffer| buffer.offset_to_position(offset));
                    completion.request(
                        self.id(),
                        &self.common.proxy,
                        path.clone(),
                        input,
                        position,
                    );
                }
            });
            let cursor_offset = self.cursor().with_untracked(|c| c.offset());
            self.common
                .completion
                .get_untracked()
                .update_document_completion(self, cursor_offset);

            self.request_project_completion(&doc, &path, offset);
            if let Some((request, _)) = php_request {
                self.request_php_completion(&doc, &path, request);
            }
            return;
        }

        let doc = self.doc();
        let local_items = self.local_completion_items(&path, start_offset, offset);
        self.common.completion.update(|completion| {
            completion.path.clone_from(&path);
            completion.offset = start_offset;
            completion.input.clone_from(&input);
            completion.status = CompletionStatus::Started;
            completion.input_items.clear();
            completion.local_items = local_items;
            completion.native_items.clear();
            completion.project_items.clear();
            completion.project_only = false;
            completion.project_kind = None;
            completion.php_context = php_request
                .as_ref()
                .and_then(|(request, _)| request.context.clone());
            completion.request_id += 1;
            // One snapshot covers every item this session can serve. Items
            // are cached per input in input_items; both maps are cleared
            // right here when a session starts, and late responses from an
            // older session are dropped by request_id in receive(). Every
            // request of a session goes out at a rev at or after this
            // snapshot's rev, so "text above the cursor line unchanged
            // since session start" implies "unchanged since any request of
            // the session": one snapshot is enough, no per-item snapshots.
            completion.session_snapshot = Some(doc.buffer.with_untracked(|buffer| {
                crate::completion::RevSnapshot::capture(buffer, offset)
            }));
            let start_pos = doc
                .buffer
                .with_untracked(|buffer| buffer.offset_to_position(start_offset));
            completion.request(
                self.id(),
                &self.common.proxy,
                path.clone(),
                "".to_string(),
                start_pos,
            );

            if !input.is_empty() {
                let position = doc
                    .buffer
                    .with_untracked(|buffer| buffer.offset_to_position(offset));
                completion.request(
                    self.id(),
                    &self.common.proxy,
                    path.clone(),
                    input,
                    position,
                );
            }
            // Show the local items right away; a plain Blade file has no
            // LSP server, so no response would ever refresh the list.
            completion.filter_items();
        });
        self.request_project_completion(&doc, &path, offset);
        if let Some((request, _)) = php_request {
            self.request_php_completion(&doc, &path, request);
        }
    }

    fn request_project_completion(
        &self,
        doc: &Doc,
        path: &std::path::Path,
        offset: usize,
    ) {
        let editor_id = self.id();
        let Some(root) = self.common.workspace.path.clone() else {
            return;
        };
        let line = doc.buffer.with_untracked(|buffer| {
            let offset =
                crate::completion_rank::project_offset(offset, buffer.len());
            let start = buffer.offset_of_line(buffer.line_of_offset(offset));
            buffer.slice_to_cow(start..offset).into_owned()
        });
        let completion = self.common.completion;
        completion
            .update(|c| c.project_generation = c.project_generation.wrapping_add(1));
        let generation = completion.with_untracked(|c| c.project_generation);
        let kind = (line.len() <= 4096)
            .then(|| crate::project_completion::context(&line))
            .flatten();
        if kind.is_none() {
            self.common.completion.update(|c| {
                c.project_items.clear();
                c.project_only = false;
                c.project_kind = None;
                c.filter_items();
            });
            return;
        }
        let tag_only = crate::builtin_snippets::snippet_language(path, "php")
            == "blade"
            && matches!(
                crate::project_completion::context(&line),
                Some(
                    crate::project_completion::Kind::ComponentTag
                        | crate::project_completion::Kind::LivewireTag
                )
            );
        completion.update(|c| {
            c.set_project_context(kind, tag_only);
        });
        // At most one scan and one live retry per completion window. Every
        // keystroke supersedes the prior retry, including editor switches.
        if completion.with_untracked(|c| c.project_scan.busy()) {
            let exhausted = completion
                .try_update(|c| {
                    c.project_wait_since
                        .get_or_insert_with(std::time::Instant::now)
                        .elapsed()
                        > Duration::from_secs(10)
                })
                .unwrap_or(true);
            if exhausted {
                return;
            }
            let editor = self.clone();
            let doc = doc.clone();
            let path = path.to_owned();
            exec_after(Duration::from_millis(50), move |_| {
                if completion.with_untracked(|c| {
                    c.status != CompletionStatus::Inactive
                        && c.project_generation == generation
                        && c.latest_editor_id == Some(editor_id)
                }) {
                    editor.request_project_completion(&doc, &path, offset);
                }
            });
            return;
        }
        completion.update(|c| c.project_wait_since = None);
        let (session, input) =
            completion.with_untracked(|c| (c.request_id, c.input.clone()));
        let debounce_input = input.clone();
        let rev = doc.rev();
        let source = doc.clone();
        let origin_id = self.doc().buffer_id;
        let editor = self.clone();
        let path = path.to_owned();
        let scope = self.common.scope;
        // Debounce on the UI event loop, but run every filesystem-backed
        // catalog lookup on a worker. No UI signal is accessed by the worker.
        exec_after(Duration::from_millis(35), move |_| {
            if completion.with_untracked(|c| {
                c.status == CompletionStatus::Inactive
                    || c.request_id != session
                    || c.input != debounce_input
                    || c.project_generation != generation
            }) {
                return;
            }
            if completion.with_untracked(|c| c.project_scan.busy()) {
                return;
            }
            let Some(scan_token) =
                completion.try_update(|c| c.project_scan.begin()).flatten()
            else {
                return;
            };
            let send = create_ext_action(
                scope,
                move |items: Vec<CompletionItem>| {
                    if !completion
                        .try_update(|c| c.project_scan.finish(scan_token))
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let current = completion.with_untracked(|c| {
                        crate::completion::project_result_current(
                            c.status != CompletionStatus::Inactive,
                            session,
                            c.request_id,
                            rev,
                            source.rev(),
                            &input,
                            &c.input,
                        ) && c.latest_editor_id == Some(editor_id)
                            && !c.source_guard.as_ref().is_some_and(|g| !g.current())
                            && editor.doc().buffer_id == origin_id
                    });
                    if !current {
                        return;
                    }
                    completion.update(|c| {
                    c.project_items = items.into_iter().map(|item| crate::completion::ScoredCompletionItem {
                        item, plugin_id: PluginId(0), source: crate::completion_sources::CompletionSource::Project,
                        score: 0, label_score: 0, indices: Vec::new(), show_on_empty: true,
                    }).collect();
                    c.filter_items();
                });
                },
            );
            rayon::spawn(move || {
                // Explicit, bounded synthetic acceptance hook. Never set by settings.
                if path
                    .file_name()
                    .is_some_and(|name| name == "SlowScanController.php")
                {
                    if let Ok(delay) =
                        std::env::var("GRAVITY_QA_PROJECT_SCAN_DELAY_MS")
                    {
                        if let Ok(delay) = delay.parse::<u64>() {
                            eprintln!(
                                "QA_PROJECT_SCAN sleeping_ms={}",
                                delay.min(5000)
                            );
                            std::thread::sleep(Duration::from_millis(
                                delay.min(5000),
                            ));
                        }
                    }
                }
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        crate::project_completion::items(&root, Some(&path), &line)
                    }));
                if result.is_err() {
                    eprintln!("Project completion scan panicked; discarded");
                }
                send(result.unwrap_or_default());
            });
        });
    }

    fn request_php_completion(
        &self,
        doc: &Doc,
        path: &std::path::Path,
        request: crate::php_completion::Request,
    ) {
        let completion = self.common.completion;
        let rev = doc.rev();
        let doc = doc.clone();
        let path = path.to_owned();
        let request_id = completion.with_untracked(|c| c.request_id);
        completion.update(|c| {
            c.native_generation += 1;
            c.php_context = request.context.clone();
            if matches!(
                request.context,
                Some(
                    lapce_php::CursorContext::Variable
                        | lapce_php::CursorContext::NonPhp(_)
                )
            ) {
                c.receive_native(
                    request_id,
                    crate::php_completion::candidates(&request, vec![]),
                );
            }
        });
        let native_generation = completion.with_untracked(|c| c.native_generation);
        if matches!(
            request.context,
            Some(
                lapce_php::CursorContext::NonPhp(_)
                    | lapce_php::CursorContext::Variable
            )
        ) {
            return;
        }
        let (kinds, static_only) = crate::php_completion::query_filters(&request);
        let container = request.owner.clone().or_else(|| request.receiver_class.clone());
        let receiver_property = request.receiver_property.clone();
        let receiver_function = request.receiver_function.clone();
        let receiver_namespace = request.current_namespace.clone();
        let allow_nonpublic = request.allow_nonpublic;
        let scoped = crate::php_completion::class_position(&request);
        let preferred_namespace = (scoped && !request.current_namespace.is_empty()).then(|| request.current_namespace.clone());
        let preferred_imports = if scoped { request.imports.values().cloned().collect() } else { vec![] };
        let workspace_root = request.workspace_root.clone();
        let send = create_ext_action(
            self.common.scope,
            move |(state, symbols, canonical_root): (
                String,
                Vec<lapce_rpc::proxy::PhpIndexSymbol>,
                Option<std::path::PathBuf>,
            )| {
                let mut request = request.clone();
                request.workspace_root = canonical_root;
                if doc.rev() != rev {
                    return;
                }
                completion.update(|c| {
                    if c.path == path
                        && c.request_id == request_id
                        && c.native_generation == native_generation
                    {
                        c.native_state = Some(state.clone());
                        c.receive_native(
                            request_id,
                            crate::php_completion::candidates(&request, symbols),
                        );
                    }
                });
            },
        );
        let prefix = completion.with_untracked(|c| {
            c.input
                .trim_start_matches('$')
                .trim_start_matches('\\')
                .to_owned()
        });
        let proxy = self.common.proxy.clone();
        let guard = self.doc();
        let delay = if completion.with_untracked(|c| c.input.is_empty()) {
            0
        } else {
            35
        };
        exec_after(Duration::from_millis(delay), move |_| {
            if guard.rev() != rev
                || completion.with_untracked(|c| {
                    c.request_id != request_id
                        || c.native_generation != native_generation
                        || c.status == CompletionStatus::Inactive
                })
            {
                return;
            }
            proxy.request_async(
                lapce_rpc::proxy::ProxyRequest::PhpCompletionQuery {
                    preferred_namespace,
                    preferred_imports,
                    token: prefix,
                    kinds,
                    container,
                    receiver_property,
                    resolve_concrete: false,
                    receiver_function,
                    receiver_namespace,
                    static_only,
                    allow_nonpublic,
                    limit: 1000,
                },
                move |response| {
                    if let Ok(ProxyResponse::PhpIndexQuery { state, symbols }) =
                        response
                    {
                        let canonical_root = workspace_root.as_deref().and_then(|root| root.canonicalize().ok()).or_else(|| workspace_root.clone());
                        send((state, symbols, canonical_root));
                    }
                },
            );
        });
    }

    fn update_projection_completion(&self, display_if_empty_input: bool) {
        self.cancel_completion();
        if self.get_mode() != Mode::Insert {
            return;
        }
        let Some((source, offset, current)) = self.navigation_request() else {
            return;
        };
        if !source.loaded() {
            return;
        }
        let Some(path) = source
            .content
            .with_untracked(|content| content.path().cloned())
        else {
            return;
        };
        let (start, input, trigger) = source.buffer.with_untracked(|buffer| {
            let start = completion_word_start(buffer, Some(&path), offset);
            let end = buffer.next_code_boundary(offset);
            let trigger =
                start > 0 && matches!(buffer.text().byte_at(start - 1), b'.' | b':');
            (start, buffer.slice_to_cow(start..end).to_string(), trigger)
        });
        if !display_if_empty_input && input.is_empty() && !trigger {
            return;
        }
        let origin = self.doc();
        let display = self.cursor().with_untracked(|cursor| cursor.offset());
        let Some(binding) = origin.projection.get_untracked() else {
            return;
        };
        let Some(anchor) = binding.projection.borrow().navigation_anchor(display)
        else {
            return;
        };
        let Some(range) = binding
            .projection
            .borrow()
            .completion_display_range(&anchor, start..offset)
        else {
            return;
        };
        let cursor = self.cursor();
        let guard = crate::rename::SourceRenameGuard::new(Rc::new(move || {
            cursor.try_get_untracked().is_some() && current()
        }));
        let locals = self.local_completion_items_for(&source, &path, start, offset);
        let position = source
            .buffer
            .with_untracked(|buffer| buffer.offset_to_position(offset));
        self.common.completion.update(|completion| {
            completion.path = path.clone();
            completion.offset = range.start;
            completion.input = input.clone();
            completion.status = CompletionStatus::Started;
            completion.source_guard = Some(guard);
            completion.input_items.clear();
            completion.local_items = locals;
            completion.request_id += 1;
            // Same invariant as the main-session capture above: one
            // snapshot covers every item this session can serve.
            completion.session_snapshot = Some(source.buffer.with_untracked(|buffer| {
                crate::completion::RevSnapshot::capture(buffer, offset)
            }));
            completion.request(
                self.id(),
                &self.common.proxy,
                path.clone(),
                input,
                position,
            );
            completion.filter_items();
        });
        self.request_project_completion(&source, &path, offset);
        self.common
            .completion
            .get_untracked()
            .update_document_completion(self, display);
    }

    /// Check if there are completions that are being rendered
    fn has_completions(&self) -> bool {
        self.common.completion.with_untracked(|completion| {
            completion.status != CompletionStatus::Inactive
                && !completion.filtered_items.is_empty()
        })
    }

    /// Apply-time post-condition for server class rows: the inserted name
    /// must resolve to the row's class in the CURRENT buffer. Thin wrapper
    /// over completion::guard_class_item, which owns the logic and the
    /// item-level tests. Blade/projected sessions are skipped there and
    /// stay UNGUARDED (recorded limitation: the race and the resolve bug
    /// can still bite inside @php blocks).
    fn class_row_import_guard(&self, item: &CompletionItem) -> CompletionItem {
        let projected = self.doc().projection.get_untracked().is_some();
        let buffer = self
            .doc()
            .buffer
            .with_untracked(|buffer| buffer.to_string());
        crate::completion::guard_class_item(
            item,
            crate::completion_sources::CompletionSource::Lsp,
            projected,
            &buffer,
        )
    }

    pub(crate) fn apply_completion_item(
        &self,
        item: &CompletionItem,
    ) -> anyhow::Result<()> {
        if self.doc().projection.get_untracked().is_some() {
            let item = self.projection_completion_item(item)?;
            self.apply_completion_item_to_view(&item)
        } else {
            self.apply_completion_item_to_view(item)
        }
    }

    pub(crate) fn projection_completion_preview(
        &self,
        item: &CompletionItem,
    ) -> Option<String> {
        let mapped = self.projection_completion_item(item).ok()?;
        if mapped
            .additional_text_edits
            .as_ref()
            .is_some_and(|edits| !edits.is_empty())
        {
            return None;
        }
        let Some(CompletionTextEdit::Edit(edit)) = &mapped.text_edit else {
            return None;
        };
        let doc = self.doc();
        let offset = self.cursor().with_untracked(|cursor| cursor.offset());
        let prefix = doc.buffer.with_untracked(|buffer| {
            let start = buffer.offset_of_position(&edit.range.start);
            let end = buffer.offset_of_position(&edit.range.end);
            (start <= offset
                && end == offset
                && buffer.next_code_boundary(offset) == offset)
                .then(|| buffer.slice_to_cow(start..offset).to_string())
        })?;
        crate::completion::projection_lens_suffix(&mapped, &prefix)
    }

    fn projection_completion_item(
        &self,
        item: &CompletionItem,
    ) -> anyhow::Result<CompletionItem> {
        let origin = self.doc();
        let display = self.cursor().with_untracked(|cursor| cursor.offset());
        let (source, offset) = origin
            .projection_navigation_source(display)
            .ok_or_else(|| anyhow::anyhow!("stale completion source"))?;
        let binding = origin
            .projection
            .get_untracked()
            .ok_or_else(|| anyhow::anyhow!("missing projection"))?;
        let projection = binding.projection.borrow();
        let anchor = projection
            .navigation_anchor(display)
            .ok_or_else(|| anyhow::anyhow!("completion header"))?;
        let map =
            |edit: &lsp_types::TextEdit| -> anyhow::Result<lsp_types::TextEdit> {
                let range = source
                    .buffer
                    .with_untracked(|buffer| {
                        let start = buffer.offset_of_position(&edit.range.start);
                        let end = buffer.offset_of_position(&edit.range.end);
                        (buffer.offset_to_position(start) == edit.range.start
                            && buffer.offset_to_position(end) == edit.range.end)
                            .then_some(start..end)
                    })
                    .ok_or_else(|| anyhow::anyhow!("invalid completion range"))?;
                let range = projection
                    .completion_display_range(&anchor, range)
                    .ok_or_else(|| {
                        anyhow::anyhow!("completion edit outside current excerpt")
                    })?;
                let range = origin.buffer.with_untracked(|buffer| {
                    lsp_types::Range::new(
                        buffer.offset_to_position(range.start),
                        buffer.offset_to_position(range.end),
                    )
                });
                Ok(lsp_types::TextEdit::new(range, edit.new_text.clone()))
            };
        let mut mapped = item.clone();
        let primary = match &item.text_edit {
            Some(CompletionTextEdit::Edit(edit)) => edit.clone(),
            Some(CompletionTextEdit::InsertAndReplace(edit)) => {
                let position = source
                    .buffer
                    .with_untracked(|buffer| buffer.offset_to_position(offset));
                let replace = projection_completion_replace_edit(edit, position)
                    .ok_or_else(|| {
                        anyhow::anyhow!("invalid insert/replace completion")
                    })?;
                // Both alternatives must round-trip in the source and fit the
                // current excerpt, even though acceptance uses replace semantics.
                map(&lsp_types::TextEdit::new(edit.insert, String::new()))?;
                replace
            }
            None => source.buffer.with_untracked(|buffer| {
                let path = source
                    .content
                    .with_untracked(|content| content.path().cloned());
                lsp_types::TextEdit::new(
                    lsp_types::Range::new(
                        buffer.offset_to_position(completion_word_start(
                            buffer,
                            path.as_deref(),
                            offset,
                        )),
                        buffer.offset_to_position(buffer.next_code_boundary(offset)),
                    ),
                    item.insert_text
                        .clone()
                        .unwrap_or_else(|| item.label.clone()),
                )
            }),
        };
        let position = source
            .buffer
            .with_untracked(|buffer| buffer.offset_to_position(offset));
        anyhow::ensure!(
            projection_completion_primary_range(primary.range, position),
            "invalid primary completion range"
        );
        mapped.text_edit = Some(CompletionTextEdit::Edit(map(&primary)?));
        mapped.additional_text_edits = item
            .additional_text_edits
            .as_ref()
            .map(|edits| edits.iter().map(map).collect::<anyhow::Result<Vec<_>>>())
            .transpose()?;
        let Some(CompletionTextEdit::Edit(primary)) = &mapped.text_edit else {
            unreachable!()
        };
        anyhow::ensure!(
            projection_completion_disjoint(
                std::iter::once(primary.range).chain(
                    mapped
                        .additional_text_edits
                        .iter()
                        .flatten()
                        .map(|edit| edit.range)
                )
            ),
            "overlapping completion edits"
        );
        Ok(mapped)
    }

    fn apply_completion_item_to_view(
        &self,
        item: &CompletionItem,
    ) -> anyhow::Result<()> {
        let doc = self.doc();
        if let Some(revision) = item.data.as_ref().and_then(|data| data.get("native_php_revision")).and_then(serde_json::Value::as_u64) {
            anyhow::ensure!(revision == doc.rev(), "native PHP completion is stale; request completion again");
        }
        let buffer = doc.buffer.get_untracked();
        let cursor = self.cursor().get_untracked();
        let path = doc.content.with_untracked(|c| c.path().cloned());
        // Get all the edits which would be applied in places other than right where the cursor is
        let additional_edit: Vec<_> = item
            .additional_text_edits
            .as_ref()
            .into_iter()
            .flatten()
            .map(|edit| {
                let selection = lapce_core::selection::Selection::region(
                    buffer.offset_of_position(&edit.range.start),
                    buffer.offset_of_position(&edit.range.end),
                );
                (selection, edit.new_text.as_str())
            })
            .collect::<Vec<(lapce_core::selection::Selection, &str)>>();

        let text_format = item
            .insert_text_format
            .unwrap_or(lsp_types::InsertTextFormat::PLAIN_TEXT);
        if let Some(edit) = &item.text_edit {
            match edit {
                CompletionTextEdit::Edit(edit) => {
                    let offset = cursor.offset();
                    let start_offset =
                        completion_word_start(&buffer, path.as_deref(), offset);
                    let end_offset = buffer.next_code_boundary(offset);
                    let edit_start = buffer.offset_of_position(&edit.range.start);
                    let edit_end = buffer.offset_of_position(&edit.range.end);

                    // The edit starts at the earlier of the word start and the
                    // item's own range start (a hyphenated Blade prefix or an
                    // LSP range that begins before the word).
                    let (origin, end) = if doc.projection.get_untracked().is_some() {
                        // This range was checked in canonical source coordinates.
                        // Do not widen a suffix-only server edit to the whole word.
                        (edit_start, edit_end)
                    } else {
                        (
                            snippet_origin(start_offset, edit_start),
                            end_offset.max(edit_end),
                        )
                    };
                    let selection =
                        lapce_core::selection::Selection::region(origin, end);
                    match text_format {
                        lsp_types::InsertTextFormat::PLAIN_TEXT => {
                            self.do_edit(
                                &selection,
                                &[
                                    &[(selection.clone(), edit.new_text.as_str())][..],
                                    &additional_edit[..],
                                ]
                                .concat(),
                            );
                            return Ok(());
                        }
                        lsp_types::InsertTextFormat::SNIPPET => {
                            self.completion_apply_snippet(
                                &edit.new_text,
                                &selection,
                                additional_edit,
                                origin,
                            )?;
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                CompletionTextEdit::InsertAndReplace(_) => (),
            }
        }

        let offset = cursor.offset();
        let start_offset = completion_word_start(&buffer, path.as_deref(), offset);
        let end_offset = buffer.next_code_boundary(offset);
        let selection = Selection::region(start_offset, end_offset);

        // Servers such as PHPantom send `insertText` with a snippet format and
        // no textEdit (`make()$0`). Expand it like the textEdit path does
        // instead of inserting the tabstops as text.
        if text_format == lsp_types::InsertTextFormat::SNIPPET {
            if let Some(snippet) = item.insert_text.as_deref() {
                self.completion_apply_snippet(
                    snippet,
                    &selection,
                    additional_edit,
                    start_offset,
                )?;
                return Ok(());
            }
        }
        self.do_edit(
            &selection,
            &[
                &[(
                    selection.clone(),
                    item.insert_text.as_deref().unwrap_or(item.label.as_str()),
                )][..],
                &additional_edit[..],
            ]
            .concat(),
        );
        Ok(())
    }

    /// Expands the Emmet-style abbreviation before the caret (HTML), keeping
    /// the current line's indentation on every generated line.
    pub fn expand_emmet(&self) -> bool {
        let offset = self.cursor().get_untracked().offset();
        let doc = self.doc();
        let (line_start, before) = doc.buffer.with_untracked(|b| {
            let line = b.line_of_offset(offset);
            let start = b.offset_of_line(line);
            (start, b.slice_to_cow(start..offset).to_string())
        });
        let Some((char_idx, abbr)) =
            crate::emmet::abbreviation_before_cursor(&before)
        else {
            return false;
        };
        let indent = doc.buffer.with_untracked(|b| b.indent_unit().to_string());
        let is_css = match doc.content.get_untracked() {
            DocContent::File { path, .. } => matches!(
                lapce_proxy::buffer::language_id_from_path(&path),
                Some("css" | "scss" | "less")
            ),
            _ => false,
        };
        let expanded = if is_css {
            crate::emmet::expand_css(&abbr)
        } else {
            crate::emmet::expand_html(&abbr, &indent)
        };
        let Some(expanded) = expanded else {
            return false;
        };
        let base: String =
            before.chars().take_while(|c| c.is_whitespace()).collect();
        let snippet = expanded.replace('\n', &format!("\n{base}"));
        // `char_idx` counts chars; convert to a byte offset within the line.
        let byte_idx: usize =
            before.chars().take(char_idx).map(char::len_utf8).sum();
        let start = line_start + byte_idx;
        let selection = Selection::region(start, offset);
        self.completion_apply_snippet(&snippet, &selection, Vec::new(), start)
            .is_ok()
    }

    pub fn completion_apply_snippet(
        &self,
        snippet: &str,
        selection: &Selection,
        additional_edit: Vec<(Selection, &str)>,
        start_offset: usize,
    ) -> anyhow::Result<()> {
        let snippet = Snippet::from_str(snippet)?;
        let text = snippet.text();
        let mut cursor = self.cursor().get_untracked();
        let old_cursor = cursor.mode.clone();
        let (b_text, delta, inval_lines) = self
            .doc()
            .do_completion_raw_edit(
                &cursor,
                &[
                    &[(selection.clone(), text.as_str())][..],
                    &additional_edit[..],
                ]
                .concat(),
            )
            .ok_or_else(|| anyhow::anyhow!("not edited"))?;

        let selection = selection.apply_delta(&delta, true, InsertDrift::Default);

        let mut transformer = Transformer::new(&delta);
        let offset = transformer.transform(start_offset, false);
        // Safety net: tab stops must stay inside the new text, or the next
        // paint asks the rope for an offset past its end.
        let new_len = self.doc().buffer.with_untracked(|b| b.len());
        let (stops, mirrors) = snippet.stops(offset);
        let snippet_tabs = clamp_snippet_tabs(stops, new_len);
        let mirrors = clamp_snippet_tabs(mirrors, new_len);

        let doc = self.doc();
        if snippet_tabs.is_empty() {
            doc.buffer.update(|buffer| {
                cursor.update_selection(buffer, selection);
                buffer.set_cursor_before(old_cursor);
                buffer.set_cursor_after(cursor.mode.clone());
            });
            self.cursor().set(cursor);
            self.apply_deltas(&[(b_text, delta, inval_lines)]);
            return Ok(());
        }

        let mut selection = lapce_core::selection::Selection::new();
        let (_tab, (start, end)) = &snippet_tabs[0];
        let region = lapce_core::selection::SelRegion::new(*start, *end, None);
        selection.add_region(region);
        cursor.set_insert(selection);

        doc.buffer.update(|buffer| {
            buffer.set_cursor_before(old_cursor);
            buffer.set_cursor_after(cursor.mode.clone());
        });
        self.cursor().set(cursor);
        self.apply_deltas(&[(b_text, delta, inval_lines)]);
        let fresh = self.snippet.with_untracked(|s| s.is_none());
        self.add_snippet_placeholders(snippet_tabs);
        // Mirrors are tracked only for a snippet that starts a session. A
        // snippet nested in a live one could reuse its tab numbers.
        let active = self.snippet.with_untracked(|s| s.is_some());
        self.snippet_mirrors
            .set(if fresh && active { mirrors } else { Vec::new() });
        Ok(())
    }

    fn add_snippet_placeholders(
        &self,
        new_placeholders: Vec<(usize, (usize, usize))>,
    ) {
        self.snippet.update(|snippet| {
            if snippet.is_none() {
                if new_placeholders.len() > 1 {
                    *snippet = Some(new_placeholders);
                }
                return;
            }

            let placeholders = snippet.as_mut().unwrap();

            let mut current = 0;
            let offset = self.cursor().get_untracked().offset();
            for (i, (_, (start, end))) in placeholders.iter().enumerate() {
                if *start <= offset && offset <= *end {
                    current = i;
                    break;
                }
            }

            let v = placeholders.split_off(current);
            placeholders.extend_from_slice(&new_placeholders);
            placeholders.extend_from_slice(&v[1..]);
        });
    }

    pub fn do_edit(
        &self,
        selection: &Selection,
        edits: &[(impl AsRef<Selection>, &str)],
    ) {
        let mut cursor = self.cursor().get_untracked();
        let doc = self.doc();
        let (text, delta, inval_lines) =
            match doc.do_completion_raw_edit(&cursor, edits) {
                Some(e) => e,
                None => return,
            };
        // Feed the bounded next-edit history. Every edit source counts -
        // typing, accepted ghost text, completions - because the model only
        // needs "what changed lately", not who changed it.
        let mut history = self.ai_edit_history.get_untracked();
        for (sel, inserted) in edits {
            let sel = sel.as_ref();
            if sel.regions().is_empty() {
                continue;
            }
            history.record(sel.min_offset(), inserted);
        }
        self.ai_edit_history.set(history);
        let selection = selection.apply_delta(&delta, true, InsertDrift::Default);
        let old_cursor = cursor.mode.clone();
        doc.buffer.update(|buffer| {
            cursor.update_selection(buffer, selection);
            buffer.set_cursor_before(old_cursor);
            buffer.set_cursor_after(cursor.mode.clone());
        });
        self.cursor().set(cursor);

        self.apply_deltas(&[(text, delta, inval_lines)]);
    }

    pub fn do_text_edit(&self, edits: &[TextEdit]) {
        let (selection, edits) = self.doc().buffer.with_untracked(|buffer| {
            let selection = self.cursor().get_untracked().edit_selection(buffer);
            let edits = edits
                .iter()
                .map(|edit| {
                    let selection = lapce_core::selection::Selection::region(
                        buffer.offset_of_position(&edit.range.start),
                        buffer.offset_of_position(&edit.range.end),
                    );
                    (selection, edit.new_text.as_str())
                })
                .collect::<Vec<_>>();
            (selection, edits)
        });

        self.do_edit(&selection, &edits);
    }

    fn apply_deltas(&self, deltas: &[(Rope, RopeDelta, InvalLines)]) {
        if !deltas.is_empty() && !self.confirmed.get_untracked() {
            self.confirmed.set(true);
        }
        for (_, delta, _) in deltas {
            // self.inactive_apply_delta(delta);
            self.update_snippet_offset(delta);
            // self.update_breakpoints(delta);
        }
        // self.update_signature();
    }

    fn update_snippet_offset(&self, delta: &RopeDelta) {
        if self.snippet.with_untracked(|s| s.is_some()) {
            self.snippet_mirrors.update(|mirrors| {
                let mut transformer = Transformer::new(delta);
                for (_, (start, end)) in mirrors.iter_mut() {
                    *start = transformer.transform(*start, false);
                    *end = transformer.transform(*end, true);
                }
            });
            self.snippet.update(|snippet| {
                let mut transformer = Transformer::new(delta);
                *snippet = Some(
                    snippet
                        .as_ref()
                        .unwrap()
                        .iter()
                        .map(|(tab, (start, end))| {
                            (
                                *tab,
                                (
                                    transformer.transform(*start, false),
                                    transformer.transform(*end, true),
                                ),
                            )
                        })
                        .collect(),
                );
            });
        }
    }

    /// Linked placeholders: after the user edits the active stop, copy its text
    /// into every mirror of the same index. Called only from user edit paths,
    /// never from `apply_deltas`, so the mirror edit cannot re-enter itself.
    fn sync_snippet_mirrors(&self) {
        if self.snippet.with_untracked(|s| s.is_none()) {
            if self.snippet_mirrors.with_untracked(|m| !m.is_empty()) {
                self.snippet_mirrors.set(Vec::new());
            }
            return;
        }
        let mirrors = self.snippet_mirrors.get_untracked();
        if mirrors.is_empty() {
            return;
        }
        let offset = self.cursor().with_untracked(|c| c.offset());
        let active = self.snippet.with_untracked(|s| {
            s.as_ref().and_then(|stops| {
                stops
                    .iter()
                    .find(|(tab, (a, b))| *tab != 0 && *a <= offset && offset <= *b)
                    .copied()
            })
        });
        let Some((tab, (start, end))) = active else {
            return;
        };
        let doc = self.doc();
        let (text, edits) = doc.buffer.with_untracked(|buffer| {
            let all = buffer.slice_to_cow(0..buffer.len()).to_string();
            plan_mirror_edits(&all, tab, (start, end), &mirrors)
        });
        let edits = edits
            .into_iter()
            .map(|(a, b)| {
                let mut sel = Selection::new();
                sel.add_region(lapce_core::selection::SelRegion::new(a, b, None));
                sel
            })
            .collect::<Vec<_>>();
        if edits.is_empty() {
            return;
        }
        let selection = doc
            .buffer
            .with_untracked(|buffer| self.cursor().get_untracked().edit_selection(buffer));
        let pairs = edits
            .iter()
            .map(|sel| (sel, text.as_str()))
            .collect::<Vec<_>>();
        self.do_edit(&selection, &pairs);
    }

    fn do_go_to_location(
        &self,
        location: EditorLocation,
        edits: Option<Vec<TextEdit>>,
    ) {
        if let Some(position) = location.position {
            self.go_to_position(position, location.scroll_offset, edits);
        } else if let Some(edits) = edits.as_ref() {
            self.do_text_edit(edits);
        } else {
            let db: Arc<LapceDb> = use_context().unwrap();
            if let Ok(info) = db.get_doc_info(&self.common.workspace, &location.path)
            {
                self.go_to_position(
                    EditorPosition::Offset(info.cursor_offset),
                    Some(Vec2::new(info.scroll_offset.0, info.scroll_offset.1)),
                    edits,
                );
            }
        }
    }

    pub fn go_to_location(
        &self,
        location: EditorLocation,
        new_doc: bool,
        edits: Option<Vec<TextEdit>>,
    ) {
        if !new_doc {
            self.do_go_to_location(location, edits);
        } else {
            let loaded = self.doc().loaded;
            let editor = self.clone();
            self.scope.create_effect(move |prev_loaded| {
                if prev_loaded == Some(true) {
                    return true;
                }

                let loaded = loaded.get();
                if loaded {
                    editor.do_go_to_location(location.clone(), edits.clone());
                }
                loaded
            });
        }
    }

    pub fn go_to_position(
        &self,
        position: EditorPosition,
        scroll_offset: Option<Vec2>,
        edits: Option<Vec<TextEdit>>,
    ) {
        let offset = self
            .doc()
            .buffer
            .with_untracked(|buffer| position.to_offset(buffer));
        let config = self.common.config.get_untracked();
        self.cursor().set(if config.core.modal {
            Cursor::new(CursorMode::Normal(offset), None, None)
        } else {
            Cursor::new(CursorMode::Insert(Selection::caret(offset)), None, None)
        });
        if let Some(scroll_offset) = scroll_offset {
            self.editor.scroll_to.set(Some(scroll_offset));
        }
        if let Some(edits) = edits.as_ref() {
            self.do_text_edit(edits);
        }
    }

    pub fn get_code_actions(&self) {
        let Some((doc, offset, request_current)) = self.navigation_request() else {
            return;
        };
        let path = match if doc.loaded() {
            doc.content.with_untracked(|c| c.path().cloned())
        } else {
            None
        } {
            Some(path) => path,
            None => return,
        };

        let exists = doc
            .code_actions()
            .with_untracked(|c| c.contains_key(&offset));

        if exists {
            return;
        }

        // insert some empty data, so that we won't make the request again
        doc.code_actions().update(|c| {
            c.insert(offset, (PluginId(0), im::Vector::new()));
        });

        let (position, rev, diagnostics) = doc.buffer.with_untracked(|buffer| {
            let position = buffer.offset_to_position(offset);
            let rev = doc.rev();

            // Diagnostics touching the caret, sent with the request so
            // the server can offer their quick fixes.
            let diagnostics = containing_spans(
                &doc.diagnostics().diagnostics_span.get_untracked(),
                offset,
            ).into_iter().filter(|d|d.source.as_deref()!=Some("native-php")).collect();

            (position, rev, diagnostics)
        });

        // Both closures are dispatched through create_ext_action: the proxy
        // callback must stay Send, so it cannot touch the Rc<Doc> directly.
        // The clone for the error path must precede the move into `send`.
        let doc_err = doc.clone();
        let send = create_ext_action(
            self.scope,
            move |resp: (PluginId, CodeActionResponse)| {
                if doc.rev() == rev {
                    doc.code_actions().update(|c| {
                        if request_current() {
                            c.insert(offset, (resp.0, resp.1.into()));
                        } else {
                            c.remove(&offset);
                        }
                    });
                }
            },
        );
        let send_err = create_ext_action(self.scope, move |()| {
            doc_err.code_actions().update(|c| {
                c.remove(&offset);
            });
        });

        self.common.proxy.get_code_actions(
            path,
            position,
            diagnostics,
            move |result| {
                match result {
                    Ok(ProxyResponse::GetCodeActionsResponse {
                        plugin_id,
                        resp,
                    }) => send((plugin_id, resp)),
                    // On error, drop the empty placeholder inserted above so
                    // the next caret move retries; otherwise this offset
                    // reports "no actions" forever (item 383).
                    other => {
                        tracing::warn!("code action request failed: {other:?}");
                        send_err(());
                    }
                }
            },
        );
    }

    pub(crate) fn show_projection_code_lens(&self, line: usize) {
        let origin = self.doc();
        let Some((plugin_id, offset, lenses)) =
            origin.display_code_lenses().get(&line).cloned()
        else {
            return;
        };
        let Some((source, source_offset)) =
            origin.projection_navigation_source(offset)
        else {
            return;
        };
        let origin_id = origin.buffer_id;
        let origin_rev = origin.rev();
        let source_id = source.buffer_id;
        let source_rev = source.rev();
        let cursor = self.cursor();
        let caret = cursor.with_untracked(|cursor| cursor.offset());
        let editor = self.clone();
        let guard = crate::rename::SourceRenameGuard::new(Rc::new(move || {
            if !cursor
                .try_get_untracked()
                .is_some_and(|cursor| cursor.offset() == caret)
            {
                return false;
            }
            let current = editor.doc();
            current.buffer_id == origin_id
                && current.rev() == origin_rev
                && current.projection_navigation_source(offset).is_some_and(
                    |(source, current_offset)| {
                        source.buffer_id == source_id
                            && source.rev() == source_rev
                            && current_offset == source_offset
                    },
                )
        }));
        self.common
            .internal_command
            .send(InternalCommand::ShowCodeActions {
                offset,
                mouse_click: true,
                plugin_id,
                code_actions: lenses
                    .into_iter()
                    .filter_map(|lens| {
                        lens.command.map(lsp_types::CodeActionOrCommand::Command)
                    })
                    .collect(),
                guard: Some((self.id(), guard)),
            });
    }

    pub fn show_code_actions(&self, mouse_click: bool) {
        let offset = self.cursor().with_untracked(|c| c.offset());
        let Some((doc, source_offset, current)) = self.navigation_request() else {
            return;
        };
        let guard = crate::rename::SourceRenameGuard::new(current);
        let editor_id = self.id();
        let code_actions = doc
            .code_actions()
            .with_untracked(|c| c.get(&source_offset).cloned());
        if let Some((plugin_id, code_actions)) = code_actions {
            if !code_actions.is_empty() {
                self.common.internal_command.send(
                    InternalCommand::ShowCodeActions {
                        offset,
                        mouse_click,
                        plugin_id,
                        code_actions,
                        guard: Some((editor_id, guard)),
                    },
                );
            }
        }
    }

    fn do_save(&self, after_action: impl FnOnce() + 'static) {
        self.doc().save(after_action);
    }

    pub fn save(
        &self,
        allow_formatting: bool,
        after_action: impl FnOnce() + 'static,
    ) {
        let doc = self.doc();
        if doc.projection.get_untracked().is_some() {
            doc.save_projection(after_action);
            return;
        }
        let is_pristine = doc.is_pristine();
        let content = doc.content.get_untracked();

        if let DocContent::Scratch { .. } = &content {
            self.common
                .internal_command
                .send(InternalCommand::SaveScratchDoc2 { doc });
            return;
        }

        if content.path().is_some() && is_pristine {
            return;
        }

        let config = self.common.config.get_untracked();
        let DocContent::File { path, .. } = content else {
            return;
        };

        // If we are disallowing formatting (such as due to a manual save without formatting),
        // then we skip normalizing line endings as a common reason for that is large files.
        // (but if the save is typical, even if config format_on_save is false, we normalize)
        if allow_formatting && config.editor.normalize_line_endings {
            self.run_edit_command(&EditCommand::NormalizeLineEndings);
        }

        // `.editorconfig`: end_of_line, trim_trailing_whitespace, insert_final_newline.
        if allow_formatting && !self.common.workspace.kind.is_remote() {
            self.apply_editorconfig_on_save(&path);
        }

        let rev = doc.rev();
        let format_on_save = allow_formatting && config.editor.format_on_save;
        if format_on_save {
            let editor = self.clone();
            let send = create_ext_action(self.scope, move |result| {
                if let Ok(Ok(ProxyResponse::GetDocumentFormatting { edits })) =
                    result
                {
                    let current_rev = editor.doc().rev();
                    if current_rev == rev {
                        editor.do_text_edit(&edits);
                    }
                }
                editor.do_save(after_action);
            });

            let (tx, rx) = crossbeam_channel::bounded(1);
            let proxy = self.common.proxy.clone();
            std::thread::spawn(move || {
                proxy.get_document_formatting(path, move |result| {
                    if let Err(err) = tx.send(result) {
                        tracing::error!("{:?}", err);
                    }
                });
                let result = rx.recv_timeout(std::time::Duration::from_secs(1));
                send(result);
            });
        } else {
            self.do_save(after_action);
        }
    }

    /// Applies the `.editorconfig` save-time rules to the open buffer.
    fn apply_editorconfig_on_save(&self, path: &std::path::Path) {
        let props = crate::editorconfig::resolve(path);
        if props.is_empty() {
            return;
        }
        let doc = self.doc();
        if let Some(eol) = props.eol {
            let want = match eol {
                crate::editorconfig::Eol::Lf => {
                    lapce_core::line_ending::LineEnding::Lf
                }
                crate::editorconfig::Eol::CrLf => {
                    lapce_core::line_ending::LineEnding::CrLf
                }
            };
            if doc.buffer.with_untracked(|b| b.line_ending()) != want {
                doc.buffer.update(|b| b.set_line_ending(want));
                self.run_edit_command(&EditCommand::NormalizeLineEndings);
            }
        }
        // Larger buffers are left alone rather than scanned on every save.
        let text = doc.buffer.with_untracked(|b| {
            (b.len() <= 5 * 1024 * 1024).then(|| b.text().to_string())
        });
        let Some(text) = text else { return };
        let ranges = crate::editorconfig::save_edits(&text, &props);
        if ranges.is_empty() {
            return;
        }
        let selection = self
            .cursor()
            .get_untracked()
            .edit_selection(&doc.buffer.get_untracked());
        let edits: Vec<(lapce_core::selection::Selection, &str)> = ranges
            .iter()
            .map(|(s, e, r)| {
                (lapce_core::selection::Selection::region(*s, *e), r.as_str())
            })
            .collect();
        self.do_edit(&selection, &edits);
    }

    pub fn format(&self) {
        // A projection is not a file. Format only the complete canonical file
        // beneath the caret, never aggregate headers or the other excerpts.
        if self.doc().projection.get_untracked().is_some() {
            self.format_projection_source();
            return;
        }
        let doc = self.doc();
        let rev = doc.rev();
        let content = doc.content.get_untracked();

        if let DocContent::File { path, .. } = content {
            let editor = self.clone();
            let send = create_ext_action(self.scope, move |result| {
                if let Ok(Ok(ProxyResponse::GetDocumentFormatting { edits })) =
                    result
                {
                    let current_rev = editor.doc().rev();
                    if current_rev == rev {
                        editor.do_text_edit(&edits);
                    }
                }
            });

            let (tx, rx) = crossbeam_channel::bounded(1);
            let proxy = self.common.proxy.clone();
            std::thread::spawn(move || {
                proxy.get_document_formatting(path, move |result| {
                    if let Err(err) = tx.send(result) {
                        tracing::error!("{:?}", err);
                    }
                });
                let result = rx.recv_timeout(std::time::Duration::from_secs(1));
                send(result);
            });
        }
    }

    fn format_projection_source(&self) {
        let Some((doc, _, current)) = self.navigation_request() else {
            return;
        };
        if !doc.loaded() {
            return;
        }
        let Some(path) = doc
            .content
            .with_untracked(|content| content.path().cloned())
        else {
            return;
        };
        let guard = crate::rename::SourceRenameGuard::new(current);
        let editor_id = self.id();
        let internal_command = self.common.internal_command;
        let format_path = path.clone();
        let send = create_ext_action(self.scope, move |result| {
            if !guard.current() {
                return;
            }
            if let Ok(Ok(ProxyResponse::GetDocumentFormatting { edits })) = result {
                if let Some(edit) = source_format_edit(&path, edits) {
                    internal_command.send(InternalCommand::ApplySourceFormat {
                        editor_id,
                        edit,
                        guard,
                    });
                }
            }
        });
        let (tx, rx) = crossbeam_channel::bounded(1);
        let proxy = self.common.proxy.clone();
        std::thread::spawn(move || {
            proxy.get_document_formatting(format_path, move |result| {
                if let Err(err) = tx.send(result) {
                    tracing::error!("{:?}", err);
                }
            });
            send(rx.recv_timeout(std::time::Duration::from_secs(1)));
        });
    }

    fn search_whole_word_forward(&self, mods: Modifiers) {
        let offset = self.cursor().with_untracked(|c| c.offset());
        let (word, buffer) = self.doc().buffer.with_untracked(|buffer| {
            let (start, end) = buffer.select_word(offset);
            (buffer.slice_to_cow(start..end).to_string(), buffer.clone())
        });
        self.common.internal_command.send(InternalCommand::Search {
            pattern: Some(word),
        });
        let next = self.common.find.next(buffer.text(), offset, false, true);

        if let Some((start, _end)) = next {
            self.run_move_command(
                &lapce_core::movement::Movement::Offset(start),
                None,
                mods,
            );
        }
    }

    fn search_forward(&self, mods: Modifiers) {
        let offset = self.cursor().with_untracked(|c| c.offset());
        let text = self
            .doc()
            .buffer
            .with_untracked(|buffer| buffer.text().clone());
        let next = self.common.find.next(&text, offset, false, true);

        if let Some((start, _end)) = next {
            self.run_move_command(
                &lapce_core::movement::Movement::Offset(start),
                None,
                mods,
            );
        }
    }

    fn search_backward(&self, mods: Modifiers) {
        let offset = self.cursor().with_untracked(|c| c.offset());
        let text = self
            .doc()
            .buffer
            .with_untracked(|buffer| buffer.text().clone());
        let next = self.common.find.next(&text, offset, true, true);

        if let Some((start, _end)) = next {
            self.run_move_command(
                &lapce_core::movement::Movement::Offset(start),
                None,
                mods,
            );
        }
    }

    fn replace_next(&self, text: &str) {
        let offset = self.cursor().with_untracked(|c| c.offset());
        let buffer = self.doc().buffer.with_untracked(|buffer| buffer.clone());
        let next = self.common.find.next(buffer.text(), offset, false, true);

        if let Some((start, end)) = next {
            let selection = Selection::region(start, end);
            self.do_edit(&selection, &[(selection.clone(), text)]);
        }
    }

    fn replace_all(&self, text: &str) {
        let offset = self.cursor().with_untracked(|c| c.offset());

        self.doc().update_find();

        let edits: Vec<(Selection, &str)> = self
            .doc()
            .find_result
            .occurrences
            .get_untracked()
            .regions()
            .iter()
            .map(|region| (Selection::region(region.start, region.end), text))
            .collect();
        if !edits.is_empty() {
            self.do_edit(&Selection::caret(offset), &edits);
        }
    }

    pub fn save_doc_position(&self) {
        let doc = self.doc();
        let path = match if doc.loaded() {
            doc.content.with_untracked(|c| c.path().cloned())
        } else {
            None
        } {
            Some(path) => path,
            None => return,
        };

        let cursor_offset = self.cursor().with_untracked(|c| c.offset());
        let scroll_offset = self.viewport().with_untracked(|v| v.origin().to_vec2());

        let db: Arc<LapceDb> = use_context().unwrap();
        db.save_doc_position(
            &self.common.workspace,
            path,
            cursor_offset,
            scroll_offset,
        );
    }

    /// Open the inline AI edit overlay over the current selection, or
    /// over the whole current line when the cursor is a caret.
    fn inline_ai_edit(&self) {
        let doc = self.doc();
        if !doc.loaded() {
            return;
        }
        let (offset, selection_range) = self.cursor().with_untracked(|c| {
            let range = match &c.mode {
                CursorMode::Insert(selection) => selection.first().and_then(|r| {
                    if r.is_caret() {
                        None
                    } else {
                        Some((r.min(), r.max()))
                    }
                }),
                CursorMode::Visual { start, end, .. } => {
                    Some((*start.min(end), *start.max(end)))
                }
                CursorMode::Normal(_) => None,
            };
            (c.offset(), range)
        });
        let (start, end, rev) = doc.buffer.with_untracked(|buffer| {
            let (start, end) = match selection_range {
                Some(range) => range,
                None => {
                    // No selection: target the whole current line, newline
                    // included when there is one.
                    let line = buffer.line_of_offset(offset);
                    let start = buffer.offset_of_line(line);
                    let end = if line < buffer.last_line() {
                        buffer.offset_of_line(line + 1)
                    } else {
                        buffer.text().len()
                    };
                    (start, end)
                }
            };
            (start, end, buffer.rev())
        });
        if start == end {
            return;
        }
        self.common
            .internal_command
            .send(InternalCommand::StartInlineAiEdit { start, end, rev });
    }

    fn rename(&self) {
        let Some((doc, offset, request_current)) = self.navigation_request() else {
            return;
        };
        let origin = self.doc();
        let editor_id = self.id();
        let guard = crate::rename::SourceRenameGuard::new(request_current);
        let path = match if doc.loaded() {
            doc.content.with_untracked(|c| c.path().cloned())
        } else {
            None
        } {
            Some(path) => path,
            None => return,
        };

        let (position, rev) = doc
            .buffer
            .with_untracked(|buffer| (buffer.offset_to_position(offset), doc.rev()));

        let buffer = doc.buffer;
        let internal_command = self.common.internal_command;
        let local_path = path.clone();
        let send = create_ext_action(self.scope, move |result| {
            if let Ok(ProxyResponse::PrepareRename { resp }) = result {
                if buffer.with_untracked(|buffer| buffer.rev()) != rev {
                    return;
                }

                if !guard.current() {
                    return;
                }

                let (start, end, position, placeholder) =
                    buffer.with_untracked(|buffer| match resp {
                        lsp_types::PrepareRenameResponse::Range(range) => (
                            buffer.offset_of_position(&range.start),
                            buffer.offset_of_position(&range.end),
                            range.start,
                            None,
                        ),
                        lsp_types::PrepareRenameResponse::RangeWithPlaceholder {
                            range,
                            placeholder,
                        } => (
                            buffer.offset_of_position(&range.start),
                            buffer.offset_of_position(&range.end),
                            range.start,
                            Some(placeholder),
                        ),
                        lsp_types::PrepareRenameResponse::DefaultBehavior {
                            ..
                        } => {
                            let start = buffer.prev_code_boundary(offset);
                            let position = buffer.offset_to_position(start);
                            (
                                start,
                                buffer.next_code_boundary(offset),
                                position,
                                None,
                            )
                        }
                    });
                let placeholder = placeholder.unwrap_or_else(|| {
                    buffer.with_untracked(|buffer| {
                        let (start, end) = buffer.select_word(offset);
                        buffer.slice_to_cow(start..end).to_string()
                    })
                });
                let display_start =
                    if let Some(binding) = origin.projection.get_untracked() {
                        let anchor = crate::multibuffer::SourceAnchor {
                            source: local_path.clone(),
                            buffer_id: doc.buffer_id.0,
                            revision: rev,
                            offset,
                        };
                        let Some(range) = binding
                            .projection
                            .borrow()
                            .rename_display_range(&anchor, start..end)
                        else {
                            return;
                        };
                        range.start
                    } else {
                        start
                    };
                internal_command.send(InternalCommand::StartRename {
                    path: local_path.clone(),
                    editor_id,
                    placeholder,
                    start: display_start,
                    position,
                    guard: guard.clone(),
                });
            }
        });
        self.common
            .proxy
            .prepare_rename(path, position, move |result| {
                send(result);
            });
    }

    /// Name range pair of the element around the caret, if any.
    pub fn tag_pair_at_cursor(&self) -> Option<crate::tag_pair::Pair> {
        let doc = self.doc();
        let offset = self.cursor().with_untracked(|c| c.offset());
        let text = doc.buffer.with_untracked(|b| {
            (b.len() <= 1024 * 1024).then(|| b.text().to_string())
        })?;
        crate::tag_pair::pair_at(&text, offset)
    }

    /// Renames the opening and closing tag of the element around the caret.
    pub fn rename_tag(&self, new_name: &str) -> bool {
        if !crate::tag_wrap::is_valid_tag(new_name) {
            return false;
        }
        let Some(pair) = self.tag_pair_at_cursor() else {
            return false;
        };
        let doc = self.doc();
        let selection = doc
            .buffer
            .with_untracked(|b| self.cursor().get_untracked().edit_selection(b));
        // Closing tag first is not needed: edits are applied as one delta.
        self.do_edit(
            &selection,
            &[
                (
                    Selection::region(pair.open_name.start, pair.open_name.end),
                    new_name,
                ),
                (
                    Selection::region(pair.close_name.start, pair.close_name.end),
                    new_name,
                ),
            ],
        );
        true
    }

    /// Wraps each selection (or the word at each caret) in `<tag>...</tag>`.
    pub fn wrap_in_tag(&self, tag: &str) -> bool {
        let tag = tag.trim();
        if !crate::tag_wrap::is_valid_spec(tag) {
            return false;
        }
        let doc = self.doc();
        let (selection, edits) = doc.buffer.with_untracked(|buffer| {
            let selection = self.cursor().get_untracked().edit_selection(buffer);
            let nl = buffer.line_ending().get_chars();
            let mut edits = Vec::new();
            for r in selection.regions() {
                let (mut start, mut end) = (r.min(), r.max());
                if start == end {
                    let (s, e) = buffer.select_word(start);
                    start = s;
                    end = e;
                }
                if end - start > 1024 * 1024 {
                    continue;
                }
                let selected = buffer.slice_to_cow(start..end).to_string();
                let line_start = buffer.offset_of_line(buffer.line_of_offset(start));
                let indent: String = buffer
                    .slice_to_cow(line_start..start)
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .collect();
                edits.push((
                    Selection::region(start, end),
                    crate::tag_wrap::wrap(&selected, tag, &indent, nl),
                ));
            }
            (selection, edits)
        });
        if edits.is_empty() {
            return false;
        }
        let edits: Vec<(Selection, &str)> =
            edits.iter().map(|(s, t)| (s.clone(), t.as_str())).collect();
        self.do_edit(&selection, &edits);
        true
    }

    /// Inserts `use <fqcn>;` into the current PHP file in sorted position.
    /// Returns false when the file has no `<?php` header to anchor on.
    pub fn import_php_class(&self, fqcn: &str) -> bool {
        let doc = self.doc();
        let (selection, text) = doc.buffer.with_untracked(|buffer| {
            let text = if buffer.len() > 1024 * 1024 {
                String::new()
            } else {
                buffer.text().to_string()
            };
            (self.cursor().get_untracked().edit_selection(buffer), text)
        });
        let Some((offset, insert)) = crate::php_imports::insertion(&text, fqcn)
        else {
            return false;
        };
        self.do_edit(
            &selection,
            &[(Selection::region(offset, offset), insert.as_str())],
        );
        true
    }

    #[instrument]
    pub fn word_at_cursor(&self) -> String {
        let doc = self.doc();
        let region = self.cursor().with_untracked(|c| match &c.mode {
            lapce_core::cursor::CursorMode::Normal(offset) => {
                lapce_core::selection::SelRegion::caret(*offset)
            }
            lapce_core::cursor::CursorMode::Visual {
                start,
                end,
                mode: _,
            } => lapce_core::selection::SelRegion::new(
                *start.min(end),
                doc.buffer.with_untracked(|buffer| {
                    buffer.next_grapheme_offset(*start.max(end), 1, buffer.len())
                }),
                None,
            ),
            lapce_core::cursor::CursorMode::Insert(selection) => {
                *selection.last_inserted().unwrap()
            }
        });

        if region.is_caret() {
            doc.buffer.with_untracked(|buffer| {
                let (start, end) = buffer.select_word(region.start);
                buffer.slice_to_cow(start..end).to_string()
            })
        } else {
            doc.buffer.with_untracked(|buffer| {
                buffer.slice_to_cow(region.min()..region.max()).to_string()
            })
        }
    }

    #[instrument]
    pub fn clear_search(&self) {
        self.common.find.visual.set(false);
        self.find_focus.set(false);
    }

    #[instrument]
    fn search(&self) {
        let pattern = self.word_at_cursor();

        let pattern = if pattern.contains('\n') || pattern.is_empty() {
            None
        } else {
            Some(pattern)
        };

        self.common
            .internal_command
            .send(InternalCommand::Search { pattern });
        self.common.find.visual.set(true);
        self.find_focus.set(true);
        self.common.find.replace_focus.set(false);
    }

    pub fn pointer_down(&self, pointer_event: &PointerInputEvent) {
        self.cancel_completion();
        self.cancel_inline_completion();
        if let Some(editor_tab_id) = self.editor_tab_id.get_untracked() {
            self.common
                .internal_command
                .send(InternalCommand::FocusEditorTab { editor_tab_id });
        }
        if self
            .doc()
            .content
            .with_untracked(|content| !content.is_local())
        {
            self.common.focus.set(Focus::Workbench);
            self.find_focus.set(false);
        }
        match pointer_event.button.mouse_button() {
            MouseButton::Primary => {
                self.active().set(true);
                let definition_click = (cfg!(target_os = "macos")
                    && pointer_event.modifiers.meta())
                    || (cfg!(not(target_os = "macos"))
                        && pointer_event.modifiers.control());
                if definition_click {
                    // A rapid Ctrl-click can carry click count 2/3. Word/line
                    // selection would move the request to the token boundary.
                    let mode = self.cursor().with_untracked(|c| c.get_mode());
                    let (offset, _) =
                        self.editor.offset_of_point(mode, pointer_event.pos);
                    self.cursor()
                        .update(|cursor| cursor.set_offset(offset, false, false));
                } else {
                    self.left_click(pointer_event);
                }

                let y =
                    pointer_event.pos.y - self.editor.viewport.get_untracked().y0;
                if self.sticky_header_height.get_untracked() > y {
                    let index = y as usize
                        / self.common.config.get_untracked().editor.line_height();
                    if let (Some(path), Some(line)) = (
                        self.doc().content.get_untracked().path(),
                        self.sticky_header_info
                            .get_untracked()
                            .sticky_lines
                            .get(index),
                    ) {
                        self.common.internal_command.send(
                            InternalCommand::JumpToLocation {
                                location: EditorLocation {
                                    path: path.clone(),
                                    position: Some(EditorPosition::Line(*line)),
                                    scroll_offset: None,
                                    ignore_unconfirmed: true,
                                    same_editor_tab: false,
                                },
                            },
                        );
                        return;
                    }
                }

                if definition_click {
                    let rs = self.find_hint(pointer_event.pos);
                    match rs {
                        FindHintRs::NoMatchBreak
                        | FindHintRs::NoMatchContinue { .. } => {
                            // Resolve on the clicked editor, not the globally
                            // active tab, whose focus update may still be queued.
                            self.go_to_definition()
                        }
                        FindHintRs::MatchWithoutLocation => {}
                        FindHintRs::Match(location) => {
                            let Ok(path) = location.uri.to_file_path() else {
                                return;
                            };
                            self.common.internal_command.send(
                                InternalCommand::JumpToLocation {
                                    location: EditorLocation {
                                        path,
                                        position: Some(EditorPosition::Position(
                                            location.range.start,
                                        )),
                                        scroll_offset: None,
                                        ignore_unconfirmed: true,
                                        same_editor_tab: false,
                                    },
                                },
                            );
                        }
                    }
                }
            }
            MouseButton::Secondary => {
                self.right_click(pointer_event);
            }
            _ => {}
        }
    }

    fn find_hint(&self, pos: Point) -> FindHintRs {
        let rs = self.editor.line_col_of_point_with_phantom(pos);
        let line = rs.0 as u32;
        let index = rs.1 as u32;
        self.doc().inlay_hints.with_untracked(|x| {
            if let Some(hints) = x {
                let mut pre_len = 0;
                for hint in hints
                    .iter()
                    .filter_map(|(_, hint)| {
                        if hint.position.line == line {
                            Some(hint)
                        } else {
                            None
                        }
                    })
                    .sorted_by(|pre, next| {
                        pre.position.character.cmp(&next.position.character)
                    })
                {
                    match find_hint(pre_len, index, hint) {
                        FindHintRs::NoMatchContinue { pre_hint_len } => {
                            pre_len = pre_hint_len;
                        }
                        rs => return rs,
                    }
                }
                FindHintRs::NoMatchBreak
            } else {
                FindHintRs::NoMatchBreak
            }
        })
    }

    #[instrument]
    fn left_click(&self, pointer_event: &PointerInputEvent) {
        match pointer_event.count {
            1 => {
                self.single_click(pointer_event);
            }
            2 => {
                self.double_click(pointer_event);
            }
            3 => {
                self.triple_click(pointer_event);
            }
            _ => {}
        }
    }

    #[instrument]
    fn single_click(&self, pointer_event: &PointerInputEvent) {
        self.editor.single_click(pointer_event);
    }

    #[instrument]
    fn double_click(&self, pointer_event: &PointerInputEvent) {
        self.editor.double_click(pointer_event);
    }

    #[instrument]
    fn triple_click(&self, pointer_event: &PointerInputEvent) {
        self.editor.triple_click(pointer_event);
    }

    #[instrument]
    pub fn pointer_move(&self, pointer_event: &PointerMoveEvent) {
        let mode = self.cursor().with_untracked(|c| c.get_mode());
        let (offset, is_inside) =
            self.editor.offset_of_point(mode, pointer_event.pos);
        if self.active().get_untracked()
            && self.cursor().with_untracked(|c| c.offset()) != offset
        {
            self.cursor().update(|cursor| {
                cursor.set_offset(offset, true, pointer_event.modifiers.alt())
            });
        }
        if self.common.hover.active.get_untracked() {
            let hover_editor_id = self.common.hover.editor_id.get_untracked();
            if hover_editor_id != self.id() {
                self.common.hover.active.set(false);
            } else {
                let current_offset = self.common.hover.offset.get_untracked();
                let start_offset = self
                    .doc()
                    .buffer
                    .with_untracked(|buffer| buffer.prev_code_boundary(offset));
                if current_offset != start_offset {
                    self.common.hover.active.set(false);
                }
            }
        }
        let hover_delay = self.common.config.get_untracked().editor.hover_delay;
        if hover_delay > 0 {
            if is_inside {
                let start_offset = self
                    .doc()
                    .buffer
                    .with_untracked(|buffer| buffer.prev_code_boundary(offset));

                let editor = self.clone();
                let mouse_hover_timer = self.common.mouse_hover_timer;
                let timer_token =
                    exec_after(Duration::from_millis(hover_delay), move |token| {
                        if mouse_hover_timer.try_get_untracked() == Some(token)
                            && editor.editor_tab_id.try_get_untracked().is_some()
                        {
                            editor.update_hover(start_offset);
                        }
                    });
                mouse_hover_timer.set(timer_token);
            } else {
                self.common.mouse_hover_timer.set(TimerToken::INVALID);
            }
        }
    }

    #[instrument]
    pub fn pointer_up(&self, pointer_event: &PointerInputEvent) {
        self.editor.pointer_up(pointer_event);
    }

    #[instrument]
    pub fn pointer_leave(&self) {
        self.common.mouse_hover_timer.set(TimerToken::INVALID);
        if self.common.hover.editor_id.get_untracked() == self.id() {
            self.common.hover.dismiss();
        }
    }

    #[instrument]
    fn right_click(&self, pointer_event: &PointerInputEvent) {
        let mode = self.cursor().with_untracked(|c| c.get_mode());
        let (offset, _) = self.editor.offset_of_point(mode, pointer_event.pos);
        let doc = self.doc();
        let pointer_inside_selection = doc.buffer.with_untracked(|buffer| {
            self.cursor()
                .with_untracked(|c| c.edit_selection(buffer).contains(offset))
        });
        if !pointer_inside_selection {
            // move cursor to pointer position if outside current selection
            self.single_click(pointer_event);
        }

        let (path, is_file) = doc.content.with_untracked(|content| match content {
            DocContent::File { path, .. } => {
                (Some(path.to_path_buf()), path.is_file())
            }
            DocContent::Local
            | DocContent::History(_)
            | DocContent::Scratch { .. } => (None, false),
        });
        let mut menu = Menu::new("");
        // Snapshot selected bytes at menu-open time, before focus leaves editor.
        let selected_context = doc.buffer.with_untracked(|buffer| {
            let selection = self.cursor().with_untracked(|c| c.edit_selection(buffer));
            let name = path.as_ref().map(|p| p.display().to_string())
                .unwrap_or_else(|| "Untitled".into());
            let mut blocks = Vec::new();
            let mut bytes = 0;
            for region in selection.regions().iter().filter(|r| r.min() < r.max()) {
                bytes += region.max() - region.min();
                if bytes > 32768 { return None; }
                let first = buffer.line_of_offset(region.min()) + 1;
                let last = buffer.line_of_offset(region.max().saturating_sub(1)) + 1;
                let text = buffer.text().slice_to_cow(region.min()..region.max());
                blocks.push(format!("Selected code: {name}:{first}-{last}\n<selected-code>\n{text}\n</selected-code>"));
            }
            (!blocks.is_empty()).then(|| blocks.join("\n\n"))
        });
        if let Some(text) = selected_context {
            let command = self.common.internal_command;
            menu = menu
                .entry(MenuItem::new("Send to chat").action(move || {
                    command.send(InternalCommand::SendSelectionToChat {
                        text: text.clone(),
                    });
                }))
                .separator();
        }
        let mut cmds = if is_file {
            if path
                .as_ref()
                .and_then(|x| x.file_name().and_then(|x| x.to_str()))
                .map(|x| x == "run.toml")
                .unwrap_or_default()
            {
                vec![
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::RevealInPanel,
                    )),
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::RevealInFileExplorer,
                    )),
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::SourceControlOpenActiveFileRemoteUrl,
                    )),
                    None,
                    Some(CommandKind::Edit(EditCommand::ClipboardCut)),
                    Some(CommandKind::Edit(EditCommand::ClipboardCopy)),
                    Some(CommandKind::Edit(EditCommand::ClipboardPaste)),
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::AddRunDebugConfig,
                    )),
                    None,
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::PaletteCommand,
                    )),
                ]
            } else {
                vec![
                    Some(CommandKind::Focus(FocusCommand::GotoDefinition)),
                    Some(CommandKind::Focus(FocusCommand::GotoTypeDefinition)),
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::ShowCallHierarchy,
                    )),
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::FindReferences,
                    )),
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::GoToImplementation,
                    )),
                    Some(CommandKind::Focus(FocusCommand::Rename)),
                    Some(CommandKind::Focus(FocusCommand::FormatDocument)),
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::RunInTerminal,
                    )),
                    None,
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::RevealInPanel,
                    )),
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::RevealInFileExplorer,
                    )),
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::SourceControlOpenActiveFileRemoteUrl,
                    )),
                    None,
                    Some(CommandKind::Edit(EditCommand::ClipboardCut)),
                    Some(CommandKind::Edit(EditCommand::ClipboardCopy)),
                    Some(CommandKind::Edit(EditCommand::ClipboardPaste)),
                    None,
                    Some(CommandKind::Workbench(
                        LapceWorkbenchCommand::PaletteCommand,
                    )),
                ]
            }
        } else {
            vec![
                Some(CommandKind::Edit(EditCommand::ClipboardCut)),
                Some(CommandKind::Edit(EditCommand::ClipboardCopy)),
                Some(CommandKind::Edit(EditCommand::ClipboardPaste)),
                None,
                Some(CommandKind::Workbench(
                    LapceWorkbenchCommand::PaletteCommand,
                )),
            ]
        };
        if self.diff_editor_id.get_untracked().is_some() && is_file {
            cmds.push(Some(CommandKind::Workbench(
                LapceWorkbenchCommand::GoToLocation,
            )));
        }
        let lapce_command = self.common.lapce_command;
        for cmd in cmds {
            if let Some(cmd) = cmd {
                menu = menu.entry(
                    MenuItem::new(cmd.desc().unwrap_or_else(|| cmd.str())).action(
                        move || {
                            lapce_command.send(LapceCommand {
                                kind: cmd.clone(),
                                data: None,
                            })
                        },
                    ),
                );
            } else {
                menu = menu.separator();
            }
        }
        show_context_menu(menu, None);
    }

    #[instrument]
    fn update_hover(&self, offset: usize) {
        // Every new hover supersedes in-flight language-server responses.
        let request_id = self.common.hover.next_request_id();
        let origin = self.doc();
        let display_offset = offset;
        let projected = origin.projection.get_untracked().is_some();
        let Some((doc, offset)) = (if projected {
            origin.projection_navigation_source(display_offset)
        } else {
            Some((origin.clone(), display_offset))
        }) else {
            self.common.hover.active.set(false);
            return;
        };
        let request_stamp = crate::hover::SourceHoverStamp {
            origin_id: origin.buffer_id.0,
            origin_revision: origin.rev(),
            source_id: doc.buffer_id.0,
            source_revision: doc.rev(),
            source_offset: offset,
            cursor_offset: self.cursor().with_untracked(|cursor| cursor.offset()),
        };
        let editor = self.clone();
        let request_current = move || {
            let origin = editor.doc();
            let source = if projected {
                origin.projection_navigation_source(display_offset)
            } else {
                Some((origin.clone(), display_offset))
            };
            let Some((source, source_offset)) = source else {
                return false;
            };
            request_stamp
                == crate::hover::SourceHoverStamp {
                    origin_id: origin.buffer_id.0,
                    origin_revision: origin.rev(),
                    source_id: source.buffer_id.0,
                    source_revision: source.rev(),
                    source_offset,
                    cursor_offset: editor
                        .cursor()
                        .with_untracked(|cursor| cursor.offset()),
                }
        };
        let path = doc
            .content
            .with_untracked(|content| content.path().cloned());
        let position = doc
            .buffer
            .with_untracked(|buffer| buffer.offset_to_position(offset));
        let path = match path {
            Some(path) => path,
            None => return,
        };
        // Blade directive / component prop help comes from local text, no
        // language server round trip.
        if crate::hover_help::supports_path(&path) {
            let (window, at) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                let from = buffer.offset_of_line(line.saturating_sub(30));
                let cap = from + 16_384;
                let to = buffer
                    .offset_of_line(line + 1)
                    .min(cap)
                    .max(offset.min(cap));
                (
                    buffer.slice_to_cow(from..to).to_string(),
                    offset.min(cap) - from,
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = crate::hover_help::help(root, &path, &window, at) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // Tailwind utility class under the cursor in a template's class
        // attribute: its CSS from a built-in table, no language server.
        if crate::tailwind_hover::supports_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = crate::tailwind_hover::help(root, &line_text, col) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // Template reference under the cursor (Blade `view('x')`, Twig
        // `{% extends 'x' %}`, Symfony `render('x.html.twig')`, components):
        // the file it resolves to.
        {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = root.and_then(|root| {
                crate::template_refs::hover(root, &path, &line_text, col)
            }) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // Laravel validation rule string under the cursor in a PHP file:
        // one line on the rule, no language server round trip.
        if crate::project_completion::php_completion_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            if let Some(md) = crate::validation_hover::help(&line_text, col) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // `config('app.name')` / `__('messages.welcome')` under the cursor:
        // the value from the config or lang file, no language server.
        if crate::project_completion::php_completion_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = crate::config_value_hover::help(root, &line_text, col)
            {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }

        // `Str::slug(...)` / `Arr::get(...)` under the cursor: one line on
        // the Laravel helper, no language server round trip.
        if crate::project_completion::php_completion_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            if let Some(md) = crate::laravel_helpers::help(&line_text, col) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // `route('users.index')` under the cursor: verb, URI and action
        // from routes/*.php, no language server round trip.
        if crate::project_completion::php_completion_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = crate::route_hover::help(root, &line_text, col) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // `Storage::disk('s3')`, `Log::channel('slack')` and friends under
        // the cursor: the entry's driver from config/*.php, no language
        // server round trip.
        if crate::project_completion::php_completion_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = crate::channel_hover::help(root, &line_text, col) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // An env reference under the cursor (`env('X')`, `%env(X)%`,
        // `process.env.X`, ...): where the variable is defined and the code
        // default. Values are never shown, matching the env palette index.
        {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = crate::env_hover::help(root, &line_text, col) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // A database table name under the cursor (`DB::table('users')`,
        // `Schema::table(...)`, a model's `$table`): the column list rebuilt
        // from migrations, no language server round trip.
        if crate::project_completion::php_completion_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = crate::schema_hover::help(root, &line_text, col) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // A console command name under the cursor (`Artisan::call('...')`,
        // `$schedule->command('...')`): signature, description and source
        // line, no language server round trip.
        if crate::project_completion::php_completion_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = crate::artisan_hover::help(root, &line_text, col) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // A middleware alias under the cursor (`->middleware('auth')`):
        // the class the alias maps to, no language server round trip.
        if crate::project_completion::php_completion_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let root = self.common.workspace.path.as_deref();
            if let Some(md) = crate::middleware_hover::help(root, &line_text, col) {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        // A framework API name under the cursor (WordPress/PHP/Twig/
        // Symfony function, filter, class): signature, pack
        // provenance and documentation link from the generated
        // offline packs (item 442), no language server round trip.
        if crate::symbol_hover::supports_path(&path) {
            let (line_text, col) = doc.buffer.with_untracked(|buffer| {
                let line = buffer.line_of_offset(offset);
                (
                    buffer.line_content(line).to_string(),
                    offset - buffer.offset_of_line(line),
                )
            });
            let help = doc.syntax.with_untracked(|syntax| {
                crate::symbol_hover::help_with_profile(
                    &path,
                    &line_text,
                    col,
                    &syntax.project,
                )
            });
            if let Some(md) = help {
                let content =
                    parse_markdown(&md, 1.8, &self.common.config.get_untracked());
                let hover_data = self.common.hover.clone();
                hover_data.content.set(content);
                hover_data.offset.set(display_offset);
                hover_data.editor_id.set(self.id());
                hover_data.active.set(true);
                return;
            }
        }
        let config = self.common.config;
        let hover_data = self.common.hover.clone();
        let editor_id = self.id();
        // `$this->member` in a PHP file: used only if the language server has
        // nothing to say.
        let fallback: Option<String> = crate::php_this_hover::supports_path(&path)
            .then(|| {
                doc.buffer.with_untracked(|buffer| {
                    if buffer.len() > 1 << 20 {
                        return None;
                    }
                    let line = buffer.line_of_offset(offset);
                    let line_text = buffer.line_content(line).to_string();
                    if line_text.len() > 8192 {
                        return None;
                    }
                    let col = offset - buffer.offset_of_line(line);
                    crate::php_this_hover::member_at(&line_text, col)?;
                    crate::php_this_hover::help(&buffer.to_string(), &line_text, col)
                })
            })
            .flatten();
        // `$this->member` with no same-file answer and no server answer:
        // ask the project index, which also knows inherited, trait and
        // docblock members. Skipped when the same-file fallback answered.
        let index_query: Option<(String, String, Option<String>)> = if fallback.is_none()
            && crate::php_this_hover::supports_path(&path)
        {
            (|| {
                // (member, property): `$this->member` or `$this->property->member`.
                let (member, property) = doc.buffer.with_untracked(|buffer| {
                    let line = buffer.line_of_offset(offset);
                    let line_text = buffer.line_content(line).to_string();
                    if line_text.len() > 8192 {
                        return None;
                    }
                    let col = offset - buffer.offset_of_line(line);
                    crate::php_this_hover::member_at(&line_text, col)
                        .map(|m| (m.to_owned(), None))
                        .or_else(|| {
                            crate::php_this_hover::property_member_at(&line_text, col)
                                .map(|(p, m)| (m.to_owned(), Some(p.to_owned())))
                        })
                })?;
                let owner = doc.syntax.with_untracked(|s| {
                    (s.rev == doc.rev())
                        .then(|| s.current_php_context())
                        .flatten()
                        .and_then(|context| context.completion_scope(offset).class)
                })?;
                Some((owner, member, property))
            })()
        } else {
            None
        };
        // A plain global call under the cursor (`helper(`) with no other
        // answer: signature from the index.
        let function_query: Option<(String, String)> = if fallback.is_none()
            && index_query.is_none()
            && crate::php_this_hover::supports_path(&path)
        {
            (|| {
                let name = doc.buffer.with_untracked(|buffer| {
                    let line = buffer.line_of_offset(offset);
                    let line_text = buffer.line_content(line).to_string();
                    if line_text.len() > 8192 {
                        return None;
                    }
                    let col = offset - buffer.offset_of_line(line);
                    crate::php_this_hover::function_call_at(&line_text, col).map(str::to_owned)
                })?;
                let namespace = doc.syntax.with_untracked(|s| {
                    (s.rev == doc.rev())
                        .then(|| s.current_php_context())
                        .flatten()
                        .map(|context| context.completion_scope(offset).namespace)
                })?;
                Some((name, namespace))
            })()
        } else {
            None
        };
        let index_proxy = self.common.proxy.clone();
        let index_doc = doc.clone();
        let index_rev = doc.rev();
        let index_hover = self.common.hover.clone();
        let send_index = create_ext_action(self.scope, move |md: String| {
            if index_doc.rev() != index_rev
                || !crate::hover::response_is_current(
                    request_id,
                    index_hover.request_id.get_untracked(),
                )
            {
                return;
            }
            let content = parse_markdown(&md, 1.8, &config.get_untracked());
            index_hover.content.set(content);
            index_hover.offset.set(display_offset);
            index_hover.editor_id.set(editor_id);
            index_hover.active.set(true);
        });
        let send = create_ext_action(self.scope, move |resp| {
            if !request_current() {
                return;
            }
            if !crate::hover::response_is_current(
                request_id,
                hover_data.request_id.get_untracked(),
            ) {
                // A newer hover (or a dismissal) superseded this request.
                return;
            }
            let lsp_content = match resp {
                Ok(ProxyResponse::HoverResponse {
                    request_id: echoed,
                    hover,
                }) if echoed == request_id => {
                    Some(parse_hover_resp(hover, &config.get_untracked()))
                }
                _ => None,
            };
            let content = match (lsp_content, fallback) {
                (Some(c), _) if !c.is_empty() => c,
                (_, Some(md)) => parse_markdown(&md, 1.8, &config.get_untracked()),
                _ => {
                    if let Some((owner, member, index_property)) = index_query {
                        index_proxy.request_async(
                            lapce_rpc::proxy::ProxyRequest::PhpCompletionQuery {
                                preferred_namespace: None,
                                preferred_imports: vec![],
                                token: member.clone(),
                                kinds: vec!["method".into(), "property".into()],
                                container: Some(owner),
                                receiver_property: index_property.clone(),
                                resolve_concrete: true,
                                receiver_function: None,
                                receiver_namespace: String::new(),
                                static_only: None,
                                allow_nonpublic: index_property.is_none(),
                                limit: 1000,
                            },
                            move |response| {
                                if let Ok(ProxyResponse::PhpIndexQuery {
                                    symbols, ..
                                }) = response
                                {
                                    if let Some(md) =
                                        crate::php_this_hover::index_help(&member, &symbols)
                                    {
                                        send_index(md);
                                    }
                                }
                            },
                        );
                    } else if let Some((name, namespace)) = function_query {
                        let short = name.rsplit('\\').next().unwrap_or(&name).to_owned();
                        index_proxy.request_async(
                            lapce_rpc::proxy::ProxyRequest::PhpCompletionQuery {
                                preferred_namespace: None,
                                preferred_imports: vec![],
                                token: short,
                                kinds: vec!["function".into()],
                                container: None,
                                receiver_property: None,
                                resolve_concrete: false,
                                receiver_function: None,
                                receiver_namespace: String::new(),
                                static_only: None,
                                allow_nonpublic: false,
                                limit: 1000,
                            },
                            move |response| {
                                if let Ok(ProxyResponse::PhpIndexQuery {
                                    symbols, ..
                                }) = response
                                {
                                    if let Some(md) = crate::php_this_hover::function_help(
                                        &name, &namespace, &symbols,
                                    ) {
                                        send_index(md);
                                    }
                                }
                            },
                        );
                    }
                    return;
                }
            };
            hover_data.content.set(content);
            hover_data.offset.set(display_offset);
            hover_data.editor_id.set(editor_id);
            hover_data.active.set(true);
        });
        self.common
            .proxy
            .get_hover(request_id, path, position, |resp| {
                send(resp);
            });
    }

    // reset the doc inside and move cursor back
    pub fn reset(&self) {
        let doc = self.doc();
        doc.reload(Rope::from(""), true);
        self.cursor()
            .update(|cursor| cursor.set_offset(0, false, false));
    }

    pub fn visual_line(&self, line: usize) -> usize {
        self.kind.with_untracked(|kind| match kind {
            EditorViewKind::Normal => line,
            EditorViewKind::Diff(diff) => {
                let is_right = diff.is_right;
                let mut last_change: Option<&DiffLines> = None;
                let mut visual_line = 0;
                let mut changes = diff.changes.iter().peekable();
                while let Some(change) = changes.next() {
                    match (is_right, change) {
                        (true, DiffLines::Left(range)) => {
                            if let Some(DiffLines::Right(_)) = changes.peek() {
                            } else {
                                visual_line += range.len();
                            }
                        }
                        (false, DiffLines::Right(range)) => {
                            let len = if let Some(DiffLines::Left(r)) = last_change {
                                range.len() - r.len().min(range.len())
                            } else {
                                range.len()
                            };
                            if len > 0 {
                                visual_line += len;
                            }
                        }
                        (true, DiffLines::Right(range))
                        | (false, DiffLines::Left(range)) => {
                            if line < range.end {
                                return visual_line + line - range.start;
                            }
                            visual_line += range.len();
                            if is_right {
                                if let Some(DiffLines::Left(r)) = last_change {
                                    let len = r.len() - r.len().min(range.len());
                                    if len > 0 {
                                        visual_line += len;
                                    }
                                }
                            }
                        }
                        (_, DiffLines::Both(info)) => {
                            let end = if is_right {
                                info.right.end
                            } else {
                                info.left.end
                            };
                            if line >= end {
                                visual_line += info.right.len()
                                    - info
                                        .skip
                                        .as_ref()
                                        .map(|skip| skip.len().saturating_sub(1))
                                        .unwrap_or(0);
                                last_change = Some(change);
                                continue;
                            }

                            let start = if is_right {
                                info.right.start
                            } else {
                                info.left.start
                            };
                            if let Some(skip) = info.skip.as_ref() {
                                if start + skip.start > line {
                                    return visual_line + line - start;
                                } else if start + skip.end > line {
                                    return visual_line + skip.start;
                                } else {
                                    return visual_line
                                        + (line - start - skip.len() + 1);
                                }
                            } else {
                                return visual_line + line - start;
                            }
                        }
                    }
                    last_change = Some(change);
                }
                visual_line
            }
        })
    }

    pub fn actual_line(&self, visual_line: usize, bottom_affinity: bool) -> usize {
        self.kind.with_untracked(|kind| match kind {
            EditorViewKind::Normal => visual_line,
            EditorViewKind::Diff(diff) => {
                let is_right = diff.is_right;
                let mut actual_line: usize = 0;
                let mut current_visual_line = 0;
                let mut last_change: Option<&DiffLines> = None;
                let mut changes = diff.changes.iter().peekable();
                while let Some(change) = changes.next() {
                    match (is_right, change) {
                        (true, DiffLines::Left(range)) => {
                            if let Some(DiffLines::Right(_)) = changes.peek() {
                            } else {
                                current_visual_line += range.len();
                                if current_visual_line >= visual_line {
                                    return if bottom_affinity {
                                        actual_line
                                    } else {
                                        actual_line.saturating_sub(1)
                                    };
                                }
                            }
                        }
                        (false, DiffLines::Right(range)) => {
                            let len = if let Some(DiffLines::Left(r)) = last_change {
                                range.len() - r.len().min(range.len())
                            } else {
                                range.len()
                            };
                            if len > 0 {
                                current_visual_line += len;
                                if current_visual_line >= visual_line {
                                    return actual_line;
                                }
                            }
                        }
                        (true, DiffLines::Right(range))
                        | (false, DiffLines::Left(range)) => {
                            let len = range.len();
                            if current_visual_line + len > visual_line {
                                return range.start
                                    + (visual_line - current_visual_line);
                            }
                            current_visual_line += len;
                            actual_line += len;
                            if is_right {
                                if let Some(DiffLines::Left(r)) = last_change {
                                    let len = r.len() - r.len().min(range.len());
                                    if len > 0 {
                                        current_visual_line += len;
                                        if current_visual_line > visual_line {
                                            return if bottom_affinity {
                                                actual_line
                                            } else {
                                                actual_line - range.len()
                                            };
                                        }
                                    }
                                }
                            }
                        }
                        (_, DiffLines::Both(info)) => {
                            let len = info.right.len();
                            let start = if is_right {
                                info.right.start
                            } else {
                                info.left.start
                            };

                            if let Some(skip) = info.skip.as_ref() {
                                if current_visual_line + skip.start == visual_line {
                                    return if bottom_affinity {
                                        actual_line + skip.end
                                    } else {
                                        (actual_line + skip.start).saturating_sub(1)
                                    };
                                } else if current_visual_line + skip.start + 1
                                    > visual_line
                                {
                                    return actual_line + visual_line
                                        - current_visual_line;
                                } else if current_visual_line + len - skip.len() + 1
                                    >= visual_line
                                {
                                    return actual_line
                                        + skip.end
                                        + (visual_line
                                            - current_visual_line
                                            - skip.start
                                            - 1);
                                }
                                actual_line += len;
                                current_visual_line += len - skip.len() + 1;
                            } else {
                                if current_visual_line + len > visual_line {
                                    return start
                                        + (visual_line - current_visual_line);
                                }
                                current_visual_line += len;
                                actual_line += len;
                            }
                        }
                    }
                    last_change = Some(change);
                }
                actual_line
            }
        })
    }

    pub(crate) fn update_document_highlights(&self) {
        let origin = self.doc();
        let caret = self.cursor().with_untracked(|cursor| cursor.offset());
        if origin.projection.get_untracked().is_none() {
            origin.update_highlights(caret);
            return;
        }
        self.projection_highlights.set(None);
        let active = self.projection_highlight_active;
        if !active.get_untracked() {
            return;
        }
        let Some((source, offset, current)) = self.navigation_request() else {
            return;
        };
        let Some(binding) = origin.projection.get_untracked() else {
            return;
        };
        let Some(excerpt) = binding
            .projection
            .borrow()
            .excerpts
            .iter()
            .find(|excerpt| excerpt.display_range.contains(&caret))
            .cloned()
        else {
            return;
        };
        let Some(path) = source
            .content
            .with_untracked(|content| content.path().cloned())
        else {
            return;
        };
        let position = source
            .buffer
            .with_untracked(|buffer| buffer.offset_to_position(offset));
        let state = self.projection_highlights;
        let guard: Rc<dyn Fn() -> bool> =
            Rc::new(move || active.try_get_untracked() == Some(true) && current());
        let send = create_ext_action(self.scope, move |response| {
            if !guard() {
                return;
            }
            let Ok(ProxyResponse::GetDocumentHighlights {
                highlights: Some(highlights),
            }) = response
            else {
                return;
            };
            let mut spans = source.buffer.with_untracked(|buffer| {
                highlights
                    .iter()
                    .filter_map(|highlight| {
                        let span =
                            canonical_highlight_offsets(buffer, highlight.range)?;
                        projected_highlight_range(
                            excerpt.source_range.clone(),
                            excerpt.display_range.start,
                            span,
                        )
                    })
                    .collect::<Vec<_>>()
            });
            DocumentHighlight::sort(&mut spans);
            if DocumentHighlight::find_for_offset(&spans, caret).is_some() {
                state.set(Some(ProjectionHighlights {
                    current: guard,
                    spans,
                }));
            }
        });
        self.common
            .proxy
            .get_document_highlights(path, position, send);
    }

    pub(crate) fn display_document_highlights(&self) -> Vec<DocumentHighlight> {
        if self.doc().projection.get_untracked().is_none() {
            return self.doc().highlights.with_untracked(|highlights| {
                highlights.clone().unwrap_or_default()
            });
        }
        self.projection_highlights.with_untracked(|state| {
            state
                .as_ref()
                .filter(|state| (state.current)())
                .map(|state| state.spans.clone())
                .unwrap_or_default()
        })
    }

    pub fn jump_highlight(&self, direction: InlineFindDirection) {
        let cursor_offset = self.cursor().with_untracked(|c| c.offset());

        let highlights = self.display_document_highlights();
        let new_offset =
            DocumentHighlight::find_for_offset(&highlights, cursor_offset).map(
                |index| {
                    let new_index = match direction {
                        InlineFindDirection::Left => {
                            if index == 0 {
                                highlights.len() - 1
                            } else {
                                index - 1
                            }
                        }
                        InlineFindDirection::Right => (index + 1) % highlights.len(),
                    };
                    highlights[new_index].start
                },
            );

        if let Some(new_offset) = new_offset {
            self.run_move_command(
                &lapce_core::movement::Movement::Offset(new_offset),
                None,
                Modifiers::empty(),
            );
        }
    }
}

impl EditorData {
    /// Ask for signature help after typing "(" or ",", and drop the popup after
    /// ")". Projection (excerpt) documents are skipped. The answer arrives as
    /// `CoreNotification::SignatureHelpResponse` and is matched by request id.
    fn update_signature_help(&self, typed: &str) {
        let signature = self.common.signature.clone();
        let mut chars = typed.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            return;
        };
        if c == ')' {
            signature.dismiss();
            return;
        }
        if !crate::signature::is_trigger_char(c)
            || !self.common.config.get_untracked().editor.show_signature
        {
            return;
        }
        let doc = self.doc();
        if doc.projection.get_untracked().is_some() || !doc.loaded() {
            return;
        }
        let Some(path) = doc.content.with_untracked(|content| content.path().cloned())
        else {
            return;
        };
        let offset = self.cursor().with_untracked(|cursor| cursor.offset());
        let position = doc
            .buffer
            .with_untracked(|buffer| buffer.offset_to_position(offset));
        let rev = doc.buffer.with_untracked(|buffer| buffer.rev());
        // A request for another editor must not leave the old popup up while
        // it is pending. Same editor: keep it, so a comma does not flicker.
        if signature.request_editor.get_untracked() != self.id() {
            signature.dismiss();
        }
        let request_id = signature.next_request_id(self.id(), offset, rev);
        self.common.proxy.signature_help(request_id, path, position);
    }
}

impl KeyPressFocus for EditorData {
    fn get_mode(&self) -> Mode {
        if self.common.find.visual.get_untracked() && self.find_focus.get_untracked()
        {
            Mode::Insert
        } else {
            self.cursor().with_untracked(|c| c.get_mode())
        }
    }

    #[instrument]
    fn check_condition(&self, condition: Condition) -> bool {
        match condition {
            Condition::InputFocus => {
                self.common.find.visual.get_untracked()
                    && self.find_focus.get_untracked()
            }
            Condition::ListFocus => self.has_completions(),
            Condition::CompletionFocus => self.has_completions(),
            Condition::InlineCompletionVisible => self.has_inline_completions(),
            Condition::OnScreenFindActive => {
                self.on_screen_find.with_untracked(|f| f.active)
            }
            Condition::InSnippet => self.snippet.with_untracked(|s| s.is_some()),
            Condition::EditorFocus => self
                .doc()
                .content
                .with_untracked(|content| !content.is_local()),
            Condition::SearchFocus => {
                self.common.find.visual.get_untracked()
                    && self.find_focus.get_untracked()
                    && !self.common.find.replace_focus.get_untracked()
            }
            Condition::ReplaceFocus => {
                self.common.find.visual.get_untracked()
                    && self.find_focus.get_untracked()
                    && self.common.find.replace_focus.get_untracked()
            }
            Condition::SearchActive => {
                if self.common.config.get_untracked().core.modal
                    && self.cursor().with_untracked(|c| !c.is_normal())
                {
                    false
                } else {
                    self.common.find.visual.get_untracked()
                }
            }
            _ => false,
        }
    }

    #[instrument]
    fn run_command(
        &self,
        command: &crate::command::LapceCommand,
        count: Option<usize>,
        mods: Modifiers,
    ) -> CommandExecuted {
        if self.common.find.visual.get_untracked() && self.find_focus.get_untracked()
        {
            match &command.kind {
                CommandKind::Edit(_)
                | CommandKind::Move(_)
                | CommandKind::MultiSelection(_) => {
                    if self.common.find.replace_focus.get_untracked() {
                        self.common.internal_command.send(
                            InternalCommand::ReplaceEditorCommand {
                                command: command.clone(),
                                count,
                                mods,
                            },
                        );
                    } else {
                        self.common.internal_command.send(
                            InternalCommand::FindEditorCommand {
                                command: command.clone(),
                                count,
                                mods,
                            },
                        );
                    }
                    return CommandExecuted::Yes;
                }
                _ => {}
            }
        }

        match &command.kind {
            crate::command::CommandKind::Workbench(_) => CommandExecuted::No,
            crate::command::CommandKind::Edit(cmd) => self.run_edit_command(cmd),
            crate::command::CommandKind::Move(cmd) => {
                let movement = cmd.to_movement(count);
                self.run_move_command(&movement, count, mods)
            }
            crate::command::CommandKind::Scroll(cmd) => {
                if self
                    .doc()
                    .content
                    .with_untracked(|content| content.is_local())
                {
                    return CommandExecuted::No;
                }
                self.run_scroll_command(cmd, count, mods)
            }
            crate::command::CommandKind::Focus(cmd) => {
                if self
                    .doc()
                    .content
                    .with_untracked(|content| content.is_local())
                {
                    return CommandExecuted::No;
                }
                self.run_focus_command(cmd, count, mods)
            }
            crate::command::CommandKind::MotionMode(cmd) => {
                self.run_motion_mode_command(cmd, count)
            }
            crate::command::CommandKind::MultiSelection(cmd) => {
                self.run_multi_selection_command(cmd)
            }
        }
    }

    fn expect_char(&self) -> bool {
        if self.common.find.visual.get_untracked() && self.find_focus.get_untracked()
        {
            false
        } else {
            self.inline_find.with_untracked(|f| f.is_some())
                || self.on_screen_find.with_untracked(|f| f.active)
        }
    }

    fn receive_char(&self, c: &str) {
        if self.common.find.visual.get_untracked() && self.find_focus.get_untracked()
        {
            // find/relace editor receive char
            if self.common.find.replace_focus.get_untracked() {
                self.common.internal_command.send(
                    InternalCommand::ReplaceEditorReceiveChar { s: c.to_string() },
                );
            } else {
                self.common.internal_command.send(
                    InternalCommand::FindEditorReceiveChar { s: c.to_string() },
                );
            }
        } else {
            // normal editor receive char
            if self.get_mode() == Mode::Insert {
                let mut cursor = self.cursor().get_untracked();
                let deltas = self.doc().do_insert(
                    &mut cursor,
                    c,
                    &self.common.config.get_untracked(),
                );
                self.cursor().set(cursor);

                let php_space_trigger =
                    self.doc().content.with_untracked(|content| {
                        content.path().is_some_and(|path| {
                            crate::project_completion::php_completion_path(path)
                        })
                    }) && self.doc().buffer.with_untracked(|b| {
                        let offset =
                            self.cursor().with_untracked(|cursor| cursor.offset());
                        let start = b
                            .text()
                            .at_or_next_codepoint_boundary(
                                offset.saturating_sub(256),
                            )
                            .unwrap_or(offset);
                        crate::php_completion::immediate(
                            &b.slice_to_cow(start..offset),
                        )
                    });
                if php_space_trigger
                    || !c
                        .chars()
                        .all(|c| c.is_whitespace() || c.is_ascii_whitespace())
                {
                    self.update_completion(false);
                } else {
                    self.cancel_completion();
                }

                self.update_inline_completion(
                    InlineCompletionTriggerKind::Automatic,
                );

                self.apply_deltas(&deltas);
                if !deltas.is_empty() {
                    self.sync_snippet_mirrors();
                }
                self.update_signature_help(c);
            } else if let Some(direction) = self.inline_find.get_untracked() {
                self.inline_find(direction.clone(), c);
                self.last_inline_find.set(Some((direction, c.to_string())));
                self.inline_find.set(None);
            } else if self.on_screen_find.with_untracked(|f| f.active) {
                self.on_screen_find.update(|find| {
                    let pattern = format!("{}{c}", find.pattern);
                    find.regions = self.on_screen_find(&pattern);
                    find.pattern = pattern;
                });
            }
        }
    }
}

/// Custom signal wrapper for [`Doc`], because [`Editor`] only knows it as a
/// `Rc<dyn Document>`, and there is currently no way to have an `RwSignal<Rc<Doc>>` and
/// an `RwSignal<Rc<dyn Document>>`.
///
// FIXME: This could possibly be swapped with a generic impl?
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DocSignal {
    // TODO: replace with ReadSignal once that impls `track`
    inner: RwSignal<Rc<dyn Document>>,
}
impl DocSignal {
    pub fn get(&self) -> Rc<Doc> {
        let doc = self.inner.get();
        (doc as Rc<dyn ::std::any::Any>)
            .downcast()
            .expect("doc is not Rc<Doc>")
    }

    pub fn get_untracked(&self) -> Rc<Doc> {
        let doc = self.inner.get_untracked();
        (doc as Rc<dyn ::std::any::Any>)
            .downcast()
            .expect("doc is not Rc<Doc>")
    }

    pub fn with<O>(&self, f: impl FnOnce(&Rc<Doc>) -> O) -> O {
        self.inner.with(|doc| {
            let doc = doc.clone();
            let doc: Rc<Doc> = (doc as Rc<dyn ::std::any::Any>)
                .downcast()
                .expect("doc is not Rc<Doc>");
            f(&doc)
        })
    }

    pub fn with_untracked<O>(&self, f: impl FnOnce(&Rc<Doc>) -> O) -> O {
        self.inner.with_untracked(|doc| {
            let doc = doc.clone();
            let doc: Rc<Doc> = (doc as Rc<dyn ::std::any::Any>)
                .downcast()
                .expect("doc is not Rc<Doc>");
            f(&doc)
        })
    }

    pub fn track(&self) {
        self.inner.track();
    }
}

/// Checks if completion should be triggered if the received command
/// is one that inserts whitespace or deletes whitespace
fn show_completion(
    cmd: &EditCommand,
    doc: &Rope,
    deltas: &[(Rope, RopeDelta, InvalLines)],
) -> bool {
    match cmd {
        EditCommand::DeleteBackward
        | EditCommand::DeleteForward
        | EditCommand::DeleteWordBackward
        | EditCommand::DeleteWordForward
        | EditCommand::DeleteForwardAndInsert => {
            let start = match deltas.first().and_then(|delta| delta.1.els.first()) {
                Some(lapce_xi_rope::DeltaElement::Copy(_, start)) => *start,
                _ => 0,
            };

            let end = match deltas.first().and_then(|delta| delta.1.els.get(1)) {
                Some(lapce_xi_rope::DeltaElement::Copy(end, _)) => *end,
                _ => 0,
            };

            if start > 0 && end > start {
                !doc.slice_to_cow(start..end)
                    .chars()
                    .all(|c| c.is_whitespace() || c.is_ascii_whitespace())
            } else {
                true
            }
        }
        _ => false,
    }
}

fn show_inline_completion(cmd: &EditCommand) -> bool {
    matches!(
        cmd,
        EditCommand::DeleteBackward
            | EditCommand::DeleteForward
            | EditCommand::DeleteWordBackward
            | EditCommand::DeleteWordForward
            | EditCommand::DeleteForwardAndInsert
            | EditCommand::IndentLine
            | EditCommand::InsertMode
    )
}

// TODO(minor): Should we just put this on view, since it only requires those values?
pub(crate) fn compute_screen_lines(
    config: ReadSignal<Arc<LapceConfig>>,
    base: RwSignal<ScreenLinesBase>,
    view_kind: ReadSignal<EditorViewKind>,
    doc: &Doc,
    lines: &Lines,
    text_prov: impl TextLayoutProvider + Clone,
    config_id: ConfigId,
) -> ScreenLines {
    // TODO: this should probably be a get since we need to depend on line-height
    let config = config.get();
    let line_height = config.editor.line_height();

    let (y0, y1) = base
        .with_untracked(|base| (base.active_viewport.y0, base.active_viewport.y1));
    // Get the start and end (visual) lines that are visible in the viewport
    let min_vline = VLine((y0 / line_height as f64).floor() as usize);
    let max_vline = VLine((y1 / line_height as f64).ceil() as usize);

    let cache_rev = doc.cache_rev.get();
    lines.check_cache_rev(cache_rev);
    // TODO(minor): we don't really need to depend on various subdetails that aren't affecting how
    // the screen lines are set up, like the title of a scratch document.
    doc.content.track();
    doc.loaded.track();

    let min_info = once_cell::sync::Lazy::new(|| {
        lines
            .iter_vlines(text_prov.clone(), false, min_vline)
            .next()
    });

    match view_kind.get() {
        EditorViewKind::Normal => {
            let mut rvlines = Vec::new();
            let mut info = HashMap::new();

            let Some(min_info) = *min_info else {
                return ScreenLines {
                    lines: Rc::new(rvlines),
                    info: Rc::new(info),
                    diff_sections: None,
                    base,
                };
            };

            // TODO: the original was min_line..max_line + 1, are we iterating too little now?
            // the iterator is from min_vline..max_vline
            let count = max_vline.get() - min_vline.get();
            let iter = lines.iter_rvlines_init(
                text_prov,
                cache_rev,
                config_id,
                min_info.rvline,
                false,
            );

            // let range = doc.folding_ranges.get().get_folded_range();
            // let mut init_index = 0;

            for (i, vline_info) in iter.enumerate() {
                if rvlines.len() >= count {
                    break;
                }

                // let (folded, next_index) =
                //     range.contain_line(init_index, vline_info.rvline.line as u32);
                // init_index = next_index;
                // if folded {
                //     continue;
                // }
                rvlines.push(vline_info.rvline);

                let y_idx = min_vline.get() + i;
                let vline_y = y_idx * line_height;
                let line_y = vline_y - vline_info.rvline.line_index * line_height;

                // Add the information to make it cheap to get in the future.
                // This y positions are shifted by the baseline y0
                info.insert(
                    vline_info.rvline,
                    LineInfo {
                        y: line_y as f64 - y0,
                        vline_y: vline_y as f64 - y0,
                        vline_info,
                    },
                );
            }

            ScreenLines {
                lines: Rc::new(rvlines),
                info: Rc::new(info),
                diff_sections: None,
                base,
            }
        }
        EditorViewKind::Diff(diff_info) => {
            // TODO: let lines in diff view be wrapped, possibly screen_lines should be impl'd
            // on DiffEditorData

            let mut y_idx = 0;
            let mut rvlines = Vec::new();
            let mut info = HashMap::new();
            let mut diff_sections = Vec::new();
            let mut last_change: Option<&DiffLines> = None;
            let mut changes = diff_info.changes.iter().peekable();
            let is_right = diff_info.is_right;

            let line_y = |info: VLineInfo<()>, vline_y: usize| -> usize {
                vline_y.saturating_sub(info.rvline.line_index * line_height)
            };

            while let Some(change) = changes.next() {
                match (is_right, change) {
                    (true, DiffLines::Left(range)) => {
                        if let Some(DiffLines::Right(_)) = changes.peek() {
                        } else {
                            let len = range.len();
                            diff_sections.push(DiffSection {
                                y_idx,
                                height: len,
                                kind: DiffSectionKind::NoCode,
                            });
                            y_idx += len;
                        }
                    }
                    (false, DiffLines::Right(range)) => {
                        let len = if let Some(DiffLines::Left(r)) = last_change {
                            range.len() - r.len().min(range.len())
                        } else {
                            range.len()
                        };
                        if len > 0 {
                            diff_sections.push(DiffSection {
                                y_idx,
                                height: len,
                                kind: DiffSectionKind::NoCode,
                            });
                            y_idx += len;
                        }
                    }
                    (true, DiffLines::Right(range))
                    | (false, DiffLines::Left(range)) => {
                        // TODO: count vline count in the range instead
                        let height = range.len();

                        diff_sections.push(DiffSection {
                            y_idx,
                            height,
                            kind: if is_right {
                                DiffSectionKind::Added
                            } else {
                                DiffSectionKind::Removed
                            },
                        });

                        let initial_y_idx = y_idx;
                        // Mopve forward by the count given.
                        y_idx += height;

                        if y_idx < min_vline.get() {
                            if is_right {
                                if let Some(DiffLines::Left(r)) = last_change {
                                    // TODO: count vline count in the other editor since this is skipping an amount dependent on those vlines
                                    let len = r.len() - r.len().min(range.len());
                                    if len > 0 {
                                        diff_sections.push(DiffSection {
                                            y_idx,
                                            height: len,
                                            kind: DiffSectionKind::NoCode,
                                        });
                                        y_idx += len;
                                    }
                                };
                            }
                            last_change = Some(change);
                            continue;
                        }

                        let start_rvline =
                            lines.rvline_of_line(&text_prov, range.start);

                        // TODO: this wouldn't need to produce vlines if screen lines didn't
                        // require them.
                        let iter = lines
                            .iter_rvlines_init(
                                &text_prov,
                                cache_rev,
                                config_id,
                                start_rvline,
                                false,
                            )
                            .take_while(|vline_info| {
                                vline_info.rvline.line < range.end
                            })
                            .enumerate();
                        for (i, rvline_info) in iter {
                            let rvline = rvline_info.rvline;
                            if initial_y_idx + i < min_vline.0 {
                                continue;
                            }

                            rvlines.push(rvline);
                            let vline_y = (initial_y_idx + i) * line_height;
                            info.insert(
                                rvline,
                                LineInfo {
                                    y: line_y(rvline_info, vline_y) as f64 - y0,
                                    vline_y: vline_y as f64 - y0,
                                    vline_info: rvline_info,
                                },
                            );

                            if initial_y_idx + i > max_vline.0 {
                                break;
                            }
                        }

                        if is_right {
                            if let Some(DiffLines::Left(r)) = last_change {
                                // TODO: count vline count in the other editor since this is skipping an amount dependent on those vlines
                                let len = r.len() - r.len().min(range.len());
                                if len > 0 {
                                    diff_sections.push(DiffSection {
                                        y_idx,
                                        height: len,
                                        kind: DiffSectionKind::NoCode,
                                    });
                                    y_idx += len;
                                }
                            };
                        }
                    }
                    (_, DiffLines::Both(bothinfo)) => {
                        let start = if is_right {
                            bothinfo.right.start
                        } else {
                            bothinfo.left.start
                        };
                        let len = bothinfo.right.len();
                        let diff_height = len
                            - bothinfo
                                .skip
                                .as_ref()
                                .map(|skip| skip.len().saturating_sub(1))
                                .unwrap_or(0);
                        if y_idx + diff_height < min_vline.get() {
                            y_idx += diff_height;
                            last_change = Some(change);
                            continue;
                        }

                        let start_rvline = lines.rvline_of_line(&text_prov, start);

                        let mut iter = lines
                            .iter_rvlines_init(
                                &text_prov,
                                cache_rev,
                                config_id,
                                start_rvline,
                                false,
                            )
                            .peekable();
                        while let Some(rvline_info) = iter.next() {
                            let line = rvline_info.rvline.line;

                            if line >= start + len {
                                break;
                            }

                            // Skip over the lines
                            if let Some(skip) = bothinfo.skip.as_ref() {
                                if Some(skip.start) == line.checked_sub(start) {
                                    y_idx += 1;

                                    // restart iterator after the skip
                                    let start_rvline = lines.rvline_of_line(
                                        &text_prov,
                                        start + skip.end,
                                    );

                                    iter = lines
                                        .iter_rvlines_init(
                                            &text_prov,
                                            cache_rev,
                                            config_id,
                                            start_rvline,
                                            false,
                                        )
                                        .peekable();

                                    continue;
                                }
                            }

                            // Add the vline if it is within view
                            if y_idx >= min_vline.get() {
                                rvlines.push(rvline_info.rvline);
                                let vline_y = y_idx * line_height;
                                info.insert(
                                    rvline_info.rvline,
                                    LineInfo {
                                        y: line_y(rvline_info, vline_y) as f64 - y0,
                                        vline_y: vline_y as f64 - y0,
                                        vline_info: rvline_info,
                                    },
                                );
                            }

                            y_idx += 1;

                            if y_idx - 1 > max_vline.get() {
                                break;
                            }
                        }
                    }
                }
                last_change = Some(change);
            }
            ScreenLines {
                lines: Rc::new(rvlines),
                info: Rc::new(info),
                diff_sections: Some(Rc::new(diff_sections)),
                base,
            }
        }
    }
}

fn parse_hover_resp(
    hover: lsp_types::Hover,
    config: &LapceConfig,
) -> Vec<MarkdownContent> {
    match hover.contents {
        HoverContents::Scalar(text) => match text {
            MarkedString::String(text) => parse_markdown(&text, 1.8, config),
            MarkedString::LanguageString(code) => parse_markdown(
                &format!("```{}\n{}\n```", code.language, code.value),
                1.8,
                config,
            ),
        },
        HoverContents::Array(array) => array
            .into_iter()
            .map(|t| from_marked_string(t, config))
            .rev()
            .reduce(|mut contents, more| {
                contents.push(MarkdownContent::Separator);
                contents.extend(more);
                contents
            })
            .unwrap_or_default(),
        HoverContents::Markup(content) => match content.kind {
            MarkupKind::PlainText => from_plaintext(&content.value, 1.8, config),
            MarkupKind::Markdown => parse_markdown(&content.value, 1.8, config),
        },
    }
}

#[derive(Debug)]
enum FindHintRs {
    NoMatchBreak,
    NoMatchContinue { pre_hint_len: u32 },
    MatchWithoutLocation,
    Match(Location),
}

fn find_hint(mut pre_hint_len: u32, index: u32, hint: &InlayHint) -> FindHintRs {
    use FindHintRs::*;
    match &hint.label {
        InlayHintLabel::String(text) => {
            let actual_col = pre_hint_len + hint.position.character;
            let actual_col_end = actual_col + (text.len() as u32);
            if actual_col > index {
                NoMatchBreak
            } else if actual_col <= index && index < actual_col_end {
                MatchWithoutLocation
            } else {
                pre_hint_len += text.len() as u32;
                NoMatchContinue { pre_hint_len }
            }
        }
        InlayHintLabel::LabelParts(parts) => {
            for part in parts {
                let actual_col = pre_hint_len + hint.position.character;
                let actual_col_end = actual_col + part.value.len() as u32;
                if index < actual_col {
                    return NoMatchBreak;
                } else if actual_col <= index && index < actual_col_end {
                    if let Some(location) = &part.location {
                        return Match(location.clone());
                    } else {
                        return MatchWithoutLocation;
                    }
                } else {
                    pre_hint_len += part.value.len() as u32;
                }
            }
            NoMatchContinue { pre_hint_len }
        }
    }
}

// Shift is part of the Match Pairs shortcut, not a request to select the span.
// Other shifted movements retain normal selection extension.
fn movement_extends_selection(
    movement: &lapce_core::movement::Movement,
    mods: Modifiers,
) -> bool {
    mods.shift() && !matches!(movement, lapce_core::movement::Movement::MatchPairs)
}

#[cfg(test)]
mod match_pairs_modifier_tests {
    use super::movement_extends_selection;
    use floem::keyboard::Modifiers;
    use lapce_core::movement::Movement;

    #[test]
    fn shortcut_shift_is_not_selection_but_arrows_still_extend() {
        let shortcut = Modifiers::CONTROL | Modifiers::SHIFT;
        assert!(!movement_extends_selection(&Movement::MatchPairs, shortcut));
        assert!(!movement_extends_selection(
            &Movement::MatchPairs,
            Modifiers::empty()
        ));
        assert!(movement_extends_selection(
            &Movement::Left,
            Modifiers::SHIFT
        ));
        assert!(movement_extends_selection(&Movement::Right, shortcut));
        assert!(!movement_extends_selection(
            &Movement::Left,
            Modifiers::CONTROL
        ));
    }
}

#[cfg(test)]
mod code_action_context_tests {
    #[test]
    fn projection_code_action_context_uses_canonical_offset_not_header_offset() {
        use crate::multibuffer::{Projection, Snapshot};
        use lapce_xi_rope::{Interval, spans::SpansBuilder};
        let source = Snapshot {
            path: "one.php".into(),
            buffer_id: 4,
            revision: 7,
            read_only: false,
            text: format!("{}$first = BROKEN;\n", "// omitted\n".repeat(100)),
        };
        let at = source.text.find("$first").unwrap();
        let projection = Projection::build(
            &[source.clone()],
            &[(source.path.clone(), at..source.text.len())],
            4096,
        )
        .unwrap();
        let display = projection.excerpts[0].display_range.start + 9;
        let anchor = projection.navigation_anchor(display).unwrap();
        let mut spans = SpansBuilder::new(source.text.len());
        spans.add_span(Interval::new(at + 9, at + 15), 1);
        let spans = spans.build();
        assert_eq!(super::containing_spans(&spans, anchor.offset), vec![1]);
        assert!(super::containing_spans(&spans, display).is_empty());
        assert!(projection.navigation_anchor(0).is_none());
    }
    use super::containing_spans;
    use lapce_xi_rope::{Interval, spans::Spans, spans::SpansBuilder};

    fn spans(entries: &[(usize, usize, u32)]) -> Spans<u32> {
        let mut b = SpansBuilder::new(100);
        for (start, end, value) in entries {
            b.add_span(Interval::new(*start, *end), *value);
        }
        b.build()
    }

    #[test]
    fn collects_spans_touching_the_caret() {
        let sp = spans(&[(10, 20, 1), (40, 50, 2)]);
        assert_eq!(containing_spans(&sp, 15), vec![1]);
        // Boundaries are inclusive: the caret at either edge of the
        // underline still sends that diagnostic with the request.
        assert_eq!(containing_spans(&sp, 10), vec![1]);
        assert_eq!(containing_spans(&sp, 20), vec![1]);
        assert_eq!(containing_spans(&sp, 45), vec![2]);
        assert!(containing_spans(&sp, 9).is_empty());
        assert!(containing_spans(&sp, 21).is_empty());
        assert!(containing_spans(&sp, 30).is_empty());
    }

    #[test]
    fn handles_empty_spans_and_edge_offsets() {
        let sp = spans(&[(0, 5, 1)]);
        assert_eq!(containing_spans(&sp, 0), vec![1]);
        assert_eq!(containing_spans(&sp, 5), vec![1]);
        let empty = spans(&[]);
        assert!(containing_spans(&empty, 10).is_empty());
    }
}

/// Keep formatter edits in canonical coordinates, including edits outside the
/// visible excerpt. The existing workspace-edit path owns source Undo/Redo.
fn source_format_edit(
    path: &std::path::Path,
    edits: Vec<lsp_types::TextEdit>,
) -> Option<lsp_types::WorkspaceEdit> {
    if edits.is_empty() {
        return None;
    }
    let uri = lsp_types::Url::from_file_path(path).ok()?;
    Some(lsp_types::WorkspaceEdit {
        changes: Some([(uri, edits)].into_iter().collect()),
        ..Default::default()
    })
}

#[cfg(test)]
mod projection_format_tests {
    use super::source_format_edit;
    use lsp_types::{Position, Range, TextEdit, Url};

    #[test]
    fn canonical_file_keeps_edits_outside_excerpt_and_unicode_path() {
        let path = std::path::Path::new("/tmp/format space/日本語.php");
        let edits = vec![
            TextEdit::new(
                Range::new(Position::new(0, 0), Position::new(0, 0)),
                "<?php\n".into(),
            ),
            TextEdit::new(
                Range::new(Position::new(12342, 9), Position::new(12342, 15)),
                "FIXED".into(),
            ),
        ];
        let edit = source_format_edit(path, edits.clone()).unwrap();
        let changes = edit.changes.unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[&Url::from_file_path(path).unwrap()], edits);
    }

    #[test]
    fn empty_format_response_does_not_open_a_source() {
        assert!(
            source_format_edit(std::path::Path::new("/tmp/one.php"), vec![])
                .is_none()
        );
    }

    #[test]
    fn late_format_response_uses_live_origin_guard() {
        use std::{cell::Cell, rc::Rc};
        let revision = Rc::new(Cell::new(7));
        let live = revision.clone();
        let guard =
            crate::rename::SourceRenameGuard::new(Rc::new(move || live.get() == 7));
        assert!(guard.current());
        revision.set(8);
        assert!(!guard.current());
    }
}

#[derive(Clone)]
struct ProjectionHighlights {
    current: Rc<dyn Fn() -> bool>,
    spans: Vec<DocumentHighlight>,
}

/// Highlights never cross into headers, another excerpt or hidden source text.
fn projected_highlight_range(
    source: std::ops::Range<usize>,
    display: usize,
    span: std::ops::Range<usize>,
) -> Option<DocumentHighlight> {
    if span.start >= span.end || span.start < source.start || span.end > source.end {
        return None;
    }
    Some(DocumentHighlight {
        start: display.checked_add(span.start.checked_sub(source.start)?)?,
        end: display.checked_add(span.end.checked_sub(source.start)?)?,
    })
}

#[cfg(test)]
mod projection_highlight_tests {
    use super::projected_highlight_range;
    #[test]
    fn projection_highlight_maps_nonzero_source_byte_offsets() {
        let span =
            projected_highlight_range(280000..280100, 80, 280020..280027).unwrap();
        assert_eq!((span.start, span.end), (100, 107));
        let span = projected_highlight_range(30..40, 80, 30..40).unwrap();
        assert_eq!((span.start, span.end), (80, 90));
    }
    #[test]
    fn projection_highlight_refuses_empty_reversed_and_cross_excerpt() {
        for span in [20..20, 24..21, 19..22, 22..31, 5..15, 35..40] {
            assert!(projected_highlight_range(20..30, 80, span).is_none());
        }
    }
    #[test]
    fn projection_highlight_refuses_display_overflow() {
        assert!(projected_highlight_range(20..30, usize::MAX - 2, 21..25).is_none());
    }
}

/// Validate before converting: the editor's general coordinate helpers clamp.
fn canonical_highlight_offsets(
    buffer: &impl RopeTextPosition,
    range: lsp_types::Range,
) -> Option<std::ops::Range<usize>> {
    if range.start >= range.end || range.end.line as usize > buffer.last_line() {
        return None;
    }
    let start = buffer.offset_of_position(&range.start);
    let end = buffer.offset_of_position(&range.end);
    (buffer.offset_to_position(start) == range.start
        && buffer.offset_to_position(end) == range.end)
        .then_some(start..end)
}

#[cfg(test)]
mod projection_highlight_position_tests {
    use super::*;
    fn range(a: u32, b: u32) -> lsp_types::Range {
        lsp_types::Range::new(
            lsp_types::Position::new(0, a),
            lsp_types::Position::new(0, b),
        )
    }
    #[test]
    fn projection_highlight_utf16_maps_non_ascii_to_byte_offsets() {
        let buffer = RopeTextVal::new(Rope::from("λ😀name\r\nnext"));
        assert_eq!(
            canonical_highlight_offsets(&buffer, range(1, 7)),
            Some(2..10)
        );
    }
    #[test]
    fn projection_highlight_refuses_clamped_or_split_surrogate_positions() {
        let buffer = RopeTextVal::new(Rope::from("λ😀name\r\nnext"));
        for range in [
            range(1, 2),
            range(1, 200),
            range(7, 3),
            range(3, 3),
            lsp_types::Range::new(
                lsp_types::Position::new(0, 1),
                lsp_types::Position::new(u32::MAX, 0),
            ),
        ] {
            assert!(canonical_highlight_offsets(&buffer, range).is_none());
        }
    }
}

/// A definition at identical coordinates in another file is still a destination.
/// Only a definition of this symbol in this document should switch to usages.
fn definition_is_current_symbol(
    source: &std::path::Path,
    symbol_start: lsp_types::Position,
    definition: &Location,
) -> bool {
    definition.range.start == symbol_start
        && lsp_types::Url::from_file_path(source)
            .is_ok_and(|source_uri| source_uri == definition.uri)
}

#[cfg(test)]
mod definition_identity_tests {
    use super::*;
    use lsp_types::{Position, Url};
    use std::path::PathBuf;

    fn source() -> PathBuf {
        std::env::temp_dir()
            .join("gravity definition identity")
            .join("source.php")
    }

    fn location(path: &std::path::Path, line: u32, character: u32) -> Location {
        let start = Position::new(line, character);
        Location::new(Url::from_file_path(path).unwrap(), Range::new(start, start))
    }

    #[test]
    fn definition_identity_cross_file_equal_coordinates_is_destination() {
        let source = source();
        let target = source.with_file_name("target.php");
        let start = Position::new(4, 8);
        assert!(!definition_is_current_symbol(
            &source,
            start,
            &location(&target, 4, 8)
        ));
    }

    #[test]
    fn definition_identity_same_file_same_symbol_opens_usages() {
        let source = source();
        assert!(definition_is_current_symbol(
            &source,
            Position::new(4, 8),
            &location(&source, 4, 8)
        ));
    }

    #[test]
    fn definition_identity_same_file_other_symbol_is_destination() {
        let source = source();
        for (line, col) in [(3, 8), (4, 7), (5, 8), (4, 9)] {
            assert!(!definition_is_current_symbol(
                &source,
                Position::new(4, 8),
                &location(&source, line, col)
            ));
        }
    }

    #[test]
    fn definition_identity_non_file_uri_is_not_self() {
        let source = source();
        let start = Position::new(4, 8);
        let definition = Location::new(
            Url::parse("untitled:generated.php").unwrap(),
            Range::new(start, start),
        );
        assert!(!definition_is_current_symbol(&source, start, &definition));
        assert!(!definition_is_current_symbol(
            std::path::Path::new("relative.php"),
            start,
            &location(&source, 4, 8)
        ));
    }
}

#[cfg(test)]
mod completion_ui_thread_guards {
    #[test]
    #[ignore]
    fn completion_profile_vendor_baseline() {
        use std::{hint::black_box, path::Path, time::Instant};
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../scripts/fixtures/laravel");
        assert!(root.join("vendor/laravel/framework").is_dir());
        let lock_bytes =
            std::fs::metadata(root.join("composer.lock")).unwrap().len();
        assert!(lock_bytes > 100_000);
        let file = root.join("app/Http/Controllers/Controller.php");
        let cold_start = Instant::now();
        let profile = lapce_core::project_profile::detect(&file);
        let cold_detect_us = cold_start.elapsed().as_micros();
        assert!(profile.laravel);
        let iterations = 100;
        let start = Instant::now();
        for _ in 0..iterations {
            let found = lapce_core::project_profile::detect(black_box(&file));
            assert_eq!(found, profile);
            black_box(found);
        }
        let detect_us = start.elapsed().as_micros();
        let start = Instant::now();
        for _ in 0..iterations {
            black_box(&profile);
        }
        let snapshot_us = start.elapsed().as_micros();
        println!(
            "profile_only iterations={iterations} lock_bytes={lock_bytes} packages={} cold_detect_us={cold_detect_us} detect_us={detect_us} detect_us_per_call={:.2} borrowed_snapshot_us={snapshot_us}; not end-to-end completion latency",
            profile.packages.len(),
            detect_us as f64 / iterations as f64
        );
    }

    #[test]
    fn local_completion_uses_worker_profile_without_filesystem_discovery() {
        // Architectural regression guard: discovery belongs to the syntax
        // worker, where cancellation can discard superseded work.
        let source = include_str!("editor.rs");
        let body = source
            .split("    fn local_completion_items_for(")
            .nth(1)
            .unwrap()
            .split("    fn update_completion(")
            .next()
            .unwrap();
        assert!(!body.contains("project_profile::detect("));
        assert!(!body.contains("std::fs::"));
        assert!(body.contains("let project = &syntax.project;"));
    }
}

#[cfg(test)]
mod php_preview_context_subscription_tests {
    use floem::reactive::{Scope, SignalGet, SignalUpdate};
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn preview_document_swap_rebinds_syntax_ready_subscription() {
        let scope = Scope::new();
        let old_syntax = scope.create_rw_signal(None::<u64>);
        let new_syntax = scope.create_rw_signal(None::<u64>);
        let active_document = scope.create_rw_signal(old_syntax);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let observed = seen.clone();
        scope.create_effect(move |_| {
            // Same dependency order as EditorData: document identity, then
            // syntax. Reading identity untracked misses new_syntax below.
            let syntax = active_document.get();
            if let Some(revision) = syntax.get() {
                observed.borrow_mut().push(revision);
            }
        });
        old_syntax.set(Some(1));
        active_document.set(new_syntax);
        new_syntax.set(Some(11));
        let before = seen.borrow().clone();
        old_syntax.set(Some(2));
        assert_eq!(*seen.borrow(), before, "old preview must be unsubscribed");
        assert!(before.contains(&11), "new preview context must retrigger completion");
        scope.dispose();
    }

    #[test]
    fn editor_context_effect_tracks_preview_document_identity() {
        let source = include_str!("editor.rs");
        let effect = source.split("        cx.create_effect(move |previous| {")
            .nth(1).unwrap().split("        data\n").next().unwrap();
        assert!(effect.contains("let doc = editor.doc_signal().get();"));
        assert!(!effect.contains("let doc = editor.doc();"));
    }
}
