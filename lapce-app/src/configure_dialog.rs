//! Compact, staged workspace settings. The full preferences editor remains available.
use std::{collections::BTreeMap, rc::Rc, sync::Arc};

use floem::{
    IntoView, View,
    menu::{Menu, MenuItem},
    peniko::Color,
    reactive::{ReadSignal, RwSignal, SignalGet, SignalUpdate, SignalWith, create_rw_signal},
    style::CursorStyle,
    views::{Decorators, container, dyn_container, dyn_stack, empty, label, scroll, stack, svg, text_input},
};

use crate::{
    command::LapceWorkbenchCommand,
    config::{LapceConfig, color::LapceColor, icon::LapceIcons},
    panel::kind::PanelKind,
    window_tab::WindowTabData,
};

type Config = ReadSignal<Arc<LapceConfig>>;
type Key = (&'static str, &'static str);
type Draft = RwSignal<BTreeMap<Key, toml_edit::Value>>;
type FieldErrors = RwSignal<BTreeMap<Key, String>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Page { Appearance, Themes, Editing, OpenSave, Behavior, Plugins, Terminal }

const PAGES: [Page; 7] = [Page::Appearance, Page::Themes, Page::Editing, Page::OpenSave, Page::Behavior, Page::Plugins, Page::Terminal];

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance", Self::Themes => "Color Themes", Self::Editing => "Editing",
            Self::OpenSave => "Open/Save", Self::Behavior => "Behavior", Self::Plugins => "Plugins", Self::Terminal => "Terminal",
        }
    }
    fn title(self) -> &'static str {
        match self { Self::Editing => "Editing Options", Self::Terminal => "Terminal Settings", Self::Plugins => "Plugin Manager", _ => self.name() }
    }
    fn icon(self) -> &'static str {
        match self {
            Self::Appearance | Self::Behavior => LapceIcons::SETTINGS, Self::Themes => LapceIcons::SYMBOL_COLOR,
            Self::Editing => LapceIcons::KEYBOARD, Self::OpenSave => LapceIcons::FILE,
            Self::Plugins => LapceIcons::EXTENSIONS, Self::Terminal => LapceIcons::TERMINAL,
        }
    }
}

#[derive(Clone, Copy)]
struct Form { config: Config, draft: Draft, errors: FieldErrors, open: RwSignal<bool> }

impl Form {
    fn put(self, key: Key, value: toml_edit::Value) {
        self.draft.update(|draft| { draft.insert(key, value); });
    }

    fn check(self, title: &'static str, key: Key, start: bool) -> impl View {
        let value = move || self.draft.with(|d| d.get(&key).and_then(|v| v.as_bool()).unwrap_or(start));
        row(title, button(move || if value() { "☑".into() } else { "☐".into() }, self.config, move || {
            self.put(key, toml_edit::Value::from(!value()));
        }).style(|s| s.width(21.0).padding_horiz(0.0).border(0.0).font_size(15.0).background(Color::from_rgba8(0, 0, 0, 0))))
    }

