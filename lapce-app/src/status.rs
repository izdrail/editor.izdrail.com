use std::{
    rc::Rc,
    sync::{Arc, atomic::AtomicU64},
};

use floem::{
    View, ViewId,
    event::{Event, EventListener, EventPropagation},
    reactive::{
        Memo, ReadSignal, RwSignal, SignalGet, SignalUpdate, SignalWith, create_memo,
    },
    style::{AlignItems, CursorStyle, Display},
    views::{Decorators, dyn_stack, label, stack, svg, TooltipExt},
};
use indexmap::IndexMap;
use lapce_core::mode::{Mode, VisualMode};
use lsp_types::{DiagnosticSeverity, ProgressToken};

use crate::{
    app::clickable_icon,
    command::LapceWorkbenchCommand,
    config::{LapceConfig, color::LapceColor, icon::LapceIcons},
    editor::EditorData,
    listener::Listener,
    palette::kind::PaletteKind,
    panel::{kind::PanelKind, position::PanelContainerPosition},
    source_control::SourceControlData,
    window_tab::{WindowTabData, WorkProgress},
};

pub fn status(
    window_tab_data: Rc<WindowTabData>,
    source_control: SourceControlData,
    workbench_command: Listener<LapceWorkbenchCommand>,
    status_height: RwSignal<f64>,
    _config: ReadSignal<Arc<LapceConfig>>,
) -> impl View {
    let config = window_tab_data.common.config;
    let diagnostics = window_tab_data.main_split.diagnostics;
    let editor = window_tab_data.main_split.active_editor;
    let panel = window_tab_data.panel.clone();
    let palette = window_tab_data.palette.clone();
    let palette_status = palette.status;
    let keyboard_focus = window_tab_data.common.keyboard_focus;
    let diagnostic_count = create_memo(move |_| {
        let mut errors = 0;
        let mut warnings = 0;
        for (_, diagnostics) in diagnostics.get().iter() {
            for diagnostic in diagnostics.diagnostics.get().iter() {
                if let Some(severity) = diagnostic.severity {
                    match severity {
                        DiagnosticSeverity::ERROR => errors += 1,
                        DiagnosticSeverity::WARNING => warnings += 1,
                        _ => (),
                    }
                }
            }
        }
        (errors, warnings)
    });
    let branch = source_control.branch;
    let file_diffs = source_control.file_diffs;
    let ahead = source_control.ahead;
    let behind = source_control.behind;
    let branch = move || {
        let mut text = branch.get();
        let (ahead, behind) = (ahead.get(), behind.get());
        if ahead > 0 {
            text.push_str(&format!(" ↑{ahead}"));
        }
        if behind > 0 {
            text.push_str(&format!(" ↓{behind}"));
        }
        if !file_diffs.with(|diffs| diffs.is_empty()) {
            text.push('*');
        }
        text
    };

    let progresses = window_tab_data.progresses;
    let inline = window_tab_data.common.inline_completion;
    let completion = window_tab_data.common.completion;
    let keypress = window_tab_data.common.keypress;
    let focus = window_tab_data.common.focus;
    let ghost_hint = move || {
        if focus.get() != crate::window_tab::Focus::Workbench {
            return String::new();
        }
        let Some(editor) = editor.get() else {
            return String::new();
        };
        let _ = editor.cursor().get();
        let on_screen = editor
            .doc()
            .inline_completion
            .with(|text| ghost_on_screen(text.as_deref()));
        let visible = on_screen
            && inline.with(|data| {
                data.status
                    == crate::inline_completion::InlineCompletionStatus::Active
                    && !data.items.is_empty()
                    && editor.doc().content.get().path() == Some(&data.path)
            });
        if !visible {
            return String::new();
        }
        let keys = keypress.get();
        let Some(accept) = keys.command_hint("inline_completion.select", &editor)
        else {
            return String::new();
        };
        let Some(cancel) = keys.command_hint("inline_completion.cancel", &editor)
        else {
            return String::new();
        };
        format!("Ghost: {accept} accept, {cancel} dismiss")
    };
    let wrap_tab = window_tab_data.clone();
    let mode = create_memo(move |_| window_tab_data.mode());

    stack((
        crate::title::reference_panel_tabs(wrap_tab.clone()),
        stack((
            label(move || match mode.get() {
                Mode::Normal => "Normal".to_string(),
                Mode::Insert => "Insert".to_string(),
                Mode::Visual(mode) => match mode {
                    VisualMode::Normal => "Visual".to_string(),
                    VisualMode::Linewise => "Visual Line".to_string(),
                    VisualMode::Blockwise => "Visual Block".to_string(),
                },
                Mode::Terminal => "Terminal".to_string(),
            })
            .style(move |s| {
                let config = config.get();
                let display = if config.core.modal {
                    Display::Flex
                } else {
                    Display::None
                };

                let (bg, fg) = match mode.get() {
                    Mode::Normal => (
                        LapceColor::STATUS_MODAL_NORMAL_BACKGROUND,
                        LapceColor::STATUS_MODAL_NORMAL_FOREGROUND,
                    ),
                    Mode::Insert => (
                        LapceColor::STATUS_MODAL_INSERT_BACKGROUND,
                        LapceColor::STATUS_MODAL_INSERT_FOREGROUND,
                    ),
                    Mode::Visual(_) => (
                        LapceColor::STATUS_MODAL_VISUAL_BACKGROUND,
                        LapceColor::STATUS_MODAL_VISUAL_FOREGROUND,
                    ),
                    Mode::Terminal => (
                        LapceColor::STATUS_MODAL_TERMINAL_BACKGROUND,
                        LapceColor::STATUS_MODAL_TERMINAL_FOREGROUND,
                    ),
                };

                let bg = config.color(bg);
                let fg = config.color(fg);

                s.display(display)
                    .padding_horiz(10.0)
                    .color(fg)
                    .background(bg)
                    .height_pct(100.0)
                    .align_items(Some(AlignItems::Center))
                    .selectable(false)
            }),
            palette_status_action(
                stack((
                    svg(move || config.get().ui_svg(LapceIcons::SCM)).style(
                        move |s| {
                            let config = config.get();
                            let icon_size = config.ui.icon_size() as f32;
                            s.size(icon_size, icon_size)
                                .color(config.color(LapceColor::LAPCE_ICON_ACTIVE))
                        },
                    ),
                    label(branch).style(move |s| {
                        s.margin_left(10.0)
                            .color(config.get().color(LapceColor::STATUS_FOREGROUND))
                            .selectable(false)
                    }),
                ))
                .style(move |s| {
                    s.display(if branch().is_empty() {
                        Display::None
                    } else {
                        Display::Flex
                    })
                    .height_pct(100.0)
                    .focus_visible(|s| {
                        s.background(
                            config.get().color(LapceColor::PANEL_CURRENT_BACKGROUND),
                        )
                    })
                    .padding_horiz(10.0)
                    .align_items(Some(AlignItems::Center))
                    .hover(|s| {
                        s.cursor(CursorStyle::Pointer).background(
                            config.get().color(LapceColor::PANEL_HOVERED_BACKGROUND),
                        )
                    })
                }),
                palette_status,
                keyboard_focus,
            )
            .on_click_stop(move |_| {
                workbench_command.send(LapceWorkbenchCommand::PaletteSCMReferences);
            }),
            {
                let panel = panel.clone();
                stack((
                    svg(move || config.get().ui_svg(LapceIcons::ERROR)).style(
                        move |s| {
                            let config = config.get();
                            let size = config.ui.icon_size() as f32;
                            s.size(size, size)
                                .color(config.color(LapceColor::LAPCE_ICON_ACTIVE))
                        },
                    ),
                    label(move || diagnostic_count.get().0.to_string()).style(
                        move |s| {
                            s.margin_left(5.0)
                                .color(
                                    config
                                        .get()
                                        .color(LapceColor::STATUS_FOREGROUND),
                                )
                                .selectable(false)
                        },
                    ),
                    svg(move || config.get().ui_svg(LapceIcons::WARNING)).style(
                        move |s| {
                            let config = config.get();
                            let size = config.ui.icon_size() as f32;
                            s.size(size, size)
                                .margin_left(5.0)
                                .color(config.color(LapceColor::LAPCE_ICON_ACTIVE))
                        },
                    ),
                    label(move || diagnostic_count.get().1.to_string()).style(
                        move |s| {
                            s.margin_left(5.0)
                                .color(
                                    config
                                        .get()
                                        .color(LapceColor::STATUS_FOREGROUND),
                                )
                                .selectable(false)
                        },
                    ),
                ))
                .keyboard_navigable()
                .on_event(EventListener::KeyDown, |event| {
                    if let Event::KeyDown(key) = event {
                        if matches!(
                            key.key.logical_key,
                            floem::keyboard::Key::Named(
                                floem::keyboard::NamedKey::Enter
                                    | floem::keyboard::NamedKey::Space
                            )
                        ) {
                            return EventPropagation::Stop;
                        }
                    }
                    EventPropagation::Continue
                })
                .on_click_stop(move |_| {
                    panel.show_panel(&PanelKind::Problem);
                })
                .style(move |s| {
                    s.height_pct(100.0)
                        .focus_visible(|s| {
                            s.background(
                                config
                                    .get()
                                    .color(LapceColor::PANEL_CURRENT_BACKGROUND),
                            )
                        })
                        .padding_horiz(10.0)
                        .items_center()
                        .hover(|s| {
                            s.cursor(CursorStyle::Pointer).background(
                                config
                                    .get()
                                    .color(LapceColor::PANEL_HOVERED_BACKGROUND),
                            )
                        })
                })
            },
            label(move || {
                let Some(editor) = editor.get() else {
                    return String::new();
                };
                let offset = editor.cursor().get().offset();
                let doc = editor.doc_signal().get();
                doc.diagnostics.diagnostics_span.with(|spans| {
                    crate::main_split::diagnostic_message_at(spans, offset)
                        .unwrap_or_default()
                })
            })
            .style(move |s| {
                s.max_width(320.0)
                    .min_width(0.0)
                    .text_ellipsis()
                    .padding_horiz(6.0)
                    .color(config.get().color(LapceColor::STATUS_FOREGROUND))
                    .selectable(false)
            }),
            label(move || {
                let ai = config.get().effective_ai_autocomplete();
                if ai.enabled
                    && ["ollama", "openai"].contains(&ai.backend.as_str())
                    && crate::chat::fallback_target(&ai.endpoint).is_some()
                {
                    inline.with(|data| data.provider_notice.clone())
                } else {
                    String::new()
                }
            })
            .style(move |s| {
                s.max_width(280.0)
                    .min_width(0.0)
                    .text_ellipsis()
                    .padding_horiz(6.0)
                    .color(config.get().color(LapceColor::STATUS_FOREGROUND))
            }),
            label(move || {
                let Some(active) = editor.get() else {
                    return String::new();
                };
                let Some(binding) = active.doc().projection.get() else {
                    return String::new();
                };
                binding.notice.get()
            })
            .style(move |s| {
                s.max_width(480.0)
                    .min_width(0.0)
                    .text_ellipsis()
                    .padding_horiz(6.0)
                    .color(config.get().color(LapceColor::STATUS_FOREGROUND))
            }),
            label(move || {
                completion.with(|c| {
                    if c.status == crate::completion::CompletionStatus::Inactive {
                        return String::new();
                    }
                    c.native_state
                        .as_ref()
                        .map(|state| {
                            if state.starts_with("ready:") {
                                String::new()
                            } else {
                                format!("PHP index: {state}")
                            }
                        })
                        .unwrap_or_default()
                })
            })
            .style(move |s| {
                s.max_width(280.0)
                    .padding_horiz(5.0)
                    .color(config.get().color(LapceColor::STATUS_FOREGROUND))
            }),
            label(ghost_hint).style(move |s| {
                s.max_width(260.0)
                    .min_width(0.0)
                    .text_ellipsis()
                    .padding_horiz(6.0)
                    .color(config.get().color(LapceColor::STATUS_FOREGROUND))
            }),
            progress_view(config, progresses),
        ))
        .style(|s| {
            s.height_pct(100.0)
                .min_width(0.0)
                .flex_basis(0.0)
                .flex_grow(1.0f32)
                .items_center()
        }),
        stack((
            {
                let panel = panel.clone();
                let icon = {
                    let panel = panel.clone();
                    move || {
                        if panel
                            .is_container_shown(&PanelContainerPosition::Left, true)
                        {
                            LapceIcons::SIDEBAR_LEFT
                        } else {
                            LapceIcons::SIDEBAR_LEFT_OFF
                        }
                    }
                };
                clickable_icon(
                    icon,
                    move || {
                        panel.toggle_container_visual(&PanelContainerPosition::Left)
                    },
                    || false,
                    || false,
                    || "Toggle Left Panel",
                    config,
                )
            },
            {
                let panel = panel.clone();
                let icon = {
                    let panel = panel.clone();
                    move || {
                        if panel.is_container_shown(
                            &PanelContainerPosition::Bottom,
                            true,
                        ) {
                            LapceIcons::LAYOUT_PANEL
                        } else {
                            LapceIcons::LAYOUT_PANEL_OFF
                        }
                    }
                };
                clickable_icon(
                    icon,
                    move || {
                        panel
                            .toggle_container_visual(&PanelContainerPosition::Bottom)
                    },
                    || false,
                    || false,
                    || "Toggle Bottom Panel",
                    config,
                )
            },
            {
                let panel = panel.clone();
                let icon = {
                    let panel = panel.clone();
                    move || {
                        if panel
                            .is_container_shown(&PanelContainerPosition::Right, true)
                        {
                            LapceIcons::SIDEBAR_RIGHT
                        } else {
                            LapceIcons::SIDEBAR_RIGHT_OFF
                        }
                    }
                };
                clickable_icon(
                    icon,
                    move || {
                        panel.toggle_container_visual(&PanelContainerPosition::Right)
                    },
                    || false,
                    || false,
                    || "Toggle Right Panel",
                    config,
                )
            },
        ))
        .style(move |s| {
            s.height_pct(100.0)
                .items_center()
                .color(config.get().color(LapceColor::STATUS_FOREGROUND))
        }),
        stack({
            let palette_clone = palette.clone();
            let cursor_info = status_text(
                config,
                editor,
                palette_status,
                keyboard_focus,
                move || {
                    if let Some(editor) = editor.get() {
                        let mut status = String::new();
                        let cursor = editor.cursor().get();
                        if let Some((line, column, character)) = editor
                            .doc_signal()
                            .get()
                            .buffer
                            .with(|buffer| cursor.get_line_col_char(buffer))
                        {
                            status = format!(
                                "Ln {}, Col {}, Char {}",
                                line + 1,
                                column + 1,
                                character,
                            );
                        }
                        if let Some(selection) = cursor.get_selection() {
                            let selection_range = selection.0.abs_diff(selection.1);

                            if selection.0 != selection.1 {
                                status =
                                    format!("{status} ({selection_range} selected)");
                            }
                        }
                        let selection_count = cursor.get_selection_count();
                        if selection_count > 1 {
                            status =
                                format!("{status} {selection_count} selections");
                        }
                        return status;
                    }
                    String::new()
                },
            )
            .on_click_stop(move |_| {
                palette_clone.run(PaletteKind::Line);
            });
            let palette_clone = palette.clone();
            let line_ending_info = status_text(
                config,
                editor,
                palette_status,
                keyboard_focus,
                move || {
                    if let Some(editor) = editor.get() {
                        let doc = editor.doc_signal().get();
                        doc.buffer.with(|b| b.line_ending()).as_str()
                    } else {
                        ""
                    }
                },
            )
            .on_click_stop(move |_| {
                palette_clone.run(PaletteKind::LineEnding);
            })
            .style(move |s| {
                s.border_left(1.0)
                    .border_color(config.get().color(LapceColor::LAPCE_BORDER))
            });
            let palette_clone = palette.clone();
            let language_info = status_text(
                config,
                editor,
                palette_status,
                keyboard_focus,
                move || {
                    if let Some(editor) = editor.get() {
                        let doc = editor.doc_signal().get();
                        doc.syntax().with(|s| s.language.name())
                    } else {
                        "unknown"
                    }
                },
            )
            .on_click_stop(move |_| {
                palette_clone.run(PaletteKind::Language);
            })
            .style(move |s| {
                s.border_left(1.0)
                    .border_color(config.get().color(LapceColor::LAPCE_BORDER))
            });
            let wrap_info = status_text(
                config, editor, palette_status, keyboard_focus,
                move || if config.get().editor.wrap_style == crate::config::editor::WrapStyle::None {
                    "Wrap: Off"
                } else { "Wrap: On" },
            ).on_click_stop(move |_| {
                let next = config.get_untracked().editor.wrap_style.toggled();
                if LapceConfig::update_file("editor", "wrap-style", toml_edit::Value::from(next.as_str())).is_none() {
                    tracing::error!("Could not persist editor wrap toggle");
                    wrap_tab.show_alert("Wrap setting not saved".into(), "Could not write settings.toml. The global code-wrap setting was not changed.".into(), Vec::new());
                }
            }).style(move |s| {
                let code = editor.get().is_some_and(|editor| editor.kind.with(|kind| kind.is_normal()) && {
                    let doc = editor.doc_signal().get();
                    doc.content.with(|content| crate::editor::view::code_wrap_applies(content, doc.syntax().get().language))
                });
                s.border_left(1.0).border_color(config.get().color(LapceColor::LAPCE_BORDER))
                    .apply_if(!code, |s| s.hide())
            }).tooltip(|| "Toggle wrapping for all code editors (saved globally)");
            (cursor_info, wrap_info, line_ending_info, language_info)
        })
        .style(|s| {
            s.height_pct(100.0)
                .flex_basis(0.0)
                .flex_grow(1.0f32)
                .justify_end()
        }),
    ))
    .on_resize(move |rect| {
        let height = rect.height();
        if height != status_height.get_untracked() {
            status_height.set(height);
        }
    })
    .style(move |s| {
        let config = config.get();
        s.border_top(1.0)
            .border_color(config.color(LapceColor::LAPCE_BORDER))
            .background(config.color(LapceColor::STATUS_BACKGROUND))
            .apply_if(!config.ui.show_status_bar, |s| s.hide())
            .flex_basis(config.ui.status_height() as f32)
            .flex_grow(0.0f32)
            .flex_shrink(0.0f32)
            .items_center()
    })
    .debug_name("Status/Bottom Bar")
}

