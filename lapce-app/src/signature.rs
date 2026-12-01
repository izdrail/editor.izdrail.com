//! Signature help state and the pure text logic behind the parameter popup.
//!
//! The proxy already forwards `textDocument/signatureHelp` answers as
//! `CoreNotification::SignatureHelpResponse`. This module holds what the app
//! does with one: decide whether it is still current, and turn it into a label
//! with the active parameter marked. The popup view and the trigger live
//! elsewhere and read this state.

use std::ops::Range;

use floem::{
    peniko::kurbo::Rect,
    reactive::{RwSignal, Scope, SignalGet, SignalUpdate},
    views::editor::id::EditorId,
};
use lsp_types::{ParameterLabel, SignatureHelp, SignatureInformation};

/// What the popup shows: one signature label and the byte range of the active
/// parameter inside it, when the server named one that can be located.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureView {
    pub label: String,
    pub active_parameter: Option<Range<usize>>,
    /// 0-based index of the signature shown, and how many the server sent.
    pub index: usize,
    pub count: usize,
}

#[derive(Clone)]
pub struct SignatureData {
    pub active: RwSignal<bool>,
    pub offset: RwSignal<usize>,
    pub editor_id: RwSignal<EditorId>,
    pub view: RwSignal<Option<SignatureView>>,
    pub layout_rect: RwSignal<Rect>,
    /// Id of the newest signature request issued. A response carrying any
    /// other id is stale and must not replace what is shown.
    pub request_id: RwSignal<usize>,
    /// Editor and caret offset the newest request was issued for; a response
    /// is shown at these, not at wherever the caret is by the time it arrives.
    pub request_editor: RwSignal<EditorId>,
    pub request_offset: RwSignal<usize>,
    /// Buffer revision at request time; an edit since then makes the answer stale.
    pub request_rev: RwSignal<u64>,
}

impl SignatureData {
    pub fn new(cx: Scope) -> Self {
        Self {
            active: cx.create_rw_signal(false),
            offset: cx.create_rw_signal(0),
            editor_id: cx.create_rw_signal(EditorId::next()),
            view: cx.create_rw_signal(None),
            layout_rect: cx.create_rw_signal(Rect::ZERO),
            request_id: cx.create_rw_signal(0),
            request_editor: cx.create_rw_signal(EditorId::next()),
            request_offset: cx.create_rw_signal(0),
            request_rev: cx.create_rw_signal(0),
        }
    }

    /// Issue the id for a new request, superseding every one in flight, and
    /// remember where it was asked.
    pub fn next_request_id(
        &self,
        editor_id: EditorId,
        offset: usize,
        rev: u64,
    ) -> usize {
        let id = self.request_id.get_untracked() + 1;
        self.request_id.set(id);
        self.request_editor.set(editor_id);
        self.request_offset.set(offset);
        self.request_rev.set(rev);
        id
    }

    /// Hide the popup and reject late responses from before this call.
    pub fn dismiss(&self) {
        self.active.set(false);
        self.view.set(None);
        self.request_id.update(|id| *id += 1);
    }

    /// Apply a server answer. Returns whether it was shown. Only the newest
    /// request's answer is accepted, and an answer with no usable signature
    /// hides the popup instead of leaving the old one up.
    pub fn receive(
        &self,
        request_id: usize,
        help: &SignatureHelp,
        current_offset: usize,
        current_rev: u64,
    ) -> bool {
        if request_id != self.request_id.get_untracked()
            || current_offset != self.request_offset.get_untracked()
            || current_rev != self.request_rev.get_untracked()
        {
            // Superseded, or the caret moved or the text changed since the
            // question was asked: the answer describes a call that is gone.
            return false;
        }
        let editor_id = self.request_editor.get_untracked();
        let offset = self.request_offset.get_untracked();
        match signature_view(help) {
            Some(view) => {
                self.view.set(Some(view));
                self.offset.set(offset);
                self.editor_id.set(editor_id);
                self.active.set(true);
                true
            }
            None => {
                self.active.set(false);
                self.view.set(None);
                false
            }
        }
    }
}

