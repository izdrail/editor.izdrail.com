//! Low-cost UI heartbeat. No cross-thread unwind or signal-handler allocation.
use std::{
    path::Path,
    sync::{Arc, atomic::{AtomicBool, AtomicU64, Ordering}, mpsc::sync_channel},
    time::{Duration, Instant},
};
use floem::{ext_event::create_signal_from_channel, reactive::{create_effect, SignalGet}};

const STALL_MS: u64 = 2000;

/// Called once from the UI thread. The receiver is bounded, so a stalled UI
/// cannot accumulate pending ticks. Captures only after a missed heartbeat.
pub fn start() {
    let Some(directory) = lapce_core::directory::Directory::logs_directory() else { return; };
    let start = Instant::now();
    let ack = Arc::new(AtomicU64::new(elapsed_ms(start)));
    let first_ack = Arc::new(AtomicBool::new(false));
    let ui_tid = Arc::new(AtomicU64::new(0));
    let stalled = Arc::new(AtomicBool::new(false));
    let (tx, rx) = sync_channel::<()>(1);
    let tick = create_signal_from_channel(rx);
    let ui_ack = ack.clone();
    let ui_stalled = stalled.clone();
    let recovery_path = directory.join(format!("ui-stall-{}-recovered.log", std::process::id()));
    let ui_ready = first_ack.clone();
    let effect_tid = ui_tid.clone();
    // Explicit hosted QA only, never enabled by normal logging settings alone.
    let qa_block = std::env::var_os("LAPCE_DEBUG_UI_TRACE").is_some()
        && std::env::var("LAPCE_QA_UI_WATCHDOG_BLOCK").as_deref() == Ok("1");
    let blocked = std::cell::Cell::new(false);
    create_effect(move |_| {
        if tick.get().is_none() { return; }
        // This effect consumes a real UI-loop delivery, establishing both
        // thread identity and readiness, never guessing from startup thread.
        effect_tid.store(ui_thread_id(), Ordering::Relaxed);
        ui_ack.store(elapsed_ms(start), Ordering::Relaxed);
        ui_ready.store(true, Ordering::Release);
        if qa_block && !blocked.replace(true) {
            std::thread::sleep(Duration::from_secs(3));
            return;
        }
        if ui_stalled.swap(false, Ordering::Relaxed) {
            // This callback is on the UI thread AFTER the stall, not an unwind
            // of the original blocking frame. Label it honestly.
            let mut trace = backtrace::Backtrace::new_unresolved();
            let path = recovery_path.clone();
            std::thread::spawn(move || {
                trace.resolve();
                let report = format!("UI heartbeat recovered after a stall. Recovery callback only, NOT the blocking stack.\n{trace:?}\n");
                atomic_write(&path, &report);
            });
        }
    });
    let _ = std::thread::Builder::new().name("UIHeartbeat".into()).spawn(move || {
        // Retention cleanup runs off the UI thread.
        cleanup(&directory);
        let mut captured = false;
        // Process-lifetime diagnostic worker; never joined by the UI thread.
        loop {
            let _ = tx.try_send(());
            std::thread::sleep(Duration::from_millis(500));
            if !first_ack.load(Ordering::Acquire) { continue; }
            let delay = elapsed_ms(start).saturating_sub(ack.load(Ordering::Relaxed));
            if delay >= STALL_MS && !captured {
                stalled.store(true, Ordering::Relaxed);
                write_stall(&directory, Some(ui_tid.load(Ordering::Relaxed)), delay);
                captured = true;
            } else if delay < STALL_MS {
                captured = false;
            }
        }
    });
}
fn elapsed_ms(start: Instant) -> u64 { start.elapsed().as_millis().min(u64::MAX as u128) as u64 }
#[cfg(target_os = "linux")]
fn ui_thread_id() -> u64 {
    // gettid has no pointers or side effects beyond returning this thread ID.
    unsafe { libc::syscall(libc::SYS_gettid) as u64 }
}
#[cfg(not(target_os = "linux"))]
fn ui_thread_id() -> u64 { 0 }

fn write_stall(directory: &Path, tid: Option<u64>, delay: u64) {
    let thread_id = tid.unwrap_or(0);
    #[cfg(target_os = "linux")]
    use std::fmt::Write;
    let mut report = format!("UI heartbeat delayed {delay}ms (threshold {STALL_MS}ms).\npid={} ui_tid={thread_id}\nBuild={}\nThis reports a stall, not a cause. A suspended computer or debugger can also delay heartbeats.\n", std::process::id(), env!("CARGO_PKG_VERSION"));
    #[cfg(target_os = "linux")]
    if let Some(tid) = tid { for name in ["stack", "wchan", "status", "syscall"] {
        let path = std::path::PathBuf::from(format!("/proc/self/task/{tid}/{name}"));
        match std::fs::read_to_string(&path) {
            Ok(data) => { let _ = writeln!(report, "\nLinux UI thread {name}:\n{}", data.chars().take(16000).collect::<String>()); }
            Err(error) => { let _ = writeln!(report, "\nLinux UI thread {name} unavailable: {error}"); }
        }
    }
    }
    #[cfg(not(target_os = "linux"))]
    report.push_str("Native UI-thread stack capture is unavailable on this platform.\n");
    report.push_str("\nRecent structural events (no source text):\n");
    report.push_str(&lapce_core::recent_events::snapshot());
    report.push_str("\nNo unsafe cross-thread Rust unwind attempted. Linux stack is a kernel stack, not a userspace backtrace.\n");
    // Keep only the latest stall and latest recovery, never an unbounded log.
    atomic_write(&directory.join(format!("ui-stall-{}-latest.log", std::process::id())), &report);
}

fn cleanup(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else { return; };
    let mut logs: Vec<_> = entries.filter_map(Result::ok).filter_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        if !name.starts_with("ui-stall-") || !name.ends_with(".log") { return None; }
        let metadata = entry.metadata().ok()?;
        if !metadata.is_file() { return None; }
        Some((entry.path(), metadata.modified().ok()?))
    }).collect();
    logs.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    for (index, (path, modified)) in logs.into_iter().enumerate() {
        if index >= 10 || modified.elapsed().is_ok_and(|age| age > Duration::from_secs(7 * 86400)) {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn atomic_write(path: &Path, contents: &str) {
    let temporary = path.with_extension("tmp");
    if std::fs::write(&temporary, contents).is_ok() {
        let _ = std::fs::rename(temporary, path);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn retention_caps_only_own_logs() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..13 { std::fs::write(dir.path().join(format!("ui-stall-{index}-latest.log")), "test").unwrap(); }
        std::fs::write(dir.path().join("other.log"), "keep").unwrap();
        super::cleanup(dir.path());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 11);
        assert!(dir.path().join("other.log").exists());
    }
    #[test]
    fn stall_snapshot_is_bounded_and_explicit_about_stack_limits() {
        let dir = tempfile::tempdir().unwrap();
        // None deliberately avoids /proc access, which can be denied in CI.
        super::write_stall(dir.path(), None, 2100);
        let report = std::fs::read_to_string(dir.path().join(format!("ui-stall-{}-latest.log", std::process::id()))).unwrap();
        assert!(report.contains("delayed 2100ms"));
        assert!(report.contains("not a userspace backtrace"));
        assert!(report.len() < 100000);
    }
}