fn progress_view(
    config: ReadSignal<Arc<LapceConfig>>,
    progresses: RwSignal<IndexMap<ProgressToken, WorkProgress>>,
) -> impl View {
    let id = AtomicU64::new(0);
    dyn_stack(
        move || progresses.get(),
        move |_| id.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        move |(_, p)| {
            let progress = match p.message {
                Some(message) if !message.is_empty() => {
                    format!("{}: {}", p.title, message)
                }
                _ => p.title,
            };
            label(move || progress.clone()).style(move |s| {
                s.height_pct(100.0)
                    .min_width(0.0)
                    .margin_left(10.0)
                    .text_ellipsis()
                    .selectable(false)
                    .items_center()
                    .color(config.get().color(LapceColor::STATUS_FOREGROUND))
            })
        },
    )
    .style(move |s| s.flex_row().height_pct(100.0).min_width(0.0))
}

fn palette_status_action(
    view: impl View + 'static,
    palette_status: RwSignal<crate::palette::PaletteStatus>,
    keyboard_focus: RwSignal<Option<ViewId>>,
) -> impl View {
    let id = view.id();
    let return_focus = floem::reactive::create_rw_signal(false);
    floem::reactive::create_effect(move |previous| {
        let active = palette_status.get() != crate::palette::PaletteStatus::Inactive;
        if active && keyboard_focus.get_untracked() == Some(id) {
            return_focus.set(true);
        }
        if !active && previous == Some(true) && return_focus.get_untracked() {
            return_focus.set(false);
            // The root key handler requests workbench focus after Escape.
            // Restore after that dispatch, rather than racing its queued focus.
            floem::action::exec_after(
                std::time::Duration::from_millis(1),
                move |_| {
                    if palette_status.get_untracked()
                        == crate::palette::PaletteStatus::Inactive
                    {
                        id.request_focus();
                    }
                },
            );
        }
        active
    });
    view.keyboard_navigable()
        .on_event_cont(EventListener::PointerDown, move |_| return_focus.set(true))
        .on_event_stop(EventListener::FocusGained, move |_| {
            keyboard_focus.set(Some(id))
        })
        .on_event_stop(EventListener::FocusLost, move |_| {
            if keyboard_focus.get_untracked() == Some(id) {
                keyboard_focus.set(None);
            }
        })
        .on_event(EventListener::KeyDown, |event| {
            if let Event::KeyDown(key) = event {
                if matches!(
                    key.key.logical_key,
                    floem::keyboard::Key::Named(
                        floem::keyboard::NamedKey::Enter
                            | floem::keyboard::NamedKey::Space
                    )
                ) {
                    return EventPropagation::Stop;
                }
            }
            EventPropagation::Continue
        })
}