    fn input(self, title: &'static str, key: Key, start: String, bounds: Option<(i64, i64)>) -> impl View {
        let initial = self.draft.with_untracked(|d| d.get(&key).map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()))).unwrap_or(start);
        let text = create_rw_signal(initial.clone());
        floem::reactive::create_effect(move |_| {
            let text = text.get();
            let value = if let Some((min, max)) = bounds {
                text.trim().parse::<i64>().ok().filter(|n| (min..=max).contains(n)).map(toml_edit::Value::from)
            } else {
                Some(toml_edit::Value::from(text.clone()))
            };
            if let Some(value) = value {
                self.errors.update(|errors| { errors.remove(&key); });
                if text != initial {
                    self.put(key, value);
                } else if let Some((min, max)) = bounds {
                    if let Ok(n) = text.trim().parse::<i64>() {
                        if (min..=max).contains(&n) && self.draft.with_untracked(|d| d.contains_key(&key)) {
                            self.put(key, toml_edit::Value::from(n));
                        }
                    }
                } else if self.draft.with_untracked(|d| d.contains_key(&key)) {
                    self.put(key, value);
                }
            } else if let Some((min, max)) = bounds {
                self.errors.update(|errors| { errors.insert(key, format!("{title}: enter a whole number from {min} to {max}.")); });
            }
        });
        row(title, text_input(text).on_escape(move || self.open.set(false)).style(move |s| field_style(s, self.config).width(224.0).max_width_pct(100.0)))
    }

    fn decimal(self, title: &'static str, key: Key, start: f64, allow_inherit: bool) -> impl View {
        let initial = self.draft.with_untracked(|d| d.get(&key).and_then(|v| v.as_float())).unwrap_or(start);
        let text = create_rw_signal(initial.to_string());
        floem::reactive::create_effect(move |_| {
            let entered = text.get().trim().parse::<f64>().ok();
            match entered.filter(|n| (allow_inherit && *n == 0.0) || (1.0..=100.0).contains(n)) {
                Some(value) => {
                    self.errors.update(|e| { e.remove(&key); });
                    if value == start {
                        self.draft.update(|d| { d.remove(&key); });
                    } else {
                        self.put(key, toml_edit::Value::from(value));
                    }
                }
                None => self.errors.update(|e| {
                    e.insert(key, format!("{title}: enter 1 to 100{}.", if allow_inherit { " or 0 to inherit" } else { "" }));
                }),
            };
        });
        row(title, text_input(text).on_escape(move || self.open.set(false)).style(move |s| field_style(s, self.config).width(92.0).max_width_pct(100.0)))
    }

    fn choice(self, title: &'static str, key: Key, start: String, options: Vec<String>) -> impl View {
        row(title, label(move || {
            let value = self.draft.with(|d| d.get(&key).and_then(|v| v.as_str()).map(str::to_owned)).unwrap_or_else(|| start.clone());
            format!("{value}  ▾")
        }).style(move |s| field_style(s, self.config).selectable(false)).popout_menu(move || {
            options.iter().fold(Menu::new(title), |menu, option| {
                let option = option.clone();
                menu.entry(MenuItem::new(option.clone()).action(move || self.put(key, toml_edit::Value::from(option.clone()))))
            })
        }))
    }
}

fn selection_color(config: &LapceConfig, amount: f32) -> Color {
    let background = config.color(LapceColor::PANEL_BACKGROUND).to_rgba8();
    let accent = config.color(LapceColor::LAPCE_TAB_ACTIVE_UNDERLINE).to_rgba8();
    let blend = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color::from_rgb8(blend(background.r, accent.r), blend(background.g, accent.g), blend(background.b, accent.b))
}

fn field_style(s: floem::style::Style, config: Config) -> floem::style::Style {
    let c = config.get();
    s.min_height(22.0).padding_horiz(6.0).border(1.0).border_radius(3.0)
        .border_color(c.color(LapceColor::PANEL_FOREGROUND).with_alpha(0.25))
        .background(c.color(LapceColor::EDITOR_BACKGROUND))
        .focus_visible(|s| s.border_color(c.color(LapceColor::EDITOR_FOCUS)))
}

fn button(text: impl Fn() -> String + 'static, config: Config, action: impl Fn() + 'static) -> impl View {
    label(text).keyboard_navigable().on_click_stop(move |_| action()).style(move |s| {
        let c = config.get();
        field_style(s, config).selectable(false).items_center().justify_center()
            .hover(|s| s.cursor(CursorStyle::Pointer).background(c.color(LapceColor::PANEL_HOVERED_BACKGROUND)))
            .disabled(|s| s.color(c.color(LapceColor::PANEL_FOREGROUND_DIM)))
    })
}

fn row(title: &'static str, item: impl View + 'static) -> impl View {
    stack((label(move || title).style(|s| s.selectable(false).width_pct(35.0).justify_end()), item))
        .style(|s| s.width_full().min_width(0.0).min_height(24.0).gap(7.0).items_center())
}

fn tabs(names: &'static [&'static str], selected: RwSignal<usize>, config: Config) -> impl View {
    dyn_stack(move || names.iter().copied().enumerate().collect::<Vec<_>>(), |(i, _)| *i, move |(i, name)| {
        button(move || name.into(), config, move || selected.set(i)).style(move |s| {
            s.flex_basis(0.0).flex_grow(1.0).border_radius(0.0)
                .apply_if(selected.get() == i, |s| s.background(selection_color(&config.get(), 0.31)).border_bottom(2.0).border_color(config.get().color(LapceColor::LAPCE_TAB_ACTIVE_UNDERLINE)))
        })
    }).style(|s| s.width_full().flex_shrink(0.0))
}

