//! Per-server diagnostics slots. A server publish replaces only its own slot;
//! the editor shows the deduped union. Native PHP diagnostics are not stored
//! here: `Doc::init_diagnostics` re-adds them after every publish and drops
//! only the ones `native_yields` covers.

use std::{cell::RefCell, collections::BTreeMap, path::{Path, PathBuf}};

use lsp_types::Diagnostic;

thread_local! {
    // The publish handler runs on the UI thread, which is also the only reader.
    static SLOTS: RefCell<BTreeMap<PathBuf, BTreeMap<String, Vec<Diagnostic>>>> =
        const { RefCell::new(BTreeMap::new()) };
}

/// Normalised identity of a diagnostic: range, code, whitespace-folded message.
fn key(d: &Diagnostic) -> (lsp_types::Range, String, String) {
    (
        d.range,
        format!("{:?}", d.code),
        d.message.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase(),
    )
}

/// Union of the slots, ordered by range, duplicates collapsed. Slots are
/// visited in name order, so the first server keeps the copy it published.
pub fn merge<'a>(
    slots: impl IntoIterator<Item = &'a Vec<Diagnostic>>,
) -> Vec<Diagnostic> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<Diagnostic> = slots
        .into_iter()
        .flatten()
        .filter(|d| seen.insert(key(d)))
        .cloned()
        .collect();
    out.sort_by_key(|d| d.range.start);
    out
}

/// Store `source`'s latest diagnostics for `path` and return the merged view.
pub fn publish(path: &Path, source: String, diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    SLOTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        let per_path = slots.entry(path.to_path_buf()).or_default();
        if diagnostics.is_empty() {
            per_path.remove(&source);
        } else {
            per_path.insert(source, diagnostics);
        }
        let merged = merge(per_path.values());
        if per_path.is_empty() {
            slots.remove(path);
        }
        merged
    })
}

/// Forget every server slot for `path` (document closed).
pub fn clear(path: &Path) {
    SLOTS.with(|slots| {
        slots.borrow_mut().remove(path);
    });
}

/// Whitespace-folded, lowercased message text for comparisons.
fn fold_message(message: &str) -> String {
    message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Strict range overlap. Touching endpoints are NOT an overlap (a server
/// diagnostic ending exactly where a native one starts must not hide it),
/// except that a zero-width range on or inside the other range still counts.
fn ranges_overlap(a: &lsp_types::Range, b: &lsp_types::Range) -> bool {
    if a.start < b.end && b.start < a.end {
        return true;
    }
    let point_in = |p: lsp_types::Position, r: &lsp_types::Range| {
        r.start <= p && p <= r.end
    };
    (a.start == a.end && point_in(a.start, b))
        || (b.start == b.end && point_in(b.start, a))
}

/// Whether a native diagnostic yields to a server diagnostic: a real range
/// overlap, or the same line(s) with the same whitespace-folded message.
/// An unrelated server diagnostic that merely shares a line does not hide
/// the native one.
pub(crate) fn native_yields(
    server: &lsp_types::Range,
    server_message: &str,
    native: &lsp_types::Range,
    native_message: &str,
) -> bool {
    ranges_overlap(server, native)
        || (server.start.line <= native.end.line
            && native.start.line <= server.end.line
            && fold_message(server_message) == fold_message(native_message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{Position, Range};

    fn diag(line: u32, message: &str) -> Diagnostic {
        Diagnostic {
            range: Range::new(Position::new(line, 0), Position::new(line, 3)),
            message: message.into(),
            ..Default::default()
        }
    }
    #[test]
    fn clear_forgets_all_slots_for_a_path() {
        let p = Path::new("/t/e.php");
        publish(p, "a".into(), vec![diag(1, "x")]);
        clear(p);
        assert!(publish(p, "b".into(), vec![]).is_empty());
    }
    fn range(sl: u32, sc: u32, el: u32, ec: u32) -> Range {
        Range::new(Position::new(sl, sc), Position::new(el, ec))
    }
    #[test]
    fn native_yields_on_strict_overlap() {
        assert!(native_yields(&range(1, 2, 1, 10), "a", &range(1, 5, 1, 12), "b"));
        assert!(native_yields(&range(1, 5, 1, 12), "a", &range(1, 2, 1, 10), "b"));
    }
    #[test]
    fn touching_at_the_boundary_does_not_yield() {
        // A server diagnostic ending where the native one starts hides nothing.
        assert!(!native_yields(&range(1, 2, 1, 5), "a", &range(1, 5, 1, 9), "b"));
        assert!(!native_yields(&range(1, 5, 1, 9), "a", &range(1, 2, 1, 5), "b"));
    }
    #[test]
    fn zero_width_ranges_still_yield() {
        // A zero-width server range inside (or at the edge of) the native range.
        assert!(native_yields(&range(1, 5, 1, 5), "a", &range(1, 2, 1, 9), "b"));
        assert!(native_yields(&range(1, 5, 1, 5), "a", &range(1, 5, 1, 5), "b"));
        assert!(native_yields(&range(1, 2, 1, 9), "a", &range(1, 9, 1, 9), "b"));
    }
    #[test]
    fn same_line_same_folded_message_yields() {
        assert!(native_yields(
            &range(3, 0, 3, 1),
            "Undefined  VARIABLE  `$x`",
            &range(3, 10, 3, 12),
            "undefined variable `$x`"
        ));
    }
    #[test]
    fn same_line_different_message_does_not_yield() {
        assert!(!native_yields(
            &range(3, 0, 3, 1),
            "unused import",
            &range(3, 10, 3, 12),
            "undefined variable `$x`"
        ));
    }
    #[test]
    fn two_sources_both_show() {
        let p = Path::new("/t/a.php");
        publish(p, "phpantom".into(), vec![diag(1, "one")]);
        let merged = publish(p, "other".into(), vec![diag(5, "two")]);
        assert_eq!(merged.len(), 2);
        publish(p, "phpantom".into(), vec![]);
        publish(p, "other".into(), vec![]);
    }
    #[test]
    fn duplicates_collapse_across_sources_and_whitespace() {
        let p = Path::new("/t/b.php");
        publish(p, "a".into(), vec![diag(1, "Undefined  variable")]);
        let merged = publish(p, "b".into(), vec![diag(1, "undefined variable")]);
        assert_eq!(merged.len(), 1);
        publish(p, "a".into(), vec![]);
        publish(p, "b".into(), vec![]);
    }
    #[test]
    fn clearing_one_source_leaves_the_other() {
        let p = Path::new("/t/c.php");
        publish(p, "a".into(), vec![diag(1, "x")]);
        publish(p, "b".into(), vec![diag(2, "y")]);
        let merged = publish(p, "a".into(), vec![]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].message, "y");
        assert!(publish(p, "b".into(), vec![]).is_empty());
    }
    #[test]
    fn republish_replaces_only_that_sources_slot() {
        let p = Path::new("/t/d.php");
        publish(p, "a".into(), vec![diag(1, "old")]);
        publish(p, "b".into(), vec![diag(2, "keep")]);
        let merged = publish(p, "a".into(), vec![diag(3, "new")]);
        let messages: Vec<_> = merged.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(messages, vec!["keep", "new"]);
        publish(p, "a".into(), vec![]);
        publish(p, "b".into(), vec![]);
    }
}