fn status_text<S: std::fmt::Display + 'static>(
    config: ReadSignal<Arc<LapceConfig>>,
    editor: Memo<Option<EditorData>>,
    palette_status: RwSignal<crate::palette::PaletteStatus>,
    keyboard_focus: RwSignal<Option<ViewId>>,
    text: impl Fn() -> S + 'static,
) -> impl View {
    palette_status_action(label(text), palette_status, keyboard_focus).style(
        move |s| {
            let config = config.get();
            let display = if editor
                .get()
                .map(|editor| {
                    editor.doc_signal().get().content.with(|c| {
                        use crate::doc::DocContent;
                        matches!(
                            c,
                            DocContent::File { .. } | DocContent::Scratch { .. }
                        )
                    })
                })
                .unwrap_or(false)
            {
                Display::Flex
            } else {
                Display::None
            };

            s.display(display)
                .focus_visible(|s| {
                    s.background(config.color(LapceColor::PANEL_CURRENT_BACKGROUND))
                })
                .height_full()
                .padding_horiz(10.0)
                .items_center()
                .color(config.color(LapceColor::STATUS_FOREGROUND))
                .hover(|s| {
                    s.cursor(CursorStyle::Pointer).background(
                        config.color(LapceColor::PANEL_HOVERED_BACKGROUND),
                    )
                })
                .selectable(false)
        },
    )
}

/// The hint may only name keys while ghost text is actually drawn. The
/// inline-completion session can stay Active after typing or a cursor move
/// hides its text.
fn ghost_on_screen(drawn: Option<&str>) -> bool {
    drawn.is_some_and(|text| !text.is_empty())
}

#[cfg(test)]
mod ghost_hint_tests {
    #[test]
    fn hint_needs_drawn_ghost_text() {
        assert!(super::ghost_on_screen(Some("foo()")));
        assert!(!super::ghost_on_screen(Some("")));
        assert!(!super::ghost_on_screen(None));
    }
}