fn group(title: &'static str, config: Config, content: impl View + 'static) -> impl View {
    stack((
        label(move || title).style(|s| s.selectable(false).width_full().font_bold().justify_center().padding_vert(3.0)),
        content.style(|s| s.width_full().flex_col().gap(4.0)),
    )).style(move |s| {
        let c = config.get();
        s.width_full().flex_col().padding_horiz(6.0).padding_vert(5.0).border(1.0).border_radius(2.0)
            .border_color(c.color(LapceColor::PANEL_FOREGROUND).with_alpha(0.22))
    })
}

fn body(form: Form, page: Page, tab: usize, window: Rc<WindowTabData>, plugin_query: RwSignal<String>) -> impl View {
    let c = form.config.get_untracked();
    let form_rows = match (page, tab) {
        (Page::Appearance, 0) => stack((
            form.input("Editor font", ("editor", "font-family"), c.editor.font_family.clone(), None),
            form.input("Font size", ("editor", "font-size"), c.editor.font_size().to_string(), Some((6, 32))),
            form.decimal("Line height (scale or px)", ("editor", "line-height"), c.editor.configured_line_height(), false),
            form.choice("Whitespace indicators", ("editor", "render-whitespace"), serde_json::to_value(c.editor.render_whitespace.clone()).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| "none".into()), vec!["none".into(), "all".into(), "boundary".into(), "trailing".into()]),
            form.check("Show open files in tabs", ("editor", "show-tab"), c.editor.show_tab),
            form.check("Indentation guides", ("editor", "show-indent-guide"), c.editor.show_indent_guide),
            form.check("Highlight matching brackets", ("editor", "highlight-matching-brackets"), c.editor.highlight_matching_brackets),
            form.check("Highlight bracket scope lines", ("editor", "highlight-scope-lines"), c.editor.highlight_scope_lines),
            form.check("Show inline color swatches", ("editor", "enable-color-swatches"), c.editor.enable_color_swatches),
            form.check("Show inlay hints", ("editor", "enable-inlay-hints"), c.editor.enable_inlay_hints),
        )).into_any(),
        (Page::Appearance, 1) => stack((
            form.check("Navigation breadcrumbs", ("editor", "show-bread-crumbs"), c.editor.show_bread_crumbs),
            form.check("Sticky headers", ("editor", "sticky-header"), c.editor.sticky_header),
            form.check("Bracket scope lines", ("editor", "highlight-scope-lines"), c.editor.highlight_scope_lines),
        )).into_any(),
        (Page::Appearance, _) => stack((
            form.input("Status bar height", ("ui", "status-height"), c.ui.status_height().to_string(), Some((18, 48))),
        )).into_any(),
        (Page::Themes, _) => stack((
            form.choice("Color scheme", ("core", "color-theme"), c.core.color_theme.clone(), c.color_theme_list().into_iter().collect()),
        )).into_any(),
        (Page::Editing, 0) => stack((
            group("Word Wrap", form.config, stack((
                form.choice("Word wrap", ("editor", "wrap-style"), c.editor.wrap_style.as_str().into(), vec!["none".into(), "editor-width".into(), "wrap-width".into()]),
                form.input("Fixed wrap width (px)", ("editor", "wrap-width"), c.editor.wrap_width.to_string(), Some((20, 10000))),
            ))),
            group("Input and Pairs", form.config, stack((
                form.check("Vim-style modal editing", ("core", "modal"), c.core.modal),
                form.check("Automatically close brackets", ("editor", "auto-close-brackets"), c.editor.auto_close_brackets),
                form.check("Automatically close quotes", ("editor", "auto-close-quotes"), c.editor.auto_close_quotes),
                form.check("Surround selected text", ("editor", "auto-surround"), c.editor.auto_surround),
                form.check("Skip existing closing character", ("editor", "skip-existing-closing"), c.editor.skip_existing_closing),
            ))),
        )).into_any(),
        (Page::Editing, 1) => stack((
            form.check("Detect indentation", ("editor", "smart-tab"), c.editor.smart_tab),
            form.input("Tab width", ("editor", "tab-width"), c.editor.tab_width.to_string(), Some((1, 16))),
            form.check("Indent after Enter", ("editor", "smart-indent"), c.editor.smart_indent),
        )).into_any(),
        (Page::Editing, _) => stack((
            form.check("Completion documentation", ("editor", "completion-show-documentation"), c.editor.completion_show_documentation),
            form.check("Signature help", ("editor", "show-signature"), c.editor.show_signature),
            form.check("Inline completions", ("editor", "enable-inline-completion"), c.editor.enable_inline_completion),
        )).into_any(),
        (Page::OpenSave, _) => stack((
            form.check("Format on save", ("editor", "format-on-save"), c.editor.format_on_save),
            form.input("Autosave interval (ms)", ("editor", "autosave-interval"), c.editor.autosave_interval.to_string(), Some((0, 3600000))),
            form.check("Format on autosave", ("editor", "format-on-autosave"), c.editor.format_on_autosave),
            form.check("Normalize line endings", ("editor", "normalize-line-endings"), c.editor.normalize_line_endings),
        )).into_any(),
        (Page::Behavior, _) => stack((
            form.check("Double-click to open files", ("core", "file-explorer-double-click"), c.core.file_explorer_double_click),
            form.check("Scroll beyond last line", ("editor", "scroll-beyond-last-line"), c.editor.scroll_beyond_last_line),
            form.check("Auto-reload plugins", ("core", "auto-reload-plugin"), c.core.auto_reload_plugin),
        )).into_any(),
        (Page::Terminal, _) => stack((
            group("Terminal Appearance", form.config, stack((
                form.input("Terminal font", ("terminal", "font-family"), c.terminal.font_family.clone(), None),
                form.input("Font size (0 = inherit)", ("terminal", "font-size"), c.terminal.font_size.to_string(), Some((0, 48))),
                form.decimal("Line height (0 = inherit)", ("terminal", "line-height"), c.terminal.line_height, true),
            ))),
            group("Terminal Profiles", form.config, stack((
                label(|| "Terminal profiles, shells, and working directories are configured in settings.toml.").style(|s| s.padding(5.0)),
                button(|| "Open Settings File…".into(), form.config, move || {
                    form.open.set(false);
                    window.run_workbench_command(LapceWorkbenchCommand::OpenSettingsFile, None);
                }).disabled(move || form.draft.with(|d| !d.is_empty()) || form.errors.with(|e| !e.is_empty())).style(|s| s.width(155.0)),
            ))),
        )).into_any(),
        (Page::Plugins, _) => return plugin_list(form, window, plugin_query).into_any(),
    };
    scroll(form_rows.style(|s| s.flex_col().width_full().gap(5.0).padding(7.0)))
        .style(|s| s.width_full().flex_grow(1.0).flex_basis(0.0).min_height(0.0)).into_any()
}

