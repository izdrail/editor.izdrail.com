use std::{rc::Rc, sync::Arc};

use chrono::{DateTime, Local};
use floem::{
    View,
    event::EventListener,
    kurbo::Point,
    reactive::{
        ReadSignal, RwSignal, SignalGet, SignalUpdate, SignalWith, create_rw_signal,
    },
    style::{CursorStyle, FlexWrap, TextOverflow},
    views::{
        Decorators, button, dyn_stack, h_stack, label, scroll, text_input, v_stack,
    },
};

use super::kind::PanelKind;
use crate::{
    agent_planning::{Draft, Entry, Kind, PlanningStore, Status, matches_entry},
    config::{LapceConfig, color::LapceColor},
    window_tab::{Focus, WindowTabData},
};

const PAGE_SIZE: usize = 20;
type Config = ReadSignal<Arc<LapceConfig>>;

fn action(
    caption: impl Fn() -> String + 'static,
    selected: impl Fn() -> bool + 'static,
    config: Config,
    run: impl FnMut() + 'static,
) -> impl View {
    button(
        label(caption)
            .style(|s| s.min_width(0.0).text_overflow(TextOverflow::Ellipsis)),
    )
    .action(run)
    .style(move |s| {
        let cfg = config.get();
        let border = cfg.color(LapceColor::LAPCE_BORDER);
        let accent = cfg.color(LapceColor::EDITOR_FOCUS);
        s.padding_horiz(8.0)
            .padding_vert(4.0)
            .border(1.0)
            .border_radius(5.0)
            .border_color(if selected() { accent } else { border })
            .cursor(CursorStyle::Pointer)
            .color(cfg.color(LapceColor::PANEL_FOREGROUND))
            .background(cfg.color(LapceColor::PANEL_BACKGROUND))
            .apply_if(selected(), |s| {
                s.background(cfg.color(LapceColor::PANEL_CURRENT_BACKGROUND))
            })
            .hover(|s| s.background(cfg.color(LapceColor::PANEL_HOVERED_BACKGROUND)))
            .active(|s| {
                s.background(cfg.color(LapceColor::PANEL_HOVERED_ACTIVE_BACKGROUND))
            })
            .focus(|s| {
                s.background(cfg.color(LapceColor::PANEL_CURRENT_BACKGROUND))
                    .hover(|s| {
                        s.background(cfg.color(LapceColor::PANEL_HOVERED_BACKGROUND))
                    })
            })
            .focus_visible(|s| s.border_color(accent))
            .disabled(|s| {
                s.cursor(CursorStyle::Default)
                    .background(cfg.color(LapceColor::PANEL_BACKGROUND))
                    .border_color(border)
                    .color(cfg.color(LapceColor::PANEL_FOREGROUND_DIM))
            })
    })
}

fn input(
    value: RwSignal<String>,
    placeholder: &'static str,
    config: Config,
) -> impl View {
    text_input(value).placeholder(placeholder).style(move |s| {
        let cfg = config.get();
        s.width_full()
            .min_width(0.0)
            .padding_horiz(8.0)
            .padding_vert(5.0)
            .border(1.0)
            .border_radius(5.0)
            .color(cfg.color(LapceColor::EDITOR_FOREGROUND))
            .background(cfg.color(LapceColor::EDITOR_BACKGROUND))
            .border_color(cfg.color(LapceColor::LAPCE_BORDER))
            .focus_visible(|s| s.border_color(cfg.color(LapceColor::EDITOR_FOCUS)))
    })
}

fn wrap_row(s: floem::style::Style) -> floem::style::Style {
    s.items_center()
        .min_width(0.0)
        .gap(6.0)
        .flex_wrap(FlexWrap::Wrap)
}

#[derive(Clone, Copy)]
struct Filters {
    search: RwSignal<String>,
    kind: RwSignal<Option<Kind>>,
    status: RwSignal<Option<Status>>,
    task: RwSignal<Option<String>>,
    newest: RwSignal<bool>,
    page: RwSignal<usize>,
}

impl Filters {
    fn visible(self, entries: RwSignal<Vec<Entry>>) -> Vec<Entry> {
        let query = self.search.get();
        let kind = self.kind.get();
        let status = self.status.get();
        let task = self.task.get();
        entries.with(|entries| {
            entries
                .iter()
                .filter(|entry| {
                    status.is_none_or(|status| status == entry.status)
                        && matches_entry(entry, &query, kind, task.as_deref())
                })
                .cloned()
                .collect()
        })
    }

