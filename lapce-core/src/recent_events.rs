//! Bounded structural event history. The typed API never accepts document text.
use std::{collections::VecDeque, fmt::Write, sync::{Mutex, OnceLock}, time::{SystemTime, UNIX_EPOCH}};
const CAPACITY: usize = 128;
#[derive(Clone, Copy, Debug)]
pub enum Event {
    AppCommand(&'static str),
    InternalCommand(&'static str),
    SyntaxRevision(u64),
}
#[derive(Clone, Copy)]
struct Entry { millis: u128, event: Event }
static EVENTS: OnceLock<Mutex<VecDeque<Entry>>> = OnceLock::new();
pub fn record(event: Event) {
    let Ok(mut events) = EVENTS.get_or_init(|| Mutex::new(VecDeque::with_capacity(CAPACITY))).try_lock() else { return; };
    let millis = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    if events.len() >= CAPACITY { events.pop_front(); }
    events.push_back(Entry { millis, event });
}
pub fn snapshot() -> String {
    let Ok(events) = EVENTS.get_or_init(|| Mutex::new(VecDeque::with_capacity(CAPACITY))).try_lock() else { return "Event history busy, omitted".into(); };
    let mut output = String::new();
    for entry in events.iter() { let _ = writeln!(output, "{} {:?}", entry.millis, entry.event); }
    output
}
#[cfg(test)]
mod tests {
    #[test]
    fn history_is_bounded_and_contains_structural_events() {
        for index in 0..200 { super::record(super::Event::SyntaxRevision(index)); }
        let report = super::snapshot();
        assert!(report.lines().count() <= 128);
        assert!(report.contains("SyntaxRevision(199)"));
        assert!(report.len() < 21000);
    }
}