fn plugin_list(form: Form, window: Rc<WindowTabData>, query: RwSignal<String>) -> impl View {
    let config = form.config;
    let installed = window.plugin.installed;
    let disabled = window.plugin.disabled;
    let workspace_disabled = window.plugin.workspace_disabled;
    let rows = move || {
        let query = query.get().trim().to_lowercase();
        installed.get().into_iter().filter_map(|(id, plugin)| {
            let item = plugin.meta.get();
            let name = if item.display_name.is_empty() { item.name } else { item.display_name };
            if !name.to_lowercase().contains(&query) && !item.description.to_lowercase().contains(&query) { return None; }
            let enabled = !disabled.with(|d| d.contains(&id)) && !workspace_disabled.with(|d| d.contains(&id));
            Some((id, name, item.description, enabled))
        }).collect::<Vec<_>>()
    };
    let layout = |name: String, desc: String| stack((
        label(move || name.clone()).style(|s| s.width_pct(31.0).text_ellipsis()),
        label(move || desc.clone()).style(|s| s.flex_grow(1.0).min_width(0.0).text_ellipsis()),
    )).style(|s| s.width_full().height(22.0).padding_horiz(6.0).items_center());
    stack((
        layout("Name".into(), "Description".into()).style(move |s| s.border_bottom(1.0).border_color(config.get().color(LapceColor::LAPCE_BORDER))),
        scroll(stack((
            dyn_stack(rows, |row| (row.0.clone(), row.1.clone(), row.2.clone(), row.3), move |(_, name, description, enabled)| {
                layout(format!("{}  {name}", if enabled { '☑' } else { '☐' }), description)
            }).style(|s| s.width_full().flex_col()),
            label(move || if installed.with(|i| i.is_empty()) { "No plugins installed." } else { "No plugins match." })
                .style(move |s| s.padding(8.0).apply_if(!rows().is_empty(), |s| s.hide())),
        )).style(|s| s.width_full().flex_col())).style(|s| s.width_full().flex_basis(0.0).flex_grow(1.0).min_height(0.0)),
        text_input(query).on_escape(move || form.open.set(false)).placeholder("Filter plugins…").style(move |s| field_style(s, config).width_full()),
        button(|| "Manage Plugins…".into(), config, move || {
            window.configure_dialog_open.set(false);
            window.show_panel(PanelKind::Plugin);
        }).disabled(move || form.draft.with(|d| !d.is_empty()) || form.errors.with(|e| !e.is_empty())).style(|s| s.margin(5.0).width(130.0)),
    )).style(|s| s.width_full().flex_col().flex_basis(0.0).flex_grow(1.0).min_height(0.0))
}

