//! Settings > Languages: PHP language intelligence (PHPantom). The panel only
//! talks to the proxy's provider control; the global language-servers.toml
//! stays the single source of truth for the enable flag.
use std::{cell::Cell, rc::Rc, time::Duration};

use floem::{
    View,
    action::exec_after,
    ext_event::create_ext_action,
    reactive::{RwSignal, SignalGet, SignalUpdate, create_rw_signal},
    views::{Decorators, label, stack},
};
use lapce_rpc::{
    RpcError,
    proxy::{LspProviderStatus, ProxyResponse},
};

use crate::{
    settings::{ai_button_style, checkbox},
    window_tab::CommonData,
};

const PROVIDER: &str = "phpantom";
/// After an enable or restart the server starts lazily, so status is polled
/// once a second for a few seconds instead of trusting the first answer.
const SETTLE_POLLS: u32 = 8;

pub(crate) fn status_label(status: &LspProviderStatus) -> String {
    let base = match status.state.as_str() {
        "running" => "Running".to_string(),
        "stopped" => {
            "Enabled, starts when you open a PHP file in a folder".to_string()
        }
        "disabled" => "Disabled".to_string(),
        "failed" => "Failed to start".to_string(),
        "missing" => "Not installed".to_string(),
        other => other.to_string(),
    };
    match &status.last_error {
        Some(error)
            if !error.is_empty()
                && status.state != "running"
                && status.state != "disabled" =>
        {
            format!("{base}: {error}")
        }
        _ => base,
    }
}

/// What PHP gets while PHPantom is off. None while it is enabled.
pub(crate) fn takeover_label(status: &LspProviderStatus) -> Option<String> {
    if status.enabled {
        return None;
    }
    Some(match status.active_provider.as_deref() {
        Some(other) if other != status.name => {
            format!("PHP is served by {other} while PHPantom is off.")
        }
        _ => "No PHP language server is enabled. Language server features (such as go to definition and server diagnostics) are off. The editor's built-in PHP support still works. Turn PHPantom on to restore the server features.".to_string(),
    })
}

pub(crate) fn features_label(status: &LspProviderStatus) -> String {
    if status.features.is_empty() {
        "Features: none active".to_string()
    } else {
        format!("Features: {}", status.features.join(", "))
    }
}

/// The 45s watchdog fires only when its request is still the newest (a later
/// request, or the panel's cleanup, bumps the sequence) and the panel is
/// still busy. `busy` is None once the panel's signals are disposed with it,
/// so a late timer on a filtered-away panel is a no-op instead of a panic.
fn watchdog_due(armed: u64, current: u64, busy: Option<bool>) -> bool {
    current == armed && busy == Some(true)
}

fn request(
    common: Rc<CommonData>,
    action: &'static str,
    status: RwSignal<Option<LspProviderStatus>>,
    note: RwSignal<String>,
    busy: RwSignal<bool>,
    polls: u32,
    seq: Rc<Cell<u64>>,
) {
    let scope = common.scope;
    let proxy = common.proxy.clone();
    // Watchdog: if the manager never answers, the panel must not stay busy
    // forever. A newer request disarms this timer by bumping the sequence.
    seq.set(seq.get() + 1);
    let armed = seq.get();
    let watchdog_seq = seq.clone();
    let send = create_ext_action(
        scope,
        move |result: Result<ProxyResponse, RpcError>| {
            // A reply can land after the panel was disposed (settings search
            // can filter it away): ignore it. Signal writes would already be
            // harmless no-ops, but a settling reply must not re-arm the poll
            // chain for a dead panel.
            if busy.try_get_untracked().is_none() {
                return;
            }
            match result {
            Ok(ProxyResponse::LspProviderStatusResponse { status: next }) => {
                let settling = next.enabled && next.state == "stopped" && polls > 0;
                status.set(Some(next));
                note.set(String::new());
                if settling {
                    exec_after(Duration::from_millis(1000), move |_| {
                        // Stop polling when the panel is gone: its signals
                        // are disposed with it and read as None.
                        if busy.try_get_untracked().is_none() {
                            return;
                        }
                        request(
                            common.clone(),
                            "status",
                            status,
                            note,
                            busy,
                            polls - 1,
                            seq.clone(),
                        );
                    });
                } else {
                    busy.set(false);
                }
            }
            Ok(_) => {
                note.set("Unexpected reply from the language server manager.".into());
                busy.set(false);
            }
            Err(error) => {
                note.set(format!("Language server request failed: {}", error.message));
                busy.set(false);
            }
            }
        },
    );
    exec_after(Duration::from_secs(45), move |_| {
        // The panel may be disposed while this timer is armed: cleanup bumps
        // the sequence, and a disposed busy signal reads as None. Both make
        // this a no-op; neither panics.
        if watchdog_due(armed, watchdog_seq.get(), busy.try_get_untracked()) {
            busy.set(false);
            note.set(
                "No answer from the language server manager; it may still be installing PHPantom. Try again."
                    .into(),
            );
        }
    });
    proxy.lsp_provider_control(action, PROVIDER, move |result| send(result));
}