    fn count(self, entries: RwSignal<Vec<Entry>>) -> usize {
        let query = self.search.get();
        let kind = self.kind.get();
        let status = self.status.get();
        let task = self.task.get();
        entries.with(|entries| {
            entries
                .iter()
                .filter(|entry| {
                    status.is_none_or(|status| status == entry.status)
                        && matches_entry(entry, &query, kind, task.as_deref())
                })
                .count()
        })
    }

    fn page_index(self, count: usize) -> usize {
        self.page.get().min(count.saturating_sub(1) / PAGE_SIZE)
    }
}

#[derive(Clone)]
struct Feed {
    store: Option<Rc<PlanningStore>>,
    entries: RwSignal<Vec<Entry>>,
    message: RwSignal<String>,
    error: RwSignal<bool>,
}

impl Feed {
    fn load(&self) {
        let Some(store) = &self.store else { return };
        let note = store.load();
        self.accept(note, "Planning feed refreshed.");
    }

    fn accept(
        &self,
        result: anyhow::Result<Vec<Entry>>,
        success: &'static str,
    ) -> bool {
        match result {
            Ok(entries) => {
                self.entries.set(entries);
                self.error.set(false);
                self.message.set(success.into());
                true
            }
            Err(error) => {
                self.error.set(true);
                self.message.set(error.to_string());
                false
            }
        }
    }
}

#[derive(Clone, Copy)]
struct EditForm {
    open: RwSignal<bool>,
    kind: RwSignal<Kind>,
    status: RwSignal<Status>,
    task: RwSignal<String>,
    title: RwSignal<String>,
    details: RwSignal<String>,
    expected: RwSignal<Option<Entry>>,
    scroll_request: RwSignal<usize>,
}

impl EditForm {
    fn load(self, entry: Entry) {
        if self.open.get_untracked() {
            return;
        }
        self.kind.set(entry.kind);
        self.status.set(entry.status);
        self.task.set(entry.task.clone());
        self.title.set(entry.title.clone());
        self.details.set(entry.body.clone());
        self.expected.set(Some(entry));
        self.open.set(true);
        self.scroll_request
            .update(|epoch| *epoch = epoch.wrapping_add(1));
    }

    fn end_edit(self) {
        self.expected.set(None);
        self.title.set(String::new());
        self.details.set(String::new());
        self.open.set(false);
    }
}

