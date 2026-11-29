use lapce_core::directory::Directory;
use tracing::level_filters::LevelFilter;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{filter::Targets, reload::Handle};

use crate::tracing::*;

#[inline(always)]
pub(super) fn logging(configured_level: &str) -> (Handle<Targets>, Option<WorkerGuard>) {
    use tracing_subscriber::{filter, fmt, prelude::*, reload};

    let debug_mode = lapce_core::diagnostics::is_debug();
    {
        if let Some(dir) = Directory::logs_directory() {
            lapce_core::diagnostics::prune_logs(
                &dir,
                lapce_core::diagnostics::MAX_LOGS_TOTAL_BYTES,
            );
        }
    }

    let (log_file, guard) = match Directory::logs_directory()
        .and_then(|dir| {
            tracing_appender::rolling::Builder::new()
                .max_log_files(10)
                .rotation(tracing_appender::rolling::Rotation::DAILY)
                .filename_prefix("lapce")
                .filename_suffix("log")
                .build(dir)
                .ok()
        })
        .map(tracing_appender::non_blocking)
    {
        Some((log_file, guard)) => (Some(log_file), Some(guard)),
        None => (None, None),
    };

    let log_file_filter_targets = editor_targets(configured_level, debug_mode);
    let (log_file_filter, reload_handle) =
        reload::Subscriber::new(log_file_filter_targets);

    let console_filter_targets = std::env::var("LAPCE_LOG")
        .unwrap_or_default()
        .parse::<filter::Targets>()
        .unwrap_or_default();

    let registry = tracing_subscriber::registry();
    if let Some(log_file) = log_file {
        let file_layer = tracing_subscriber::fmt::subscriber()
            .with_ansi(false)
            .with_writer(log_file)
            .with_filter(log_file_filter);
        registry
            .with(file_layer)
            .with(
                fmt::Subscriber::default()
                    .with_line_number(true)
                    .with_target(true)
                    .with_thread_names(true)
                    .with_filter(console_filter_targets),
            )
            .init();
    } else {
        registry
            .with(fmt::Subscriber::default().with_filter(console_filter_targets))
            .init();
    };

    (reload_handle, guard)
}

pub(super) fn panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        lapce_core::diagnostics::record_panic("lapce", info);
        previous(info);
        let thread = std::thread::current();
        let thread = thread.name().unwrap_or("main");
        let backtrace = backtrace::Backtrace::new();

        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s
        } else {
            "<unknown>"
        };

        match info.location() {
            Some(loc) => {
                trace!(
                    target: "lapce_app::panic_hook",
                    TraceLevel::ERROR,
                    "thread {thread} panicked at {} | file://./{}:{}:{}\n{:?}",
                    payload,
                    loc.file(), loc.line(), loc.column(),
                    backtrace,
                );
            }
            None => {
                trace!(
                    target: "lapce_app::panic_hook",
                    TraceLevel::ERROR,
                    "thread {thread} panicked at {}\n{:?}",
                    payload,
                    backtrace,
                );
            }
        }

        #[cfg(windows)]
        error_modal("Error", &info.to_string());

        #[cfg(unix)]
        error_notification("Error", &info.to_string());
    }))
}

#[cfg(windows)]
pub(super) fn error_modal(title: &str, msg: &str) -> i32 {
    use std::{ffi::OsStr, iter::once, mem, os::windows::prelude::OsStrExt};

    use windows::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_SYSTEMMODAL, MessageBoxW,
    };

    let result: i32;

    let title = OsStr::new(title)
        .encode_wide()
        .chain(once(0u16))
        .collect::<Vec<u16>>();
    let msg = OsStr::new(msg)
        .encode_wide()
        .chain(once(0u16))
        .collect::<Vec<u16>>();
    unsafe {
        result = MessageBoxW(
            mem::zeroed(),
            msg.as_ptr(),
            title.as_ptr(),
            MB_ICONERROR | MB_SYSTEMMODAL,
        );
    }

    result
}

#[cfg(unix)]
pub fn error_notification(title: &str, msg: &str) {
    let res = std::process::Command::new("notify-send")
        .args([
            "-a",
            "dev.lapce.lapce",
            "-w",
            "-n",
            "dev.lapce.lapce",
            "-c",
            "error",
            title,
            msg,
        ])
        .spawn();
}


#[derive(Default)]
pub(super) struct StartupOptions {
    pub editor_log_level: String,
    pub editor_log_directory: String,
}
fn parse_startup_options(text: &str) -> StartupOptions {
    let value = toml::from_str::<toml::Value>(text).ok();
    let debug = value.as_ref().and_then(|v| v.get("debug"));
    StartupOptions {
        editor_log_level: debug.and_then(|v| v.get("editor-log-level")).and_then(|v| v.as_str())
            .filter(|v| matches!(*v, "error" | "warn" | "info" | "debug" | "trace")).unwrap_or("debug").into(),
        editor_log_directory: debug.and_then(|v| v.get("editor-log-directory")).and_then(|v| v.as_str()).unwrap_or_default().into(),
    }
}
pub(super) fn startup_options() -> StartupOptions {
    let text = Directory::config_directory()
        .and_then(|directory| std::fs::read_to_string(directory.join("settings.toml")).ok()).unwrap_or_default();
    parse_startup_options(&text)
}
pub(super) fn editor_targets(level: &str, debug_mode: bool) -> Targets {
    let level = if debug_mode { LevelFilter::TRACE } else { match level {
        "error" => LevelFilter::ERROR, "warn" => LevelFilter::WARN,
        "info" => LevelFilter::INFO, "trace" => LevelFilter::TRACE,
        _ => LevelFilter::DEBUG,
    }};
    Targets::new().with_target("lapce_app", level).with_target("lapce_proxy", level)
        .with_target("lapce_core", level).with_target("lapce_rpc", level)
        .with_default(if debug_mode { LevelFilter::DEBUG } else { LevelFilter::INFO })
}

#[cfg(test)]
mod editor_diagnostic_tests {
    #[test]
    fn startup_ignores_unrelated_invalid_debug_fields() {
        let options = super::parse_startup_options("[debug]\nxdebug-port = 'bad'\neditor-log-level = 'warn'\neditor-log-directory = '/tmp/editor-logs'\n");
        assert_eq!(options.editor_log_level, "warn");
        assert_eq!(options.editor_log_directory, "/tmp/editor-logs");
    }
    #[test]
    fn explicit_debug_keeps_trace_and_external_debug_on_reload() {
        let targets = super::editor_targets("error", true);
        let text = targets.to_string();
        assert!(text.contains("lapce_app=trace"), "{text}");
        assert_eq!(targets.default_level(), Some(tracing::level_filters::LevelFilter::DEBUG));
        assert_eq!(super::editor_targets("warn", false).default_level(), Some(tracing::level_filters::LevelFilter::INFO));
    }
}