pub fn php_settings_view(common: Rc<CommonData>) -> impl View {
    let config = common.config;
    let status = create_rw_signal(None::<LspProviderStatus>);
    let note = create_rw_signal(String::new());
    let busy = create_rw_signal(false);
    let seq = Rc::new(Cell::new(0u64));
    busy.set(true);
    request(common.clone(), "status", status, note, busy, 0, seq.clone());

    let toggle_common = common.clone();
    let restart_common = common.clone();
    let toggle_seq = seq.clone();
    let restart_seq = seq.clone();
    let cleanup_seq = seq.clone();
    let wrap = |s: floem::style::Style| {
        s.max_width_pct(100.0)
            .text_overflow(floem::style::TextOverflow::Wrap)
    };
    stack((
        label(|| "PHP Language Intelligence".to_string())
            .style(|s| s.font_bold()),
        stack((
            checkbox(
                move || status.get().is_some_and(|status| status.enabled),
                config,
            ),
            label(|| "Enable PHPantom language server".to_string()),
        ))
        .keyboard_navigable()
        .on_click_stop(move |_| {
            if busy.get_untracked() {
                return;
            }
            let Some(current) = status.get_untracked() else {
                return;
            };
            busy.set(true);
            request(
                toggle_common.clone(),
                if current.enabled { "disable" } else { "enable" },
                status,
                note,
                busy,
                SETTLE_POLLS,
                toggle_seq.clone(),
            );
        })
        .style(|s| s.items_center().gap(8.0)),
        label(move || match status.get() {
            Some(status) => format!("Status: {}", status_label(&status)),
            None => "Status: checking...".to_string(),
        })
        .style(wrap),
        label(|| "Provider: PHPantom".to_string()),
        label(move || {
            let version = status
                .get()
                .and_then(|status| status.version)
                .unwrap_or_else(|| "not started yet".to_string());
            format!("Version: {version}")
        }),
        label(move || {
            status
                .get()
                .map(|status| features_label(&status))
                .unwrap_or_default()
        })
        .style(wrap),
        label(move || {
            status
                .get()
                .and_then(|status| takeover_label(&status))
                .unwrap_or_default()
        })
        .style(wrap),
        label(|| "Restart PHPantom".to_string())
            .keyboard_navigable()
            .on_click_stop(move |_| {
                if busy.get_untracked()
                    || !status.get_untracked().is_some_and(|status| status.enabled)
                {
                    return;
                }
                busy.set(true);
                request(
                    restart_common.clone(),
                    "restart",
                    status,
                    note,
                    busy,
                    SETTLE_POLLS,
                    restart_seq.clone(),
                );
            })
            .style(move |s| ai_button_style(s, config)),
        label(move || note.get()).style(wrap),
        label(|| "Applies to every workspace and is saved in language-servers.toml. PHPantom is downloaded once from its official release and checked against a pinned SHA-256 before it runs. PHPantom can run PHPStan, PHPCS and formatters found in a project's vendor/bin, which executes project code, so open only projects you trust. A change made here reaches other open windows after they restart.".to_string())
            .style(wrap),
    ))
    .style(|s| s.flex_col().gap(10.0).padding_vert(12.0).width_pct(100.0))
    .on_cleanup(move || {
        // Disarm every watchdog this panel armed (settings search can filter
        // the panel away while a request is in flight): the timers compare
        // against the sequence and no-op once it has moved on.
        cleanup_seq.set(cleanup_seq.get() + 1);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: &str, enabled: bool) -> LspProviderStatus {
        LspProviderStatus {
            name: "phpantom".into(),
            enabled,
            state: state.into(),
            ..Default::default()
        }
    }

    #[test]
    fn status_labels_are_plain_and_include_errors_only_when_useful() {
        assert_eq!(status_label(&status("running", true)), "Running");
        assert_eq!(status_label(&status("disabled", false)), "Disabled");
        let mut failed = status("failed", true);
        failed.last_error = Some("download failed its SHA-256 check".into());
        assert_eq!(
            status_label(&failed),
            "Failed to start: download failed its SHA-256 check"
        );
        let mut running = status("running", true);
        running.last_error = Some("old error".into());
        assert_eq!(status_label(&running), "Running");
        assert!(status_label(&status("stopped", true)).contains("open a PHP file"));
        assert_eq!(status_label(&status("missing", true)), "Not installed");
    }

    #[test]
    fn disabled_state_explains_who_serves_php() {
        assert_eq!(takeover_label(&status("running", true)), None);
        let mut off = status("disabled", false);
        off.active_provider = Some("intelephense".into());
        assert_eq!(
            takeover_label(&off).unwrap(),
            "PHP is served by intelephense while PHPantom is off."
        );
        off.active_provider = None;
        assert!(takeover_label(&off).unwrap().contains("No PHP language server"));
    }

    #[test]
    fn watchdog_fires_only_for_the_newest_request_on_a_live_busy_panel() {
        assert!(watchdog_due(5, 5, Some(true)));
        // A later request bumped the sequence.
        assert!(!watchdog_due(5, 6, Some(true)));
        // Panel cleanup bumps the sequence the same way.
        assert!(!watchdog_due(5, 7, Some(true)));
        // Panel idle: nothing to unstick.
        assert!(!watchdog_due(5, 5, Some(false)));
        // Panel disposed with its signals: no-op, never a panic.
        assert!(!watchdog_due(5, 5, None));
    }

    #[test]
    fn disposed_panel_signals_read_as_none_and_writes_noop() {
        let parent = floem::reactive::Scope::new();
        let child = parent.create_child();
        let busy = child.create_rw_signal(true);
        let note = child.create_rw_signal(String::new());
        child.dispose();
        assert_eq!(busy.try_get_untracked(), None);
        // Writes on disposed signals are no-ops (floem reactive write.rs:
        // set/update go through `if let Some(signal) = id.signal()`), so the
        // reply callback never panics after the panel is gone.
        busy.set(false);
        note.set("late reply".to_string());
    }

    #[test]
    fn features_label_lists_only_reported_features() {
        assert_eq!(features_label(&status("stopped", true)), "Features: none active");
        let mut running = status("running", true);
        running.features = vec!["Code completion".into(), "Diagnostics".into()];
        assert_eq!(
            features_label(&running),
            "Features: Code completion, Diagnostics"
        );
    }
}