fn entry_view(
    entry: Entry,
    feed: Feed,
    filters: Filters,
    form: EditForm,
    config: Config,
) -> impl View {
    let snapshot = entry.clone();
    let open = create_rw_signal(false);
    let selected_task = entry.task.clone();
    let button_task = entry.task.clone();
    let task_label = entry.task.clone();
    let title = entry.title;
    let body = entry.body;
    let id = entry.id;
    let status = entry.status;
    let kind = entry.kind;
    let when = DateTime::from_timestamp_millis(entry.created_at_unix_ms)
        .map(|time| {
            time.with_timezone(&Local)
                .format("%d %b %Y · %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "Date unavailable".into());
    v_stack((
        h_stack((
            label(move || format!("{}  #{id}", kind.label())).style(move |s| {
                let cfg = config.get();
                s.padding_horiz(6.0)
                    .padding_vert(2.0)
                    .border_radius(4.0)
                    .color(cfg.color(LapceColor::PANEL_CURRENT_FOREGROUND))
                    .background(cfg.color(LapceColor::PANEL_CURRENT_BACKGROUND))
            }),
            label(move || status.label().to_owned()).style(move |s| {
                let cfg = config.get();
                s.color(cfg.color(LapceColor::PANEL_FOREGROUND))
                    .padding_horiz(4.0)
                    .border_left(2.0)
                    .border_color(cfg.color(match status {
                        Status::Blocked => LapceColor::LAPCE_WARN,
                        Status::InProgress => LapceColor::EDITOR_LINK,
                        _ => LapceColor::LAPCE_BORDER,
                    }))
            }),
            label(move || when.clone()).style(move |s| {
                s.color(config.get().color(LapceColor::PANEL_FOREGROUND))
            }),
        ))
        .style(wrap_row),
        label(move || title.clone()).style(|s| {
            s.width_full()
                .min_width(0.0)
                .text_overflow(TextOverflow::Wrap)
        }),
        h_stack((
            action(
                move || format!("Task: {task_label}"),
                move || {
                    filters
                        .task
                        .with(|task| task.as_deref() == Some(selected_task.as_str()))
                },
                config,
                move || {
                    filters.task.set(Some(button_task.clone()));
                    filters.page.set(0);
                },
            )
            .style(|s| s.max_width_pct(100.0).min_width(0.0)),
            action(
                move || {
                    if open.get() {
                        "Hide details"
                    } else {
                        "Details"
                    }
                    .into()
                },
                move || open.get(),
                config,
                move || {
                    open.update(|value| *value = !*value);
                },
            ),
            action(
                || "Edit entry".into(),
                || false,
                config,
                move || form.load(snapshot.clone()),
            )
            .disabled(move || form.open.get()),
        ))
        .style(wrap_row),
        v_stack((
            label(move || {
                if body.is_empty() {
                    "No additional details.".into()
                } else {
                    body.clone()
                }
            })
            .style(|s| {
                s.width_full()
                    .min_width(0.0)
                    .text_overflow(TextOverflow::Wrap)
            }),
            floem::views::h_stack_from_iter(Status::ALL.into_iter().map(
                move |next| {
                    let feed = feed.clone();
                    action(
                        move || next.label().to_owned(),
                        move || status == next,
                        config,
                        move || {
                            if status != next {
                                if let Some(store) = &feed.store {
                                    feed.accept(
                                        store.set_status(id, status, next),
                                        "Planning status saved.",
                                    );
                                }
                            }
                        },
                    )
                },
            ))
            .style(wrap_row),
        ))
        .style(move |s| {
            s.width_full()
                .min_width(0.0)
                .gap(7.0)
                .apply_if(!open.get(), |s| s.hide())
        }),
    ))
    .style(move |s| {
        let cfg = config.get();
        s.width_full()
            .min_width(0.0)
            .flex_shrink(0.0_f32)
            .gap(6.0)
            .padding(9.0)
            .border_left(2.0)
            .border_bottom(1.0)
            .border_color(cfg.color(LapceColor::LAPCE_BORDER))
    })
}

pub fn agent_planning_panel(tab: Rc<WindowTabData>) -> impl View {
    let config = tab.common.config;
    let focus = tab.common.focus;
    let store = tab.agent_planning.clone();
    let available = store.is_some();
    let (initial, problem) = match store.as_ref().map(|store| store.load()) {
        Some(Ok(entries)) => (entries, None),
        Some(Err(error)) => (Vec::new(), Some(error.to_string())),
        None => (Vec::new(), None),
    };
    let feed = Feed {
        store,
        entries: create_rw_signal(initial),
        error: create_rw_signal(problem.is_some()),
        message: create_rw_signal(problem.unwrap_or_default()),
    };
    let entries = feed.entries;
    let message = feed.message;
    let error = feed.error;
    let filters = Filters {
        search: create_rw_signal(String::new()),
        kind: create_rw_signal(None),
        status: create_rw_signal(None),
        task: create_rw_signal(None),
        newest: create_rw_signal(true),
        page: create_rw_signal(0),
    };
    floem::reactive::create_effect(move |_| {
        filters.search.with(|_| ());
        filters.page.set(0);
    });
    let form_open = create_rw_signal(false);
    let form_kind = create_rw_signal(Kind::Goal);
    let form_status = create_rw_signal(Status::Planned);
    let form_task = create_rw_signal(String::new());
    let form_title = create_rw_signal(String::new());
    let form_details = create_rw_signal(String::new());
    let editing_entry = create_rw_signal(None::<Entry>);
    let scroll_request = create_rw_signal(0usize);
    let edit_form = EditForm {
        open: form_open,
        kind: form_kind,
        status: form_status,
        task: form_task,
        title: form_title,
        details: form_details,
        expected: editing_entry,
        scroll_request,
    };
    let refresh = feed.clone();
    let submit = feed.clone();

    let heading = h_stack((
        v_stack((
            label(|| "Agent Planning").style(move |s| {
                s.font_size(config.get().ui.font_size() as f32 + 2.0)
            }),
            label(|| "Workspace only · notes never start an agent run").style(
                move |s| {
                    s.text_overflow(TextOverflow::Wrap)
                        .color(config.get().color(LapceColor::PANEL_FOREGROUND_DIM))
                },
            ),
        ))
        .style(|s| s.gap(3.0).min_width(0.0).flex_grow(1.0_f32)),
        action(
            || "Refresh".into(),
            || false,
            config,
            move || refresh.load(),
        )
        .disabled(move || !available),
        action(
            move || {
                if editing_entry.with(|entry| entry.is_some()) {
                    "Cancel edit"
                } else if form_open.get() {
                    "Close form"
                } else {
                    "+ New entry"
                }
                .into()
            },
            move || form_open.get(),
            config,
            move || {
                if editing_entry.with_untracked(|entry| entry.is_some()) {
                    edit_form.end_edit();
                    return;
                }
                if !form_open.get_untracked() && form_task.get_untracked().is_empty()
                {
                    if let Some(task) = filters.task.get_untracked() {
                        form_task.set(task);
                    }
                }
                form_open.update(|value| *value = !*value);
            },
        )
        .disabled(move || !available),
    ))
    .style(wrap_row);

    let form = v_stack((
        label(move || {
            editing_entry.with(|entry| {
                entry.as_ref().map_or_else(
                    || "Create a planning entry".into(),
                    |entry| format!("Edit entry #{}", entry.id),
                )
            })
        }),
        floem::views::h_stack_from_iter(Kind::ALL.into_iter().map(|kind| {
            action(
                move || kind.label().into(),
                move || form_kind.get() == kind,
                config,
                move || form_kind.set(kind),
            )
        }))
        .style(wrap_row),
        floem::views::h_stack_from_iter(Status::ALL.into_iter().map(|status| {
            action(
                move || status.label().into(),
                move || form_status.get() == status,
                config,
                move || form_status.set(status),
            )
        }))
        .style(wrap_row),
        input(form_task, "Task name", config),
        input(form_title, "Entry title", config),
        input(form_details, "Details (optional)", config),
        action(
            move || {
                if editing_entry.with(|entry| entry.is_some()) {
                    "Save changes"
                } else {
                    "Save entry"
                }
                .into()
            },
            || true,
            config,
            move || {
                let Some(store) = &submit.store else { return };
                let task = form_task.get_untracked();
                let draft = Draft {
                    kind: form_kind.get_untracked(),
                    status: form_status.get_untracked(),
                    task: task.clone(),
                    title: form_title.get_untracked(),
                    body: form_details.get_untracked(),
                };
                let entry = editing_entry.get_untracked();
                let (result, response) = if let Some(entry) = &entry {
                    (store.update(entry, draft), "Planning entry updated.")
                } else {
                    (store.create(draft), "Planning entry saved.")
                };
                if submit.accept(result, response) {
                    edit_form.end_edit();
                    filters.task.set(Some(task.trim().into()));
                    filters.kind.set(None);
                    filters.status.set(None);
                    filters.search.set(String::new());
                    filters.newest.set(true);
                    filters.page.set(0);
                }
            },
        ),
    ))
    .style(move |s| {
        s.width_full()
            .min_width(0.0)
            .gap(7.0)
            .padding(9.0)
            .border(1.0)
            .border_radius(6.0)
            .border_color(config.get().color(LapceColor::LAPCE_BORDER))
            .apply_if(!form_open.get(), |s| s.hide())
    });

    let controls = v_stack((
        input(filters.search, "Search entries, task, or #ID", config),
        h_stack((
            action(
                || "All types".into(),
                move || filters.kind.get().is_none(),
                config,
                move || {
                    filters.kind.set(None);
                    filters.page.set(0);
                },
            ),
            floem::views::h_stack_from_iter(Kind::ALL.into_iter().map(|kind| {
                action(
                    move || kind.label().into(),
                    move || filters.kind.get() == Some(kind),
                    config,
                    move || {
                        filters.kind.set(Some(kind));
                        filters.page.set(0);
                    },
                )
            }))
            .style(wrap_row),
            action(
                move || {
                    if filters.newest.get() {
                        "Newest first"
                    } else {
                        "Oldest first"
                    }
                    .into()
                },
                || false,
                config,
                move || {
                    filters.newest.update(|value| *value = !*value);
                    filters.page.set(0);
                },
            ),
        ))
        .style(wrap_row),
        h_stack((
            action(
                || "All statuses".into(),
                move || filters.status.get().is_none(),
                config,
                move || {
                    filters.status.set(None);
                    filters.page.set(0);
                },
            ),
            floem::views::h_stack_from_iter(Status::ALL.into_iter().map(
                move |status| {
                    action(
                        move || status.label().into(),
                        move || filters.status.get() == Some(status),
                        config,
                        move || {
                            filters.status.set(Some(status));
                            filters.page.set(0);
                        },
                    )
                },
            ))
            .style(wrap_row),
        ))
        .style(wrap_row),
        h_stack((action(
            move || {
                filters.task.get().map_or_else(
                    || "All tasks".into(),
                    |task| format!("Clear task filter: {task}"),
                )
            },
            move || filters.task.get().is_some(),
            config,
            move || {
                filters.task.set(None);
                filters.page.set(0);
            },
        ),))
        .style(wrap_row),
    ))
    .style(|s| s.width_full().min_width(0.0).gap(7.0));

    let list = dyn_stack(
        move || {
            let mut visible = filters.visible(entries);
            if filters.newest.get() {
                visible.reverse();
            }
            let page = filters.page_index(visible.len());
            visible
                .into_iter()
                .skip(page * PAGE_SIZE)
                .take(PAGE_SIZE)
                .collect::<Vec<_>>()
        },
        |entry| (entry.id, entry.revision),
        move |entry| entry_view(entry, feed.clone(), filters, edit_form, config),
    )
    .style(|s| s.flex_col().width_full().min_width(0.0));

    let footer = h_stack((
        label(move || {
            let count = filters.count(entries);
            let page = filters.page_index(count);
            if count == 0 {
                "0 entries".into()
            } else {
                format!(
                    "{}–{} of {count}",
                    page * PAGE_SIZE + 1,
                    ((page + 1) * PAGE_SIZE).min(count)
                )
            }
        }),
        action(
            || "Previous".into(),
            || false,
            config,
            move || {
                filters.page.set(
                    filters.page_index(filters.count(entries)).saturating_sub(1),
                );
            },
        )
        .disabled(move || filters.page_index(filters.count(entries)) == 0),
        action(
            || "Next".into(),
            || false,
            config,
            move || {
                filters.page.update(|page| *page += 1);
            },
        )
        .disabled(move || {
            (filters.page_index(filters.count(entries)) + 1) * PAGE_SIZE
                >= filters.count(entries)
        }),
    ))
    .style(wrap_row);

    scroll(
        v_stack((
            heading,
            form,
            label(move || message.get()).style(move |s| {
                s.width_full()
                    .min_width(0.0)
                    .text_overflow(TextOverflow::Wrap)
                    .color(config.get().color(if error.get() {
                        LapceColor::LAPCE_ERROR
                    } else {
                        LapceColor::PANEL_FOREGROUND_DIM
                    }))
                    .apply_if(message.with(|text| text.is_empty()), |s| s.hide())
            }),
            controls,
            label(move || {
                if !available {
                    "Open a workspace to create planning entries."
                } else if error.get() && entries.with(|list| list.is_empty()) {
                    "The feed could not be loaded. Try Refresh."
                } else if entries.with(|list| list.is_empty()) {
                    "No entries yet. Create your first planning entry."
                } else {
                    "No entries match these filters."
                }
            })
            .style(move |s| {
                s.width_full()
                    .min_width(0.0)
                    .padding(10.0)
                    .text_overflow(TextOverflow::Wrap)
                    .apply_if(filters.count(entries) != 0, |s| s.hide())
            }),
            list,
            footer,
        ))
        .style(|s| {
            s.width_full()
                .min_width(0.0)
                .padding(10.0)
                .padding_right(23.0)
                .gap(10.0)
        }),
    )
    .scroll_to(move || (scroll_request.get() != 0).then_some(Point::ZERO))
    .on_event_cont(EventListener::PointerDown, move |_| {
        focus.set(Focus::Panel(PanelKind::AgentPlanning))
    })
    .style(|s| s.size_pct(100.0, 100.0).min_width(0.0))
    .debug_name("Agent Planning Panel")
}