pub fn configure_layer(window: Rc<WindowTabData>) -> impl View {
    let open = window.configure_dialog_open;
    dyn_container(move || open.get(), move |show| {
        if show { dialog(window.clone()).into_any() } else { empty().into_any() }
    }).style(move |s| s.absolute().size_full().z_index(90).apply_if(!open.get(), |s| s.hide()))
}

fn dialog(window: Rc<WindowTabData>) -> impl View {
    let open = window.configure_dialog_open;
    let config = window.common.config;
    let query = create_rw_signal(String::new());
    let plugin_query = create_rw_signal(String::new());
    let page = create_rw_signal(Page::Appearance);
    let tab = create_rw_signal(0usize);
    let draft = create_rw_signal(BTreeMap::new());
    let errors = create_rw_signal(BTreeMap::new());
    let notice = create_rw_signal(String::new());
    let form = Form { config, draft, errors, open };
    let can_apply = move || draft.with(|d| !d.is_empty()) && errors.with(|e| e.is_empty());
    let save_window = window.clone();
    let save = move || {
        if !errors.with_untracked(|e| e.is_empty()) { return false; }
        if draft.with_untracked(|d| d.is_empty()) { return true; }
        match LapceConfig::apply_dialog_values(draft.get_untracked()) {
            Ok(()) => { save_window.reload_config(); draft.set(BTreeMap::new()); notice.set("Settings applied.".into()); true }
            Err(err) => { notice.set(err); false }
        }
    };
    let apply = save.clone();
    let nav = stack((
        text_input(query).on_escape(move || open.set(false)).placeholder("Search…")
            .request_focus(|| {})
            .style(move |s| field_style(s, config).width_full()),
        scroll(dyn_stack(move || {
            let query = query.get().trim().to_lowercase();
            PAGES.into_iter().filter(|p| p.name().to_lowercase().contains(&query)).collect::<Vec<_>>()
        }, |p| *p, move |p| {
            stack((
                svg(move || config.get().ui_svg(p.icon())).style(move |s| s.size(14.0, 14.0).color(config.get().color(LapceColor::LAPCE_ICON_ACTIVE))),
                label(move || p.name()).style(|s| s.selectable(false)),
            )).keyboard_navigable().on_click_stop(move |_| { page.set(p); tab.set(0); notice.set(String::new()); })
              .style(move |s| {
                let c = config.get();
                s.width_full().height(23.0).padding_horiz(5.0).gap(6.0).items_center()
                    .apply_if(page.get() == p, |s| s.background(selection_color(&c, 0.44)).border_left(2.0).border_color(c.color(LapceColor::LAPCE_TAB_ACTIVE_UNDERLINE)))
                    .hover(|s| s.cursor(CursorStyle::Pointer).background(if page.get() == p { selection_color(&c, 0.44) } else { c.color(LapceColor::PANEL_HOVERED_BACKGROUND) }))
                    .focus_visible(|s| s.border(1.0).border_color(c.color(LapceColor::EDITOR_FOCUS)))
              })
        }).style(|s| s.flex_col().width_full())).style(|s| s.flex_grow(1.0).flex_basis(0.0).min_height(0.0).width_full()),
    )).style(move |s| {
        let c = config.get();
        s.width_pct(24.0).max_width(225.0).flex_shrink(0.0).height_full().padding(3.0).flex_col().gap(2.0)
            .border_right(1.0).border_color(c.color(LapceColor::PANEL_FOREGROUND).with_alpha(0.22)).background(c.color(LapceColor::PANEL_BACKGROUND))
    });
    let content_window = window.clone();
    let content = stack((
        label(move || page.get().title()).style(move |s| s.selectable(false).font_size(config.get().ui.font_size() as f32 + 3.0).padding_horiz(7.0).height(28.0).items_center()),
        dyn_container(move || page.get(), move |p| match p {
            Page::Appearance => tabs(&["General", "Borders", "Statusbar"], tab, config).into_any(),
            Page::Editing => tabs(&["General", "Indentation", "Auto Completion"], tab, config).into_any(),
            _ => empty().into_any(),
        }).style(|s| s.width_full().flex_shrink(0.0)),
        dyn_container(move || (page.get(), tab.get(), config.get()), move |(p,t,_)| body(form,p,t,content_window.clone(),plugin_query))
            .style(|s| s.width_full().flex_grow(1.0).flex_basis(0.0).min_height(0.0)),
    )).style(|s| s.flex_grow(1.0).flex_basis(0.0).height_full().min_width(0.0).flex_col());
    let advanced = window.clone();
    container(stack((
        stack((
            empty().style(|s| s.width(24.0)),
            label(|| "Configure Gravity Editor").style(|s| s.selectable(false).font_bold().flex_grow(1.0).justify_center()),
            button(|| "×".into(), config, move || open.set(false)).style(|s| s.width(24.0)),
        )).style(move |s| s.width_full().height(30.0).padding_horiz(4.0).items_center().flex_shrink(0.0)
            .border_bottom(1.0).border_color(config.get().color(LapceColor::LAPCE_BORDER))),
        stack((nav, content)).style(|s| s.width_full().flex_grow(1.0).flex_basis(0.0).min_height(0.0)),
        label(move || errors.with(|e| e.values().next().cloned()).unwrap_or_else(|| notice.get()))
            .style(move |s| s.padding_horiz(7.0).width_full().text_ellipsis().apply_if(errors.with(|e| e.is_empty()) && notice.with(|n| n.is_empty()), |s| s.hide())),
        stack((
            button(|| "Help".into(), config, move || notice.set("Changes are staged until Apply or OK. Cancel discards unapplied changes.".into())),
            button(|| "All Settings…".into(), config, move || {
                if !draft.with_untracked(|d| d.is_empty()) || !errors.with_untracked(|e| e.is_empty()) {
                    notice.set("Apply or cancel your pending changes before opening All Settings.".into());
                } else { open.set(false); advanced.main_split.open_settings(); }
            }),
            empty().style(|s| s.flex_grow(1.0)),
            button(|| "Apply".into(), config, move || { apply(); }).disabled(move || !can_apply()),
            button(|| "Cancel".into(), config, move || open.set(false)),
            button(|| "OK".into(), config, move || { if save() { open.set(false); } }).disabled(move || errors.with(|e| !e.is_empty())),
        )).style(move |s| s.width_full().height(36.0).flex_shrink(0.0).gap(5.0).padding_horiz(5.0).items_center()
            .border_top(1.0).border_color(config.get().color(LapceColor::LAPCE_BORDER))),
    )).style(move |s| {
        let c = config.get();
        s.width_pct(69.0).max_width(1140.0).height_pct(72.0).max_height(740.0).min_width(0.0)
            .flex_col().border(1.0).border_radius(4.0).border_color(c.color(LapceColor::PANEL_FOREGROUND).with_alpha(0.27))
            .box_shadow_blur(17.0).box_shadow_color(Color::from_rgba8(0, 0, 0, 88))
            .background(c.color(LapceColor::PANEL_BACKGROUND)).color(c.color(LapceColor::PANEL_FOREGROUND))
    })).style(|s| s.size_full().items_center().justify_center().background(Color::from_rgba8(0, 0, 0, 28)))
        .on_event_stop(floem::event::EventListener::PointerDown, |_| {})
        .on_event_stop(floem::event::EventListener::PointerUp, |_| {})
        .on_event_stop(floem::event::EventListener::PointerWheel, |_| {})
        .debug_name("Configure dialog")
}