/// Convert a UTF-16 code unit offset into a byte offset in `text`, the unit LSP
/// uses for `ParameterLabel::LabelOffsets`. An offset inside a surrogate pair
/// or past the end is refused rather than clamped.
fn utf16_to_byte(text: &str, offset: u32) -> Option<usize> {
    let mut units = 0u32;
    for (byte, ch) in text.char_indices() {
        if units == offset {
            return Some(byte);
        }
        if units > offset {
            return None;
        }
        units += ch.len_utf16() as u32;
    }
    (units == offset).then_some(text.len())
}

fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

/// Byte offset of `name` in `label`, searched only after the first "(" (so the
/// function name cannot match) and only where it is not part of a longer
/// identifier on either side.
fn find_parameter(label: &str, name: &str) -> Option<usize> {
    let from = label.find('(').map_or(0, |open| open + 1);
    let mut search = from;
    while let Some(found) = label[search..].find(name) {
        let start = search + found;
        let end = start + name.len();
        let before_ok = label[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !is_identifier_char(ch) || !name.starts_with(is_identifier_char));
        let after_ok = label[end..]
            .chars()
            .next()
            .is_none_or(|ch| !is_identifier_char(ch) || !name.ends_with(is_identifier_char));
        if before_ok && after_ok {
            return Some(start);
        }
        search = start + name.chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// Whether the text before the caret (one line) is still inside a call: more
/// "(" than ")". Strings are not parsed; this only decides when to hide the
/// popup, and a wrong "inside" is dismissed by the next edit or key.
pub fn inside_call(before_caret: &str) -> bool {
    let mut depth = 0i32;
    for ch in before_caret.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
    }
    depth > 0
}

fn parameter_range(
    signature: &SignatureInformation,
    index: usize,
) -> Option<Range<usize>> {
    let parameter = signature.parameters.as_ref()?.get(index)?;
    match &parameter.label {
        ParameterLabel::Simple(name) => {
            if name.is_empty() {
                return None;
            }
            let start = find_parameter(&signature.label, name)?;
            Some(start..start + name.len())
        }
        ParameterLabel::LabelOffsets([start, end]) => {
            let start = utf16_to_byte(&signature.label, *start)?;
            let end = utf16_to_byte(&signature.label, *end)?;
            (start < end).then_some(start..end)
        }
    }
}

/// Pick the signature and active parameter the way the LSP spec orders them:
/// the signature's own `active_parameter` beats the response-level one, and an
/// out-of-range `active_signature` falls back to the first signature.
pub fn signature_view(help: &SignatureHelp) -> Option<SignatureView> {
    let count = help.signatures.len();
    if count == 0 {
        return None;
    }
    let index = help
        .active_signature
        .map(|index| index as usize)
        .filter(|index| *index < count)
        .unwrap_or(0);
    let signature = &help.signatures[index];
    if signature.label.is_empty() {
        return None;
    }
    let active = signature
        .active_parameter
        .or(help.active_parameter)
        .map(|parameter| parameter as usize);
    Some(SignatureView {
        label: signature.label.clone(),
        active_parameter: active.and_then(|n| parameter_range(signature, n)),
        index,
        count,
    })
}

/// The label split around the active parameter: text before it, the parameter,
/// text after it. With no active parameter the whole label is the first part.
pub fn label_parts(view: &SignatureView) -> (String, String, String) {
    match &view.active_parameter {
        Some(range)
            if range.end <= view.label.len()
                && view.label.is_char_boundary(range.start)
                && view.label.is_char_boundary(range.end) =>
        {
            (
                view.label[..range.start].to_string(),
                view.label[range.clone()].to_string(),
                view.label[range.end..].to_string(),
            )
        }
        _ => (view.label.clone(), String::new(), String::new()),
    }
}

/// Whether typing `ch` should ask for signature help.
pub fn is_trigger_char(ch: char) -> bool {
    matches!(ch, '(' | ',')
}

#[cfg(test)]
mod tests {
    use floem::reactive::{Scope, SignalGet};
    use lsp_types::{ParameterInformation, ParameterLabel, SignatureInformation};

    use super::*;

    fn signature(
        label: &str,
        parameters: Vec<ParameterLabel>,
        active: Option<u32>,
    ) -> SignatureInformation {
        SignatureInformation {
            label: label.to_string(),
            documentation: None,
            parameters: Some(
                parameters
                    .into_iter()
                    .map(|label| ParameterInformation {
                        label,
                        documentation: None,
                    })
                    .collect(),
            ),
            active_parameter: active,
        }
    }

    fn help(
        signatures: Vec<SignatureInformation>,
        active_signature: Option<u32>,
        active_parameter: Option<u32>,
    ) -> SignatureHelp {
        SignatureHelp {
            signatures,
            active_signature,
            active_parameter,
        }
    }

    #[test]
    fn simple_label_marks_the_named_parameter() {
        let sig = signature(
            "fn add(a: i32, b: i32)",
            vec![
                ParameterLabel::Simple("a: i32".into()),
                ParameterLabel::Simple("b: i32".into()),
            ],
            None,
        );
        let view = signature_view(&help(vec![sig], None, Some(1))).unwrap();
        assert_eq!(&view.label[view.active_parameter.clone().unwrap()], "b: i32");
        assert_eq!((view.index, view.count), (0, 1));
    }

    #[test]
    fn offsets_are_utf16_not_bytes() {
        // "é" is 2 bytes but 1 UTF-16 unit, "😀" is 4 bytes and 2 units.
        let label = "f(é: int, 😀: int)";
        let units: Vec<u16> = label.encode_utf16().collect();
        let start = units.iter().position(|u| *u == 0xD83D).unwrap() as u32;
        let end = start + 2 + ": int".len() as u32;
        let sig = signature(
            label,
            vec![
                ParameterLabel::LabelOffsets([2, 8]),
                ParameterLabel::LabelOffsets([start, end]),
            ],
            None,
        );
        let second = signature_view(&help(vec![sig.clone()], None, Some(1))).unwrap();
        assert_eq!(&second.label[second.active_parameter.unwrap()], "😀: int");
        let first = signature_view(&help(vec![sig], None, Some(0))).unwrap();
        assert_eq!(&first.label[first.active_parameter.unwrap()], "é: int");
    }

    #[test]
    fn offset_inside_a_surrogate_pair_is_refused() {
        assert_eq!(utf16_to_byte("a😀b", 1), Some(1));
        assert_eq!(utf16_to_byte("a😀b", 2), None);
        assert_eq!(utf16_to_byte("a😀b", 3), Some(5));
        assert_eq!(utf16_to_byte("ab", 5), None);
    }

    #[test]
    fn signature_level_active_parameter_beats_response_level() {
        let sig = signature(
            "f(a, b)",
            vec![
                ParameterLabel::Simple("a".into()),
                ParameterLabel::Simple("b".into()),
            ],
            Some(0),
        );
        let view = signature_view(&help(vec![sig], None, Some(1))).unwrap();
        assert_eq!(&view.label[view.active_parameter.unwrap()], "a");
    }

    #[test]
    fn out_of_range_values_degrade_without_panic() {
        let sig = signature("f(a)", vec![ParameterLabel::Simple("a".into())], None);
        let view =
            signature_view(&help(vec![sig.clone()], Some(7), Some(9))).unwrap();
        assert_eq!(view.index, 0);
        assert_eq!(view.active_parameter, None);
        // The label is still shown even though no parameter can be marked.
        assert_eq!(view.label, "f(a)");
        let missing = SignatureInformation {
            parameters: None,
            ..sig
        };
        assert_eq!(
            signature_view(&help(vec![missing], None, Some(0)))
                .unwrap()
                .active_parameter,
            None
        );
    }

    #[test]
    fn no_signatures_or_empty_label_shows_nothing() {
        assert_eq!(signature_view(&help(vec![], None, None)), None);
        let empty = signature("", vec![], None);
        assert_eq!(signature_view(&help(vec![empty], None, None)), None);
    }

    #[test]
    fn overload_selected_by_active_signature() {
        let a = signature("f(a)", vec![ParameterLabel::Simple("a".into())], None);
        let b = signature(
            "f(a, b)",
            vec![
                ParameterLabel::Simple("a".into()),
                ParameterLabel::Simple("b".into()),
            ],
            None,
        );
        let view = signature_view(&help(vec![a, b], Some(1), Some(1))).unwrap();
        assert_eq!((view.index, view.count), (1, 2));
        assert_eq!(&view.label[view.active_parameter.unwrap()], "b");
    }

    #[test]
    fn label_parts_split_around_the_active_parameter() {
        let sig = signature(
            "f(a, b)",
            vec![
                ParameterLabel::Simple("a".into()),
                ParameterLabel::Simple("b".into()),
            ],
            None,
        );
        let view = signature_view(&help(vec![sig], None, Some(1))).unwrap();
        assert_eq!(
            label_parts(&view),
            ("f(a, ".to_string(), "b".to_string(), ")".to_string())
        );
        let none = SignatureView {
            active_parameter: None,
            ..view.clone()
        };
        assert_eq!(
            label_parts(&none),
            ("f(a, b)".to_string(), String::new(), String::new())
        );
        let bad = SignatureView {
            active_parameter: Some(3..99),
            ..view
        };
        assert_eq!(label_parts(&bad).1, "");
    }

    #[test]
    fn trigger_characters() {
        assert!(is_trigger_char('('));
        assert!(is_trigger_char(','));
        assert!(!is_trigger_char('a'));
    }

    #[test]
    fn stale_response_is_dropped_and_empty_answer_hides_the_popup() {
        let cx = Scope::new();
        let data = SignatureData::new(cx);
        let editor = EditorId::next();
        let sig = signature("f(a)", vec![ParameterLabel::Simple("a".into())], None);
        let answer = help(vec![sig], None, Some(0));
        let first = data.next_request_id(editor, 3, 7);
        let second = data.next_request_id(editor, 3, 7);
        assert!(!data.receive(first, &answer, 3, 7));
        assert!(!data.active.get_untracked());
        assert!(data.receive(second, &answer, 3, 7));
        assert!(data.active.get_untracked());
        let third = data.next_request_id(editor, 3, 7);
        assert!(!data.receive(third, &help(vec![], None, None), 3, 7));
        assert!(!data.active.get_untracked());
        assert_eq!(data.view.get_untracked(), None);
        cx.dispose();
    }

    #[test]
    fn moved_caret_or_edited_text_drops_the_answer() {
        let cx = Scope::new();
        let data = SignatureData::new(cx);
        let editor = EditorId::next();
        let sig = signature("f(a)", vec![ParameterLabel::Simple("a".into())], None);
        let answer = help(vec![sig], None, Some(0));
        let id = data.next_request_id(editor, 3, 7);
        assert!(!data.receive(id, &answer, 4, 7), "caret moved");
        assert!(!data.receive(id, &answer, 3, 8), "text edited");
        assert!(data.receive(id, &answer, 3, 7));
        cx.dispose();
    }

    #[test]
    fn inside_call_needs_an_unmatched_open_paren() {
        assert!(inside_call("greet("));
        assert!(inside_call("greet('a', foo("));
        assert!(inside_call("greet(foo(1), "));
        assert!(!inside_call("greet(1)"));
        assert!(!inside_call("greet"));
        assert!(!inside_call(""));
    }

    #[test]
    fn simple_label_ignores_the_function_name_and_partial_words() {
        // "a" must not match inside "data(" or inside "name", only the real
        // parameter after the opening parenthesis.
        let sig = signature(
            "data(name, a)",
            vec![ParameterLabel::Simple("a".into())],
            None,
        );
        let view = signature_view(&help(vec![sig], None, Some(0))).unwrap();
        let range = view.active_parameter.unwrap();
        assert_eq!(&view.label[range.clone()], "a");
        assert_eq!(range.start, "data(name, ".len());
    }

    #[test]
    fn dismiss_rejects_a_pending_response() {
        let cx = Scope::new();
        let data = SignatureData::new(cx);
        let editor = EditorId::next();
        let sig = signature("f(a)", vec![], None);
        let pending = data.next_request_id(editor, 3, 7);
        data.dismiss();
        assert!(!data.receive(pending, &help(vec![sig], None, None), 3, 7));
        assert!(!data.active.get_untracked());
        cx.dispose();
    }
}
