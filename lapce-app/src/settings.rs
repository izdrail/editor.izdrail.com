use std::{collections::BTreeMap, rc::Rc, sync::Arc, time::Duration};

use floem::{
    IntoView, View,
    action::{TimerToken, add_overlay, exec_after, remove_overlay},
    event::EventListener,
    keyboard::{Key, Modifiers, NamedKey},
    peniko::kurbo::{Point, Rect, Size},
    reactive::{
        Memo, ReadSignal, RwSignal, Scope, SignalGet, SignalUpdate, SignalWith,
        create_effect, create_memo, create_rw_signal,
    },
    style::CursorStyle,
    text::{Attrs, AttrsList, FamilyOwned, TextLayout},
    views::{
        Decorators, VirtualVector, container, dyn_stack, empty, label,
        scroll::{PropagatePointerWheel, scroll},
        stack, svg, text, virtual_stack,
    },
};
use indexmap::IndexMap;
use inflector::Inflector;
use lapce_core::{buffer::rope_text::RopeText, mode::Mode};
use lapce_rpc::plugin::VoltID;
use lapce_xi_rope::Rope;
use serde::Serialize;
use serde_json::Value;

use crate::{
    command::CommandExecuted,
    config::{
        DropdownInfo, LapceConfig, ai::AiConfig, chat::ChatConfig,
        color::LapceColor, core::CoreConfig, debug::DebugConfig, editor::EditorConfig, icon::LapceIcons,
        terminal::TerminalConfig, ui::UIConfig,
    },
    keypress::KeyPressFocus,
    main_split::Editors,
    plugin::InstalledVoltData,
    text_input::TextInputBuilder,
    window_tab::CommonData,
};

#[derive(Debug, Clone)]
pub enum SettingsValue {
    Float(f64),
    Integer(i64),
    String(String),
    Bool(bool),
    Dropdown(DropdownInfo),
    Empty,
}

impl From<serde_json::Value> for SettingsValue {
    fn from(v: serde_json::Value) -> Self {
        match v {
            serde_json::Value::Number(n) => {
                if n.is_f64() {
                    SettingsValue::Float(n.as_f64().unwrap())
                } else {
                    SettingsValue::Integer(n.as_i64().unwrap())
                }
            }
            serde_json::Value::String(s) => SettingsValue::String(s),
            serde_json::Value::Bool(b) => SettingsValue::Bool(b),
            _ => SettingsValue::Empty,
        }
    }
}

#[derive(Clone, Debug)]
struct SettingsItem {
    kind: String,
    name: String,
    field: String,
    description: String,
    filter_text: String,
    value: SettingsValue,
    serde_value: Value,
    pos: RwSignal<Point>,
    size: RwSignal<Size>,
    // this is only the header that give an visual separation between different type of settings
    header: bool,
}

#[derive(Clone, Debug)]
struct SettingsData {
    items: RwSignal<im::Vector<SettingsItem>>,
    kinds: RwSignal<im::Vector<(String, RwSignal<Point>)>>,
    plugin_items: RwSignal<im::Vector<SettingsItem>>,
    plugin_kinds: RwSignal<im::Vector<(String, RwSignal<Point>)>>,
    filtered_items: RwSignal<im::Vector<SettingsItem>>,
    common: Rc<CommonData>,
    ai_advanced: RwSignal<bool>,
}

impl KeyPressFocus for SettingsData {
    fn get_mode(&self) -> lapce_core::mode::Mode {
        Mode::Insert
    }

    fn check_condition(
        &self,
        _condition: crate::keypress::condition::Condition,
    ) -> bool {
        false
    }

    fn run_command(
        &self,
        _command: &crate::command::LapceCommand,
        _count: Option<usize>,
        _mods: Modifiers,
    ) -> crate::command::CommandExecuted {
        CommandExecuted::No
    }

    fn receive_char(&self, _c: &str) {}
}

impl VirtualVector<SettingsItem> for SettingsData {
    fn total_len(&self) -> usize {
        self.filtered_items.get_untracked().len()
    }

    fn slice(
        &mut self,
        _range: std::ops::Range<usize>,
    ) -> impl Iterator<Item = SettingsItem> {
        Box::new(self.filtered_items.get().into_iter())
    }
}

impl SettingsData {
    pub fn new(
        cx: Scope,
        installed_plugin: RwSignal<IndexMap<VoltID, InstalledVoltData>>,
        common: Rc<CommonData>,
    ) -> Self {
        fn into_settings_map(
            data: &impl Serialize,
        ) -> serde_json::Map<String, serde_json::Value> {
            match serde_json::to_value(data).unwrap() {
                serde_json::Value::Object(h) => h,
                _ => serde_json::Map::default(),
            }
        }

        let config = common.config;
        let plugin_items = cx.create_rw_signal(im::Vector::new());
        let plugin_kinds = cx.create_rw_signal(im::Vector::new());
        let filtered_items = cx.create_rw_signal(im::Vector::new());
        let items = cx.create_rw_signal(im::Vector::new());
        let kinds = cx.create_rw_signal(im::Vector::new());
        // Row views are kept across config reloads (the list is keyed by
        // value) and keep writing to the size signal they were built with.
        // Rebuilt items must reuse that signal or every offset reads 0 and
        // the page jumps to the top.
        let size_cache: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<(String, String), RwSignal<Size>>>> = Default::default();
        let size_signal = move |kind: &str, name: &str| -> RwSignal<Size> {
            *size_cache.borrow_mut()
                .entry((kind.to_string(), name.to_string()))
                .or_insert_with(|| cx.create_rw_signal(Size::ZERO))
        };
        cx.create_effect(move |_| {
            let config = config.get();

            let mut data_items = im::Vector::new();
            let mut data_kinds = im::Vector::new();
            let mut item_height_accum = 0.0;
            for (kind, fields, descs, mut settings_map) in [
                (
                    "Core",
                    &CoreConfig::FIELDS[..],
                    &CoreConfig::DESCS[..],
                    into_settings_map(&config.core),
                ),
                (
                    "Editor",
                    &EditorConfig::FIELDS[..],
                    &EditorConfig::DESCS[..],
                    into_settings_map(&config.editor),
                ),
                (
                    "Debug",
                    &DebugConfig::FIELDS[..],
                    &DebugConfig::DESCS[..],
                    into_settings_map(&config.debug),
                ),
                (
                    "AI Chat",
                    &ChatConfig::FIELDS[..],
                    &ChatConfig::DESCS[..],
                    into_settings_map(&config.ai_chat),
                ),
                (
                    "AI Autocomplete",
                    &AiConfig::FIELDS[..],
                    &AiConfig::DESCS[..],
                    into_settings_map(&config.ai_autocomplete),
                ),
                (
                    "UI",
                    &UIConfig::FIELDS[..],
                    &UIConfig::DESCS[..],
                    into_settings_map(&config.ui),
                ),
                (
                    "Terminal",
                    &TerminalConfig::FIELDS[..],
                    &TerminalConfig::DESCS[..],
                    into_settings_map(&config.terminal),
                ),
            ] {
                // Both legacy config tables belong to one visible AI section.
                // Keep each row's original kind for read/write compatibility.
                if kind != "AI Autocomplete" {
                    let section = ai_settings_section(kind);
                    let pos = cx.create_rw_signal(Point::new(0.0, item_height_accum));
                    data_items.push_back(SettingsItem {
                        kind: section.to_string(),
                        name: "".to_string(),
                        field: "".to_string(),
                        filter_text: "".to_string(),
                        description: "".to_string(),
                        value: SettingsValue::Empty,
                        serde_value: Value::Null,
                        pos,
                        size: size_signal(section, ""),
                        header: true,
                    });
                    data_kinds.push_back((section.to_string(), pos));
                }
                for (name, desc) in fields.iter().zip(descs.iter()) {
                    let field = name.replace('_', "-");
                    // The dedicated connection editor owns these fields.
                    // Do not expose a second independently buffered control.
                    if kind == "AI Chat" && matches!(field.as_str(), "endpoint" | "model" | "backend" | "shared-connection") {
                        continue;
                    }

                    let (value, serde_value) = if let Some(dropdown) =
                        config.get_dropdown_info(&kind.to_lowercase(), &field)
                    {
                        let index = dropdown.active_index;
                        (
                            SettingsValue::Dropdown(dropdown),
                            Value::Number(index.into()),
                        )
                    } else {
                        let value = settings_map.remove(&field).unwrap();
                        (SettingsValue::from(value.clone()), value)
                    };

                    let name = format!(
                        "{kind}: {}",
                        name.replace('_', " ").to_title_case()
                    );
                    let kind = settings_row_kind(kind);
                    let filter_text = format!("{kind} {name} {desc}").to_lowercase();
                    let filter_text =
                        format!("{filter_text}{}", filter_text.replace(' ', ""));
                    let size = size_signal(&kind, &name);
                    data_items.push_back(SettingsItem {
                        kind,
                        name,
                        field,
                        filter_text,
                        description: desc.to_string(),
                        value,
                        pos: cx.create_rw_signal(Point::ZERO),
                        size,
                        serde_value,
                        header: false,
                    });
                    item_height_accum += 50.0;
                }
            }

            // Languages: header-only section; its panel is php_settings_view.
            {
                let pos = cx.create_rw_signal(Point::new(0.0, item_height_accum));
                data_items.push_back(SettingsItem {
                    kind: "Languages".to_string(),
                    name: "".to_string(),
                    field: "".to_string(),
                    filter_text: "languages php phpantom language server".to_string(),
                    description: "".to_string(),
                    value: SettingsValue::Empty,
                    serde_value: Value::Null,
                    pos,
                    size: size_signal("Languages", ""),
                    header: true,
                });
                data_kinds.push_back(("Languages".to_string(), pos));
            }
            filtered_items.set(data_items.clone());
            items.set(data_items);

            let plugins = installed_plugin.get();
            let mut setting_items = im::Vector::new();
            let mut plugin_kinds_tmp = im::Vector::new();
            for (_, volt) in plugins {
                let meta = volt.meta.get();
                let kind = meta.name;
                let plugin_config = config.plugins.get(&kind);
                if let Some(config) = meta.config {
                    let pos =
                        cx.create_rw_signal(Point::new(0.0, item_height_accum));
                    setting_items.push_back(SettingsItem {
                        kind: meta.display_name.clone(),
                        name: "".to_string(),
                        field: "".to_string(),
                        filter_text: "".to_string(),
                        description: "".to_string(),
                        value: SettingsValue::Empty,
                        serde_value: Value::Null,
                        pos,
                        size: size_signal(&meta.display_name, ""),
                        header: true,
                    });
                    plugin_kinds_tmp.push_back((meta.display_name.clone(), pos));

                    {
                        let mut local_items = Vec::new();
                        for (name, config) in config {
                            let field = name.clone();

                            let name = format!(
                                "{}: {}",
                                meta.display_name,
                                name.replace('_', " ").to_title_case()
                            );
                            let desc = config.description;
                            let filter_text =
                                format!("{kind} {name} {desc}").to_lowercase();
                            let filter_text = format!(
                                "{filter_text}{}",
                                filter_text.replace(' ', "")
                            );

                            let value = plugin_config
                                .and_then(|config| config.get(&field).cloned())
                                .unwrap_or(config.default);
                            let value = SettingsValue::from(value);

                            let size = size_signal(&kind, &name);
                            let item = SettingsItem {
                                kind: kind.clone(),
                                name,
                                field,
                                filter_text,
                                description: desc.to_string(),
                                value,
                                pos: cx.create_rw_signal(Point::ZERO),
                                size,
                                serde_value: Value::Null,
                                header: false,
                            };
                            local_items.push(item);
                            item_height_accum += 50.0;
                        }
                        local_items.sort_by_key(|i| i.name.clone());
                        setting_items.extend(local_items.into_iter());
                    }
                }
            }
            plugin_items.set(setting_items);
            plugin_kinds.set(plugin_kinds_tmp);
            kinds.set(data_kinds);
        });

        Self {
            filtered_items,
            plugin_items,
            plugin_kinds,
            items,
            kinds,
            common,
            ai_advanced: cx.create_rw_signal(false),
        }
    }
}

fn ai_settings_section(kind: &str) -> &str {
    match kind {
        "AI Chat" | "AI Autocomplete" => "AI",
        _ => kind,
    }
}

/// The panel a section header row renders, if any. The single source for
/// both settings_item_view's dispatch and the search reveals_alone flag,
/// so a new header-only section is searchable the day it is added.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HeaderPanel {
    Ai,
    Debug,
    Languages,
}

fn header_panel(kind: &str) -> Option<HeaderPanel> {
    if kind == "AI" {
        Some(HeaderPanel::Ai)
    } else if kind.eq_ignore_ascii_case("debug") {
        Some(HeaderPanel::Debug)
    } else if kind == "Languages" {
        Some(HeaderPanel::Languages)
    } else {
        None
    }
}

/// A search match on a panel header reveals the header even with no child
/// rows; any other matching-but-empty section heading stays hidden.
fn header_renders_panel(kind: &str) -> bool {
    header_panel(kind).is_some()
}

/// One searchable row per settings item: (is_header, text, reveals_alone).
/// A section header matches on its name AND its keywords, so "php" finds
/// the Languages section; a plain setting keeps its own filter text only.
fn settings_search_row(
    header: bool,
    kind: &str,
    filter_text: &str,
) -> (bool, String, bool) {
    if header {
        (true, format!("{kind} {filter_text}"), header_renders_panel(kind))
    } else {
        (false, filter_text.to_string(), false)
    }
}

/// Section highlighted in the switcher for a viewport. The probe line sits
/// 30px below the viewport top; a short trailing section (Languages is
/// header-only) can never scroll its header above that line, so a viewport
/// bottom at the end of the content counts as the last section.
fn current_section(
    offsets: &[(String, f64)],
    viewport_top: f64,
    viewport_bottom: f64,
    total: f64,
) -> String {
    if total > viewport_bottom - viewport_top
        && viewport_bottom >= total - 1.0
    {
        if let Some((kind, _)) = offsets.last() {
            return kind.clone();
        }
    }
    let y = viewport_top + 30.0;
    offsets
        .iter()
        .rev()
        .find(|(_, top)| *top <= y)
        .map(|(kind, _)| kind.clone())
        .unwrap_or_else(|| "Core".into())
}

/// Keep headers only when their section contains a matching row. Matching a
/// section title reveals that section, not unrelated empty headings.
fn settings_search_indices(rows: &[(bool, String, bool)], pattern: &str) -> Vec<usize> {
    let pattern = pattern.trim().to_lowercase();
    if pattern.is_empty() { return (0..rows.len()).collect(); }
    let mut result = Vec::new();
    let mut header = None;
    let mut section_matches = false;
    let mut emitted_header = false;
    for (index, (is_header, text, reveals_alone)) in rows.iter().enumerate() {
        if *is_header {
            header = Some(index);
            section_matches = text.to_lowercase().contains(&pattern);
            emitted_header = false;
            // A header whose row renders the section's panel is itself the
            // content; emit it on match instead of waiting for child rows
            // that may not exist (Languages is header-only).
            if section_matches && *reveals_alone {
                result.push(index);
                emitted_header = true;
            }
        } else if section_matches || text.to_lowercase().contains(&pattern) {
            if !emitted_header {
                if let Some(header) = header { result.push(header); }
                emitted_header = true;
            }
            result.push(index);
        }
    }
    result
}

#[cfg(test)]
mod settings_search_tests {
    use super::{
        HeaderPanel, header_panel, header_renders_panel,
        settings_search_indices, settings_search_row,
    };
    fn rows() -> Vec<(bool,String,bool)> { [(true,"Editor"),(false,"pairing bracket"),(false,"font size"),(true,"AI"),(false,"model endpoint"),(true,"Empty plugin")].into_iter().map(|(h,t)|(h,t.into(),false)).collect() }
    #[test] fn unmatched_search_has_no_orphan_headers() { assert!(settings_search_indices(&rows(),"unknown setting").is_empty()); }
    #[test] fn matching_rows_keep_only_their_own_header() { assert_eq!(settings_search_indices(&rows(),"FONT"),vec![0,2]); assert_eq!(settings_search_indices(&rows(),"endpoint"),vec![3,4]); }
    #[test] fn section_search_reveals_its_settings() { assert_eq!(settings_search_indices(&rows()," editor "),vec![0,1,2]); assert!(settings_search_indices(&rows(),"Empty plugin").is_empty()); }
    #[test] fn empty_search_preserves_order_and_whitespace_is_empty() { assert_eq!(settings_search_indices(&rows(),"  "),vec![0,1,2,3,4,5]); }
    #[test] fn header_row_matches_section_keywords() {
        // The Languages header carries "php"/"phpantom" only as keywords, so
        // a keyword search must find the section and reveal its settings.
        let rows = vec![
            settings_search_row(true, "Languages", "languages php phpantom language server"),
            settings_search_row(false, "Enable PHPantom language server", "enable phpantom language server"),
        ];
        assert_eq!(settings_search_indices(&rows, "php"), vec![0, 1]);
        assert_eq!(settings_search_indices(&rows, "languages"), vec![0, 1]);
        assert!(settings_search_indices(&rows, "terminal").is_empty());
    }
    #[test] fn matching_panel_header_is_revealed_without_children() {
        // Languages is header-only: a keyword match must emit the header
        // itself, or the PHPantom panel can never be found by search.
        let rows = vec![
            settings_search_row(true, "Languages", "languages php phpantom language server"),
        ];
        assert_eq!(settings_search_indices(&rows, "phpantom"), vec![0]);
        assert_eq!(settings_search_indices(&rows, "php"), vec![0]);
    }
    #[test] fn panel_header_with_matching_children_is_emitted_once() {
        // A panel header that matches AND has matching child rows must
        // appear exactly once, before its children.
        let rows = vec![
            settings_search_row(true, "Languages", "languages php phpantom language server"),
            settings_search_row(false, "Enable PHPantom language server", "enable phpantom language server"),
        ];
        assert_eq!(settings_search_indices(&rows, "php"), vec![0, 1]);
        assert_eq!(settings_search_indices(&rows, "phpantom"), vec![0, 1]);
    }
    #[test] fn panel_dispatch_and_search_flag_agree() {
        // The view and the search flag read one mapping, so they cannot
        // drift; pin the historical dispatch casing.
        assert_eq!(header_panel("AI"), Some(HeaderPanel::Ai));
        assert_eq!(header_panel("Debug"), Some(HeaderPanel::Debug));
        assert_eq!(header_panel("debug"), Some(HeaderPanel::Debug));
        assert_eq!(header_panel("Languages"), Some(HeaderPanel::Languages));
        assert_eq!(header_panel("Editor"), None);
        assert_eq!(header_panel("Core"), None);
        assert_eq!(header_panel("Terminal"), None);
        assert!(header_renders_panel("Languages"));
        assert!(!header_renders_panel("Editor"));
    }
    #[test] fn empty_section_without_a_panel_stays_hidden() {
        // The suppression the "Empty plugin" case encodes is unchanged for
        // headers that render no panel.
        let rows = vec![(true, "Empty plugin".to_string(), false)];
        assert!(settings_search_indices(&rows, "empty").is_empty());
    }
}

#[cfg(test)]
mod current_section_tests {
    use super::current_section;

    fn offsets() -> Vec<(String, f64)> {
        [("Core", 0.0), ("Editor", 300.0), ("Languages", 900.0)]
            .into_iter()
            .map(|(kind, y)| (kind.to_string(), y))
            .collect()
    }

    #[test]
    fn probe_line_picks_the_section_above_it() {
        assert_eq!(current_section(&offsets(), 0.0, 800.0, 950.0), "Core");
        assert_eq!(current_section(&offsets(), 320.0, 940.0, 950.0), "Editor");
    }

    #[test]
    fn bottom_edge_reaches_a_short_trailing_section() {
        // Languages is header-only and 50px tall: the viewport can never put
        // its header above the probe line, but at the end of the content the
        // last section is current.
        assert_eq!(current_section(&offsets(), 150.0, 950.0, 950.0), "Languages");
    }

    #[test]
    fn page_shorter_than_the_viewport_uses_the_probe_line() {
        assert_eq!(current_section(&offsets(), 0.0, 1200.0, 950.0), "Core");
    }

    #[test]
    fn empty_offsets_fall_back_to_core() {
        assert_eq!(current_section(&[], 0.0, 800.0, 0.0), "Core");
    }
}

pub fn settings_view(
    installed_plugins: RwSignal<IndexMap<VoltID, InstalledVoltData>>,
    editors: Editors,
    common: Rc<CommonData>,
) -> impl View {
    let config = common.config;
    let settings_section = common.settings_section;

    let cx = Scope::current();
    let settings_data = SettingsData::new(cx, installed_plugins, common.clone());
    let view_settings_data = settings_data.clone();
    let plugin_kinds = settings_data.plugin_kinds;

    let search_editor = editors.make_local(cx, common);
    let search_editor_id = search_editor.id();
    let doc = search_editor.doc_signal();

    let items = settings_data.items;
    let kinds = settings_data.kinds;
    let filtered_items_signal = settings_data.filtered_items;
    create_effect(move |_| {
        let doc = doc.get();
        let pattern = doc.buffer.with(|b| b.to_string().to_lowercase());
        let plugin_items = settings_data.plugin_items.get();
        let mut items = items.get();
        items.extend(plugin_items);
        let search_rows: Vec<_> = items
            .iter()
            .map(|item| {
                settings_search_row(item.header, &item.kind, &item.filter_text)
            })
            .collect();
        let indices = settings_search_indices(&search_rows, &pattern);
        let filtered_items = indices.into_iter().map(|index| items[index].clone()).collect();
        filtered_items_signal.set(filtered_items);
    });

    let ensure_visible = create_rw_signal(Rect::ZERO);
    let settings_content_size = create_rw_signal(Size::ZERO);
    let viewport_rect = create_rw_signal(Rect::ZERO);

    // Derive section offsets from row heights, not child-local rect origins.
    // Header positions must be tracked reactively as earlier rows reflow.
    // The second element is the total content height.
    let section_offsets = create_memo(move |_| {
        let mut y = 0.0;
        let mut offsets = Vec::new();
        for item in filtered_items_signal.get() {
            if item.header { offsets.push((item.kind.clone(), y)); }
            y += item.size.get().height;
        }
        (offsets, y)
    });
    let current_kind = create_memo(move |_| {
        let viewport = viewport_rect.get();
        let (offsets, total) = section_offsets.get();
        current_section(&offsets, viewport.y0, viewport.y1, total)
    });

    let available_width = create_rw_signal(1000.0_f64);
    let compact_navigation = move || available_width.get() < 480.0;
    let content_padding = move || if available_width.get() < 760.0 { 16.0 } else { 32.0 };
    let reflow_anchor = create_rw_signal(None::<String>);
    let content_width = create_rw_signal(0.0_f64);
    let switcher_item = move |k: String,
                              _pos: Box<dyn Fn() -> Option<RwSignal<Point>>>,
                              margin: f32| {
        let kind = k.clone();
        let target_kind = kind.clone();
        container(
            label(move || k.clone())
                .style(move |s| s.text_ellipsis().padding_left(margin)),
        )
        .keyboard_navigable()
        .on_click_stop(move |_| {
            // Section navigation must not target a header hidden by search.
            // Clear the query first; scroll offsets react to the restored rows.
            let search = doc.get_untracked();
            if search.buffer.with_untracked(|buffer| !buffer.is_empty()) {
                search.reload(Rope::from(""), true);
            }
            settings_section.set(Some(target_kind.clone()));
            reflow_anchor.set(None);
        })
        .style(move |s| {
            let config = config.get();
            s.padding_horiz(12.0).padding_vert(4.0)
                .border_radius(6.0)
                .border(1.0).border_color(floem::peniko::Color::TRANSPARENT)
                .focus_visible(|s| s.border_color(config.color(LapceColor::EDITOR_FOCUS)))
                .apply_if(!compact_navigation(), |s| s.width_pct(100.0))
                .flex_shrink(0.0)
                .apply_if(kind == current_kind.get(), |s| {
                    s.background(config.color(LapceColor::PANEL_CURRENT_BACKGROUND))
                })
                .hover(|s| {
                    s.cursor(CursorStyle::Pointer).background(
                        config.color(LapceColor::PANEL_HOVERED_BACKGROUND),
                    )
                })
                .active(|s| {
                    s.background(
                        config.color(LapceColor::PANEL_HOVERED_ACTIVE_BACKGROUND),
                    )
                })
        })
    };

    let switcher = || {
        stack((
            dyn_stack(
                move || kinds.get().clone(),
                |(k, _)| k.clone(),
                move |(k, pos)| switcher_item(k, Box::new(move || Some(pos)), 0.0),
            )
            .style(move |s| s.width_pct(100.0).apply_if(!compact_navigation(), |s| s.flex_col())),
            stack((
                switcher_item(
                    "Plugin Settings".to_string(),
                    Box::new(move || {
                        plugin_kinds
                            .with_untracked(|k| k.get(0).map(|(_, pos)| *pos))
                    }),
                    0.0,
                ),
                dyn_stack(
                    move || plugin_kinds.get(),
                    |(k, _)| k.clone(),
                    move |(k, pos)| {
                        switcher_item(k, Box::new(move || Some(pos)), 10.0)
                    },
                )
                .style(|s| s.flex_col().width_pct(100.0)),
            ))
            .style(move |s| {
                s.width_pct(100.0)
                    .flex_col()
                    .apply_if(plugin_kinds.with(|k| k.is_empty()), |s| s.hide())
            }),
        ))
        .style(move |s| {
            s.width_pct(100.0)
                .flex_col()
                .line_height(1.8)
                .font_size(config.get().ui.font_size() as f32 + 1.0)
        })
    };

    stack((
        container({
            scroll({
                container(switcher())
                    .style(move |s| s.padding_vert(if compact_navigation() { 2.0 } else { 20.0 }).width_pct(100.0))
            })
            .style(|s| s.absolute().size_pct(100.0, 100.0))
        })
        .style(move |s| {
            s.apply_if(compact_navigation(), |s| s.width_pct(100.0).height(40.0))
                .apply_if(!compact_navigation(), |s| s.height_pct(100.0).width(if available_width.get() < 760.0 { 140.0 } else { 200.0 }))
                .flex_shrink(0.0)
        }),
        stack((
            container({
                TextInputBuilder::new()
                    .build_editor(search_editor)
                    .placeholder(|| "Search Settings".to_string())
                    .keyboard_navigable()
                    .style(move |s| {
                        s.width_pct(100.0)
                            .border_radius(10.0)
                            .border(1.0)
                            .border_color(
                                config.get().color(LapceColor::LAPCE_BORDER),
                            )
                            .background(
                                config.get().color(LapceColor::EDITOR_BACKGROUND),
                            )
                    })
                    .request_focus(|| {})
            })
            .style(move |s| s.padding_horiz(content_padding()).padding_vert(16.0)),
            label(|| "No settings match your search. Try a setting name or section.".to_string())
                .style(move |s| s.padding_horiz(content_padding()).padding_vert(16.0)
                    .max_width_pct(100.0).text_overflow(floem::style::TextOverflow::Wrap)
                    .apply_if(!filtered_items_signal.get().is_empty(), |s| s.hide())),
            container({
                scroll({
                    dyn_stack(
                        move || filtered_items_signal.get(),
                        |item| {
                            (
                                item.kind.clone(),
                                item.name.clone(),
                                item.serde_value.clone(),
                            )
                        },
                        move |item| {
                            settings_item_view(
                                editors,
                                view_settings_data.clone(),
                                item,
                            )
                        },
                    )
                    .style(move |s| {
                        s.flex_col()
                            .padding_horiz(content_padding())
                            .min_width_pct(100.0)
                            .max_width(400.0)
                    })
                })
                .scroll_to(move || {
                    let target = settings_section.get().or_else(|| reflow_anchor.get())?;
                    let target = ai_settings_section(&target);
                    section_offsets.get().0.iter().find(|(kind, _)| kind.as_str() == target)
                        .map(|(_, y)| Point::new(0.0, *y))
                })
                .on_resize(move |rect| {
                    let width = rect.width();
                    let old = content_width.get_untracked();
                    if old > 0.0 && (old - width).abs() > 1.0 {
                        // Reflow changes preceding row heights. Start at the
                        // visible section instead of leaving an orphan input.
                        reflow_anchor.set(Some(current_kind.get_untracked()));
                    }
                    content_width.set(width);
                    settings_content_size.set(rect.size());
                })
                .on_scroll(move |rect| {
                    viewport_rect.set(rect);
                })
                .ensure_visible(move || ensure_visible.get())

                .style(|s| s.absolute().size_pct(100.0, 100.0))
            })
            .style(|s| s.width_pct(100.0).flex_grow(1.0).flex_basis(0.0).min_height(0.0)),
        ))
        .style(move |s| {
            s.flex_col()
                .flex_grow(1.0)
                .flex_basis(0.0)
                .min_height(0.0)
                .min_width(0.0)
                .margin(12.0)
                .border_radius(12.0)
                .background(config.get().color(LapceColor::PANEL_BACKGROUND))
        }),
    ))
    .style(move |s| s.absolute().size_pct(100.0, 100.0).apply_if(compact_navigation(), |s| s.flex_col()))
    .on_resize(move |rect| available_width.set(rect.width()))
    .debug_name("Settings")
    .on_cleanup(move || {
        editors.remove(search_editor_id);
    })
}

fn settings_item_view(
    editors: Editors,
    settings_data: SettingsData,
    item: SettingsItem,
) -> impl View + use<> {
    let config = settings_data.common.config;

    let is_ticked = if let SettingsValue::Bool(is_ticked) = &item.value {
        Some(*is_ticked)
    } else {
        None
    };

    let ai_advanced = settings_data.ai_advanced;
    let legacy_connection = item.kind == "ai-autocomplete"
        && matches!(item.field.as_str(), "backend" | "endpoint");
    // One AI section uses the ordinary settings scroll, not a nested viewport.
    let panel = if item.header { header_panel(&item.kind) } else { None };
    let connection_panel = if matches!(panel, Some(HeaderPanel::Ai)) {
        stack((
            label(|| "Chat is the conversation panel. Autocomplete is inline code suggestions. They use separate models; both default to local inference.".to_string())
                .style(|s| s.max_width_pct(100.0).flex_shrink(0.0)
                    .text_overflow(floem::style::TextOverflow::Wrap).padding_vert(12.0)),
            label(move || {
                let c = config.get();
                format!("Current routing: Chat = {}; ghost text = {}. {}", backend_wording(&c.ai_chat.backend), backend_wording(&c.effective_ai_autocomplete().backend), if c.ai_chat.shared_connection { "Shared connection applied." } else { "Legacy choices preserved until Apply shared connection." })
            }).style(|s| s.max_width_pct(100.0).margin_bottom(AI_PANEL_GAP)
                .text_overflow(floem::style::TextOverflow::Wrap)),
            label(move || if ai_advanced.get() {
                "Hide advanced legacy ghost connection".to_string()
            } else {
                "Show advanced legacy ghost connection".to_string()
            }).keyboard_navigable().on_click_stop(move |_| {
                ai_advanced.update(|v| *v = !*v);
            }).style(move |s| ai_button_style(s, config).margin_bottom(AI_PANEL_GAP)),
            label(|| "Restore stored legacy ghost routing (advanced)".to_string())
                .keyboard_navigable().on_click_stop(move |_| {
                    LapceConfig::update_file("ai-chat", "shared-connection", toml_edit::Value::from(false));
                }).style(move |s| ai_button_style(s, config).margin_bottom(AI_PANEL_GAP)
                    .apply_if(!ai_advanced.get(), |s| s.hide())),
            llm_connection_view(settings_data.common.clone()),
            ai_download_view(settings_data.common.clone()),
            curated_models_view(settings_data.common.clone()),
        )).style(|s| s.flex_col().width_pct(100.0).flex_shrink(0.0).gap(AI_PANEL_GAP)).into_any()
    } else if matches!(panel, Some(HeaderPanel::Debug)) {
        debug_connection_view(settings_data.common.clone()).into_any()
    } else if matches!(panel, Some(HeaderPanel::Languages)) {
        crate::php_settings::php_settings_view(settings_data.common.clone()).into_any()
    } else {
        empty().into_any()
    };
    let timer = create_rw_signal(TimerToken::INVALID);
    let validation_message = create_rw_signal(String::new());

    let editor_value = match &item.value {
        SettingsValue::Float(n) => Some(n.to_string()),
        SettingsValue::Integer(n) => Some(n.to_string()),
        SettingsValue::String(s) => Some(s.to_string()),
        SettingsValue::Bool(_) => None,
        SettingsValue::Dropdown(_) => None,
        SettingsValue::Empty => None,
    };

    let view = {
        let item = item.clone();
        move || {
            let cx = Scope::current();
            if let Some(editor_value) = editor_value {
                let text_input_view = TextInputBuilder::new()
                    .value(editor_value)
                    .build(cx, editors, settings_data.common);

                let doc = text_input_view.doc_signal();

                let kind = item.kind.clone();
                let field = item.field.clone();
                let item_value = item.value.clone();
                create_effect(move |last| {
                    let doc = doc.get_untracked();
                    let rev = doc.buffer.with(|b| b.rev());
                    if last.is_none() {
                        return rev;
                    }
                    if last == Some(rev) {
                        return rev;
                    }
                    let kind = kind.clone();
                    let field = field.clone();
                    let buffer = doc.buffer;
                    let item_value = item_value.clone();
                    let token =
                        exec_after(Duration::from_millis(500), move |token| {
                            let Some(timer) = timer.try_get_untracked() else {
                                return;
                            };
                            if timer != token {
                                return;
                            }

                            let value = buffer.with_untracked(|b| b.to_string());
                            // FIXME: Figure out how to block certain keys in inputs and not hate myself
                            let value = value.trim();
                            let value = match &item_value {
                                SettingsValue::Float(_) => {
                                    value.parse::<f64>().ok().filter(|v| v.is_finite()).and_then(|v| {
                                        serde::Serialize::serialize(
                                            &v,
                                            toml_edit::ser::ValueSerializer::new(),
                                        )
                                        .ok()
                                    })
                                }
                                SettingsValue::Integer(_) => {
                                    value.parse::<i64>().ok().and_then(|v| {
                                        serde::Serialize::serialize(
                                            &v,
                                            toml_edit::ser::ValueSerializer::new(),
                                        )
                                        .ok()
                                    })
                                }
                                _ => serde::Serialize::serialize(
                                    &value,
                                    toml_edit::ser::ValueSerializer::new(),
                                )
                                .ok(),
                            };

                            match value {
                                Some(value) => {
                                    if kind == "debug" {
                                        if let Err(error) = DebugConfig::validate_setting(&field, &value) {
                                            validation_message.set(error);
                                            return;
                                        }
                                    }
                                    validation_message.set(if LapceConfig::update_file(&kind, &field, value).is_some() {
                                        String::new()
                                    } else { "Could not save setting. Check file permissions and try again.".into() });
                                }
                                None => validation_message.set(match item_value {
                                    SettingsValue::Integer(_) => "Enter a valid whole number. Previous value is unchanged.".into(),
                                    SettingsValue::Float(_) => "Enter a valid finite number. Previous value is unchanged.".into(),
                                    _ => "Invalid value. Previous value is unchanged.".into(),
                                }),
                            }
                        });
                    timer.set(token);

                    rev
                });

                text_input_view
                    .keyboard_navigable()
                    .style(move |s| {
                        s.width(300.0).max_width_pct(100.0).flex_shrink(0.0).border(1.0).border_radius(10.0).border_color(
                            config.get().color(LapceColor::LAPCE_BORDER),
                        )
                    })
                    .into_any()
            } else if let SettingsValue::Dropdown(dropdown) = &item.value {
                let expanded = create_rw_signal(false);
                let current_value = dropdown
                    .items
                    .get(dropdown.active_index)
                    .or_else(|| dropdown.items.last())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let current_value = create_rw_signal(current_value);

                dropdown_view(
                    &item,
                    current_value,
                    dropdown,
                    expanded,
                    settings_data.common.window_common.size,
                    config,
                    validation_message,
                )
                .into_any()
            } else if item.header {
                label(move || item.kind.clone())
                    .style(move |s| {
                        let config = config.get();
                        s.line_height(2.0)
                            .font_bold()
                            .width_pct(100.0)
                            .padding_horiz(10.0)
                            .font_size(config.ui.font_size() as f32 + 2.0)
                            .background(config.color(LapceColor::PANEL_BACKGROUND))
                    })
                    .into_any()
            } else {
                empty().into_any()
            }
        }
    };

    stack((
        label(move || item.name.clone()).style(move |s| {
            s.font_bold()
                .text_overflow(floem::style::TextOverflow::Wrap)
                .flex_shrink(0.0)
                .min_width(0.0)
                .max_width_pct(100.0)
                .line_height(1.8)
                .font_size(config.get().ui.font_size() as f32 + 1.0)
        }),
        stack((
            label(move || item.description.clone()).style(move |s| {
                s.min_width(0.0)
                    .flex_shrink(0.0)
                    .text_overflow(floem::style::TextOverflow::Wrap)
                    .max_width_pct(100.0)
                    .line_height(1.8)
                    .apply_if(is_ticked.is_some(), |s| {
                        s.margin_left(config.get().ui.font_size() as f32 + 8.0)
                    })
                    .apply_if(item.header, |s| s.hide())
            }),
            if let Some(is_ticked) = is_ticked {
                let checked = create_rw_signal(is_ticked);

                let kind = item.kind.clone();
                let field = item.field.clone();

                container(
                    stack((
                        checkbox(move || checked.get(), config),
                        label(|| " ".to_string()).style(|s| s.line_height(1.8)),
                    ))
                    .style(|s| s.items_center()),
                )
                .keyboard_navigable()
                .on_click_stop(move |_| {
                    checked.update(|checked| {
                        let next = !*checked;
                        if LapceConfig::update_file(&kind, &field, toml_edit::Value::from(next)).is_some() {
                            *checked = next;
                            validation_message.set(String::new());
                        } else {
                            validation_message.set("Could not save setting. Previous value is unchanged.".into());
                        }
                    });
                })
                .style(move |s| {
                    s.absolute().border(1.0).border_color(floem::peniko::Color::TRANSPARENT)
                        .focus_visible(|s| s.border_color(config.get().color(LapceColor::EDITOR_FOCUS)))
                        .cursor(CursorStyle::Pointer)
                        .size_pct(100.0, 100.0)
                        .items_start()
                })
            } else {
                container(empty()).style(|s| s.hide())
            },
        )),
        view().style(move |s| s.apply_if(!item.header, |s| s.margin_top(6.0))),
        label(move || validation_message.get()).style(move |s| {
            s.font_size(config.get().ui.font_size() as f32).max_width_pct(100.0)
                .text_overflow(floem::style::TextOverflow::Wrap)
                .color(config.get().color(LapceColor::LAPCE_ERROR))
                .apply_if(validation_message.get().is_empty(), |s| s.hide())
        }),
        connection_panel,
    ))
    .on_resize(move |rect| {
        if item.header {
            item.pos.set(rect.origin());
        }
        let old_size = item.size.get_untracked();
        let new_size = rect.size();
        if old_size != new_size {
            item.size.set(new_size);
        }
    })
    .style(move |s| {
        let s = if legacy_connection && !ai_advanced.get() {
            s.display(floem::style::Display::None)
        } else {
            s
        };
        // A settings row must retain its measured content height. Shrinking
        // the row in the scroll's column can overlap its heading and input.
        s.flex_col()
            .flex_shrink(0.0)
            .padding_vert(10.0)
            .width_pct(100.0)
            .min_width(0.0)
            .max_width_pct(100.0)
    })
}

pub fn checkbox(
    checked: impl Fn() -> bool + 'static,
    config: ReadSignal<Arc<LapceConfig>>,
) -> impl View {
    const CHECKBOX_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="-2 -2 16 16"><polygon points="5.19,11.83 0.18,7.44 1.82,5.56 4.81,8.17 10,1.25 12,2.75" /></svg>"#;
    let is_checked = create_memo(move |_| checked());
    let svg_str = move || if is_checked.get() { CHECKBOX_SVG } else { "" }.to_string();

    svg(svg_str).style(move |s| {
        let config = config.get();
        let size = config.ui.font_size() as f32;
        let ring = config.color(LapceColor::EDITOR_DIM);
        let fill = config.color(LapceColor::SOURCE_CONTROL_ADDED);
        let tick = config.color(LapceColor::EDITOR_BACKGROUND);

        let s = s
            .min_width(size)
            .size(size, size)
            .border(1.)
            .border_radius(size / 2.0);
        if is_checked.get() {
            s.color(tick).background(fill).border_color(fill)
        } else {
            s.color(ring).border_color(ring)
        }
    })
}

struct BTreeMapVirtualList(BTreeMap<String, String>);

impl VirtualVector<(String, String)> for BTreeMapVirtualList {
    fn total_len(&self) -> usize {
        self.0.len()
    }

    fn slice(
        &mut self,
        range: std::ops::Range<usize>,
    ) -> impl Iterator<Item = (String, String)> {
        Box::new(
            self.0
                .iter()
                .enumerate()
                .filter_map(|(index, (k, v))| {
                    if range.contains(&index) {
                        Some((k.to_string(), v.to_string()))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .into_iter(),
        )
    }
}

fn color_section_list(
    kind: &str,
    header: &str,
    list: impl Fn() -> BTreeMap<String, String> + 'static,
    max_width: Memo<f64>,
    text_height: Memo<f64>,
    editors: Editors,
    common: Rc<CommonData>,
) -> impl View {
    let config = common.config;

    let kind = kind.to_string();
    stack((
        text(header).style(|s| {
            s.margin_top(10)
                .margin_horiz(20)
                .font_bold()
                .line_height(2.0)
        }),
        virtual_stack(
            move || BTreeMapVirtualList(list()),
            move |(key, _)| key.to_owned(),
            move |(key, value)| {
                let cx = Scope::current();
                let text_input_view = TextInputBuilder::new()
                    .value(value.clone())
                    .build(cx, editors, common.clone());
                let doc = text_input_view.doc_signal();

                {
                    let kind = kind.clone();
                    let key = key.clone();
                    let doc = text_input_view.doc_signal();
                    create_effect(move |_| {
                        let doc = doc.get_untracked();
                        let config = config.get();
                        let current = doc.buffer.with_untracked(|b| b.to_string());

                        let value = match kind.as_str() {
                            "base" => config.color_theme.base.get(&key),
                            "ui" => config.color_theme.ui.get(&key),
                            "syntax" => config.color_theme.syntax.get(&key),
                            _ => None,
                        };

                        if let Some(value) = value {
                            if value != &current {
                                doc.reload(Rope::from(value.to_string()), true);
                            }
                        }
                    });
                }

                {
                    let timer = create_rw_signal(TimerToken::INVALID);
                    let kind = kind.clone();
                    let field = key.clone();
                    create_effect(move |last| {
                        let doc = doc.get_untracked();

                        let rev = doc.buffer.with(|b| b.rev());
                        if last.is_none() {
                            return rev;
                        }
                        if last == Some(rev) {
                            return rev;
                        }
                        let kind = kind.clone();
                        let field = field.clone();
                        let buffer = doc.buffer;
                        let token =
                            exec_after(Duration::from_millis(500), move |token| {
                                if let Some(timer) = timer.try_get_untracked() {
                                    if timer == token {
                                        let value =
                                            buffer.with_untracked(|b| b.to_string());

                                        let config = config.get_untracked();
                                        let default = match kind.as_str() {
                                            "base" => config
                                                .default_color_theme()
                                                .base
                                                .get(&field),
                                            "ui" => config
                                                .default_color_theme()
                                                .ui
                                                .get(&field),
                                            "syntax" => config
                                                .default_color_theme()
                                                .syntax
                                                .get(&field),
                                            _ => None,
                                        };

                                        if default != Some(&value) {
                                            let value = serde::Serialize::serialize(
                                                &value,
                                                toml_edit::ser::ValueSerializer::new(
                                                ),
                                            )
                                            .ok();

                                            if let Some(value) = value {
                                                LapceConfig::update_file(
                                                    &format!("color-theme.{kind}"),
                                                    &field,
                                                    value,
                                                );
                                            }
                                        } else {
                                            LapceConfig::reset_setting(
                                                &format!("color-theme.{kind}"),
                                                &field,
                                            );
                                        }
                                    }
                                }
                            });
                        timer.set(token);

                        rev
                    });
                }

                let local_kind = kind.clone();
                let local_key = key.clone();
                stack((
                    text(&key).style(move |s| {
                        s.width(max_width.get()).margin_left(20).margin_right(10)
                    }),
                    text_input_view.keyboard_navigable().style(move |s| {
                        s.width(150.0)
                            .margin_vert(6)
                            .border(1)
                            .border_radius(10)
                            .border_color(
                                config.get().color(LapceColor::LAPCE_BORDER),
                            )
                            .background(
                                config.get().color(LapceColor::EDITOR_BACKGROUND),
                            )
                    }),
                    empty().style(move |s| {
                        let size = text_height.get() + 12.0;
                        let config = config.get();
                        let color = match local_kind.as_str() {
                            "base" => config.color.base.get(&local_key),
                            "ui" => config.color.ui.get(&local_key).copied(),
                            "syntax" => config.color.syntax.get(&local_key).copied(),
                            _ => None,
                        };
                        s.border(1)
                            .border_radius(6)
                            .size(size, size)
                            .margin_left(10)
                            .border_color(config.color(LapceColor::LAPCE_BORDER))
                            .background(color.unwrap_or_else(|| {
                                config.color(LapceColor::EDITOR_FOREGROUND)
                            }))
                    }),
                    {
                        let kind = kind.clone();
                        let key = key.clone();
                        let local_key = key.clone();
                        let local_kind = kind.clone();
                        text("Reset")
                            .on_click_stop(move |_| {
                                LapceConfig::reset_setting(
                                    &format!("color-theme.{local_kind}"),
                                    &local_key,
                                );
                            })
                            .style(move |s| {
                                let doc = doc.get_untracked();
                                let config = config.get();
                                let buffer = doc.buffer;
                                let content = buffer.with(|b| b.to_string());

                                let same = match kind.as_str() {
                                    "base" => {
                                        config.default_color_theme().base.get(&key)
                                            == Some(&content)
                                    }
                                    "ui" => {
                                        config.default_color_theme().ui.get(&key)
                                            == Some(&content)
                                    }
                                    "syntax" => {
                                        config.default_color_theme().syntax.get(&key)
                                            == Some(&content)
                                    }
                                    _ => false,
                                };

                                s.margin_left(10)
                                    .padding(6)
                                    .cursor(CursorStyle::Pointer)
                                    .border(1)
                                    .border_radius(6)
                                    .border_color(
                                        config.color(LapceColor::LAPCE_BORDER),
                                    )
                                    .apply_if(same, |s| s.hide())
                                    .active(|s| {
                                        s.background(
                                            config
                                                .color(LapceColor::PANEL_BACKGROUND),
                                        )
                                    })
                            })
                    },
                ))
                .style(|s| s.items_center())
            },
        )
        .item_size_fixed(move || text_height.get() + 24.0)
        .style(|s| s.flex_col().padding_right(20)),
    ))
    .style(|s| s.flex_col().flex_shrink(0.0))
}

pub fn theme_color_settings_view(
    editors: Editors,
    common: Rc<CommonData>,
) -> impl View {
    let config = common.config;

    let text_height = create_memo(move |_| {
        let mut text_layout = TextLayout::new();
        let config = config.get();
        let family: Vec<FamilyOwned> =
            FamilyOwned::parse_list(&config.ui.font_family).collect();
        let attrs = Attrs::new()
            .family(&family)
            .font_size(config.ui.font_size() as f32);
        let attrs_list = AttrsList::new(attrs);
        text_layout.set_text("W", attrs_list, None);
        text_layout.size().height
    });

    let max_width = create_memo(move |_| {
        let mut text_layout = TextLayout::new();
        let config = config.get();
        let family: Vec<FamilyOwned> =
            FamilyOwned::parse_list(&config.ui.font_family).collect();
        let attrs = Attrs::new()
            .family(&family)
            .font_size(config.ui.font_size() as f32);
        let attrs_list = AttrsList::new(attrs);

        let mut max_width = 0.0;
        for key in config.color_theme.ui.keys() {
            text_layout.set_text(key, attrs_list.clone(), None);
            let width = text_layout.size().width;
            if width > max_width {
                max_width = width;
            }
        }
        for key in config.color_theme.syntax.keys() {
            text_layout.set_text(key, attrs_list.clone(), None);
            let width = text_layout.size().width;
            if width > max_width {
                max_width = width;
            }
        }
        max_width
    });

    let cx = Scope::current();
    let search_editor = editors.make_local(cx, common.clone());
    let search_editor_id = search_editor.id();
    let buffer = search_editor.doc_signal().get_untracked().buffer;

    scroll(
        stack((
            container({
                TextInputBuilder::new()
                    .build_editor(search_editor)
                    .placeholder(|| "Search Settings".to_string())
                    .keyboard_navigable()
                    .style(move |s| {
                        s.width_pct(100.0)
                            .border_radius(10.0)
                            .border(1.0)
                            .border_color(
                                config.get().color(LapceColor::LAPCE_BORDER),
                            )
                            .background(
                                config.get().color(LapceColor::EDITOR_BACKGROUND),
                            )
                    })
                    .request_focus(|| {})
            })
            .style(|s| s.padding_vert(20.0).padding_horiz(20.0)),
            color_section_list(
                "base",
                "Base Colors",
                move || {
                    let filter = buffer.get().text().to_string();
                    config.with(|c| {
                        c.color_theme
                            .base
                            .0
                            .iter()
                            .filter_map(|x| {
                                if x.0.contains(&filter) {
                                    Some((x.0.clone(), x.1.clone()))
                                } else {
                                    None
                                }
                            })
                            .collect::<BTreeMap<String, String>>()
                    })
                },
                max_width,
                text_height,
                editors,
                common.clone(),
            ),
            color_section_list(
                "syntax",
                "Syntax Colors",
                move || {
                    let filter = buffer.get().text().to_string();
                    config.with(|c| {
                        c.color_theme
                            .syntax
                            .iter()
                            .filter_map(|x| {
                                if x.0.contains(&filter) {
                                    Some((x.0.clone(), x.1.clone()))
                                } else {
                                    None
                                }
                            })
                            .collect::<BTreeMap<String, String>>()
                    })
                },
                max_width,
                text_height,
                editors,
                common.clone(),
            ),
            color_section_list(
                "ui",
                "UI Colors",
                move || {
                    let filter = buffer.get().text().to_string();
                    config.with(|c| {
                        c.color_theme
                            .ui
                            .iter()
                            .filter_map(|x| {
                                if x.0.contains(&filter) {
                                    Some((x.0.clone(), x.1.clone()))
                                } else {
                                    None
                                }
                            })
                            .collect::<BTreeMap<String, String>>()
                    })
                },
                max_width,
                text_height,
                editors,
                common.clone(),
            ),
        ))
        .style(|s| s.flex_col()),
    )
    .style(|s| s.absolute().size_full())
    .debug_name("Theme Color Settings")
    .on_cleanup(move || {
        editors.remove(search_editor_id);
    })
}

fn dropdown_view(
    item: &SettingsItem,
    current_value: RwSignal<String>,
    dropdown: &DropdownInfo,
    expanded: RwSignal<bool>,
    window_size: RwSignal<Size>,
    config: ReadSignal<Arc<LapceConfig>>,
    validation_message: RwSignal<String>,
) -> impl View + use<> {
    let window_origin = create_rw_signal(Point::ZERO);
    let size = create_rw_signal(Size::ZERO);
    let overlay_id = create_rw_signal(None);
    let dropdown_input_focus = create_rw_signal(false);
    let dropdown_scroll_focus = create_rw_signal(true);
    let input_id = create_rw_signal(None::<floem::ViewId>);

    {
        let item = item.to_owned();
        let dropdown = dropdown.to_owned();
        create_effect(move |_| {
            if expanded.get() {
                let item = item.clone();
                let dropdown = dropdown.clone();
                let id = add_overlay(Point::ZERO, move |_| {
                    dropdown_scroll(
                        &item.clone(),
                        current_value,
                        &dropdown.clone(),
                        expanded,
                        dropdown_scroll_focus,
                        dropdown_input_focus,
                        window_origin,
                        size,
                        window_size,
                        config,
                        input_id,
                        validation_message,
                    )
                });
                overlay_id.set(Some(id));
            } else if let Some(id) = overlay_id.get_untracked() {
                remove_overlay(id);
                overlay_id.set(None);
            }
        });
    }

    let input = stack((
        label(move || current_value.get()).style(move |s| {
            s.text_ellipsis()
                .width_pct(100.0)
                .padding_horiz(10.0)
                .selectable(false)
        }),
        container(
            svg(move || {
                if expanded.get() {
                    config.get().ui_svg(LapceIcons::CLOSE)
                } else {
                    config.get().ui_svg(LapceIcons::DROPDOWN_ARROW)
                }
            })
            .style(move |s| {
                let config = config.get();
                let size = config.ui.icon_size() as f32;
                s.size(size, size)
                    .color(config.color(LapceColor::LAPCE_ICON_ACTIVE))
            }),
        )
        .style(|s| s.padding_right(4.0)),
    ))
    .on_click_stop(move |_| {
        expanded.update(|expanded| {
            *expanded = !*expanded;
        });
    })
    .on_move(move |point| {
        window_origin.set(point);
        if expanded.get_untracked() {
            expanded.set(false);
        }
    })
    .on_resize(move |rect| {
        size.set(rect.size());
    })
    .style(move |s| {
        s.items_center()
            .cursor(CursorStyle::Pointer)
            .border_color(config.get().color(LapceColor::LAPCE_BORDER))
            .border(1.0)
            .border_radius(10.0)
            .width(250.0).max_width_pct(100.0)
            .focus_visible(|s| s.border_color(config.get().color(LapceColor::EDITOR_FOCUS)))
            .line_height(1.8)
    })
    .keyboard_navigable()
    .on_event_stop(EventListener::FocusGained, move |_| {
        dropdown_input_focus.set(true);
    })
    .on_event_stop(EventListener::FocusLost, move |_| {
        dropdown_input_focus.set(false);
        if expanded.get_untracked() && !dropdown_scroll_focus.get_untracked() {
            expanded.set(false);
        }
    })
    .on_cleanup(move || {
        if let Some(id) = overlay_id.get_untracked() {
            remove_overlay(id);
        }
    });
    input_id.set(Some(input.id()));
    input
}

fn dropdown_next_index(index: usize, len: usize, backwards: bool) -> usize {
    if len == 0 { return 0; }
    if backwards { index.min(len - 1).saturating_sub(1) } else { index.saturating_add(1).min(len - 1) }
}

#[cfg(test)]
mod settings_dropdown_tests {
    use super::dropdown_next_index;
    #[test] fn keyboard_selection_is_bounded_without_underflow_or_overflow() {
        for len in [0,1,4] {
            for index in [0,1,3,usize::MAX] {
                for backwards in [true,false] { assert!(dropdown_next_index(index,len,backwards) < len.max(1)); }
            }
        }
        assert_eq!(dropdown_next_index(2,4,true),1);
        assert_eq!(dropdown_next_index(2,4,false),3);
    }
}

#[allow(clippy::too_many_arguments)]
fn dropdown_scroll(
    item: &SettingsItem,
    current_value: RwSignal<String>,
    dropdown: &DropdownInfo,
    expanded: RwSignal<bool>,
    dropdown_scroll_focus: RwSignal<bool>,
    dropdown_input_focus: RwSignal<bool>,
    window_origin: RwSignal<Point>,
    input_size: RwSignal<Size>,
    window_size: RwSignal<Size>,
    config: ReadSignal<Arc<LapceConfig>>,
    input_id: RwSignal<Option<floem::ViewId>>,
    validation_message: RwSignal<String>,
) -> impl View + use<> {
    dropdown_scroll_focus.set(true);
    let selected = create_rw_signal(dropdown.active_index.min(dropdown.items.len().saturating_sub(1)));
    let row_height = create_rw_signal(28.0_f64);
    // Row rect the scroll keeps visible during keyboard navigation.
    let ensure_row = create_rw_signal(Rect::ZERO);

    let kind = item.kind.clone();
    let field = item.field.clone();
    let view_fn = move |(index, item_string): (usize, String)| {
        let kind = kind.clone();
        let field = field.clone();
        let local_item_string = item_string.clone();
        label(move || local_item_string.clone())
            .on_click_stop(move |_| {
                if LapceConfig::update_file(&kind, &field, toml_edit::Value::from(item_string.as_str())).is_some() {
                    current_value.set(item_string.clone());
                    validation_message.set(String::new());
                } else {
                    validation_message.set("Could not save setting. Previous value is unchanged.".into());
                }
                expanded.set(false);
                if let Some(id) = input_id.get_untracked() { id.request_focus(); }
            })
            .on_resize(move |rect| row_height.set(rect.height()))
            .style(move |s| {
                s.text_ellipsis().padding_horiz(10.0).padding_vert(5.0)
                    .margin_horiz(4.0)
                    .border_radius(6.0)
                    .apply_if(selected.get() == index, |s| s.background(config.get().color(LapceColor::PANEL_CURRENT_BACKGROUND)))
                    .hover(|s| {
                    s.cursor(CursorStyle::Pointer).background(
                        config.get().color(LapceColor::PANEL_HOVERED_BACKGROUND),
                    )
                })
            })
    };

    let items: Vec<_> = dropdown.items.iter().cloned().enumerate().collect();
    let keyboard_items = dropdown.items.clone();
    let keyboard_kind = item.kind.clone();
    let keyboard_field = item.field.clone();

    let scroll_size = create_rw_signal(Size::ZERO);

    create_effect(move |_| {
        let index = selected.get();
        let height = row_height.get();
        ensure_row.set(Rect::new(0.0, index as f64 * height, 10.0, (index + 1) as f64 * height));
    });

    scroll({
        dyn_stack(move || items.clone(), |(index,_)| *index, view_fn)
            .style(|s| s.flex_col().width_pct(100.0).cursor(CursorStyle::Pointer))
    })
    .style(move |s| {
        s.width_pct(100.0)
            .max_height(200.0)
            .set(PropagatePointerWheel, false)
    })
    .ensure_visible(move || ensure_row.get())
    .keyboard_navigable()
    .request_focus(|| {})
    .on_event(EventListener::KeyDown, move |event| {
        use floem::event::{Event, EventPropagation};
        let Event::KeyDown(event) = event else { return EventPropagation::Continue; };
        match &event.key.logical_key {
            Key::Named(NamedKey::ArrowDown) => selected.update(|index| *index = dropdown_next_index(*index,keyboard_items.len(),false)),
            Key::Named(NamedKey::ArrowUp) => selected.update(|index| *index = dropdown_next_index(*index,keyboard_items.len(),true)),
            Key::Named(NamedKey::Home) => selected.set(0),
            Key::Named(NamedKey::End) => selected.set(keyboard_items.len().saturating_sub(1)),
            Key::Named(NamedKey::Enter) | Key::Named(NamedKey::Space) => {
                if let Some(value) = keyboard_items.get(selected.get_untracked()) {
                    if LapceConfig::update_file(&keyboard_kind,&keyboard_field,toml_edit::Value::from(value.as_str())).is_some() {
                        current_value.set(value.clone());
                        validation_message.set(String::new());
                    } else {
                        validation_message.set("Could not save setting. Previous value is unchanged.".into());
                    }
                }
                expanded.set(false);
                if let Some(id) = input_id.get_untracked() { id.request_focus(); }
            }
            Key::Named(NamedKey::Escape) => {
                expanded.set(false);
                if let Some(id) = input_id.get_untracked() { id.request_focus(); }
            }
            _ => return EventPropagation::Continue,
        }
        EventPropagation::Stop
    })
    .on_event_stop(EventListener::FocusGained, move |_| {
        dropdown_scroll_focus.set(true);
    })
    .on_event_stop(EventListener::FocusLost, move |_| {
        dropdown_scroll_focus.set(false);
        if expanded.get_untracked() && !dropdown_input_focus.get_untracked() {
            expanded.set(false);
        }
    })
    .on_event_stop(EventListener::PointerMove, move |_| {})
    .on_event_stop(EventListener::PointerDown, move |_| {})
    .on_resize(move |rect| {
        scroll_size.set(rect.size());
    })
    .style(move |s| {
        let config = config.get();
        let window_origin = window_origin.get();
        let window_size = window_size.get();
        let input_size = input_size.get();
        let scroll_size = scroll_size.get();

        let x = if window_origin.x + scroll_size.width + 5.0 > window_size.width {
            window_size.width - scroll_size.width - 5.0
        } else {
            window_origin.x
        };

        let y = if window_origin.y + input_size.height + scroll_size.height + 4.0
            > window_size.height
        {
            window_origin.y - scroll_size.height - 4.0
        } else {
            window_origin.y + input_size.height + 4.0
        };

        s.width(250.0)
            .line_height(1.8)
            .font_size(config.ui.font_size() as f32)
            .font_family(config.ui.font_family.clone())
            .color(config.color(LapceColor::EDITOR_FOREGROUND))
            .background(config.color(LapceColor::EDITOR_BACKGROUND))
            .class(floem::views::scroll::Handle, |s| {
                s.background(config.color(LapceColor::LAPCE_SCROLL_BAR))
            })
            .border(1)
            .border_radius(10.0)
            .border_color(config.color(LapceColor::LAPCE_BORDER))
            .box_shadow_blur(3.0)
            .box_shadow_color(config.color(LapceColor::LAPCE_DROPDOWN_SHADOW))
            .inset_left(x)
            .inset_top(y)
    })
}

/// Explicit model management lives alongside the AI settings, not a startup fetch.
fn ai_download_view(common: Rc<CommonData>) -> impl View {
    let config = common.config;
    label(|| {
        "Local coding models: download, then Select local model. This does not switch backend or change a remote model. FIM and Chat stay separate.".to_string()
    })
    .style(move |s| {
        s.padding_top(16.0)
            .padding_bottom(12.0)
            .max_width_pct(100.0)
            .text_overflow(floem::style::TextOverflow::Wrap)
            .flex_shrink(0.0)
            .color(config.get().color(LapceColor::EDITOR_FOREGROUND))
    })
}
/// Vertical rhythm of the AI page: gap between page blocks, between blocks
/// inside the connection card, and between a field label and its input.
const AI_PANEL_GAP: f32 = 12.0;
const AI_CARD_GAP: f32 = 14.0;
const AI_FIELD_GAP: f32 = 8.0;

/// User wording for a stored backend id. Any non-local id is a remote lane.
fn backend_wording(backend: &str) -> &'static str {
    if backend == "local" { "Local" } else { "Remote" }
}

/// Connection card status: pending until the saved shared choice matches it.
fn backend_status_label(pending: &str, applied: &str, shared_applied: bool) -> String {
    if shared_applied && backend_wording(pending) == backend_wording(applied) {
        format!("Applied: {}.", backend_wording(pending))
    } else {
        pending_backend_label(pending)
    }
}

fn pending_backend_label(backend: &str) -> String {
    let name = if backend == "local" { "Local" } else { "Remote" };
    format!("Pending backend: {name}. Changes activate only on Apply.")
}

fn local_model_selection_label(backend: &str, selected: bool) -> String {
    match (selected, backend == "local") {
        (true, true) => "Selected local model (local backend active).".into(),
        (true, false) => "Selected for local backend; current backend is remote. Remote model is unchanged.".into(),
        (false, _) => "Not selected for local backend. Selecting does not switch backend or remote model.".into(),
    }
}

#[cfg(test)]
mod model_selection_ui_tests {
    #[test]
    fn legacy_ai_navigation_targets_share_one_section() {
        assert_eq!(super::ai_settings_section("AI Chat"), "AI");
        assert_eq!(super::ai_settings_section("AI Autocomplete"), "AI");
        assert_eq!(super::ai_settings_section("AI"), "AI");
        assert_eq!(super::ai_settings_section("Editor"), "Editor");
    }

    #[test]
    fn ai_spacing_scale_is_ordered() {
        // Block separation uses margins, so it holds even where flex gap does not.
        assert!(super::AI_PANEL_GAP >= 8.0);
        assert!(super::AI_FIELD_GAP < super::AI_PANEL_GAP);
        assert!(super::AI_PANEL_GAP <= super::AI_CARD_GAP);
    }

    #[test]
    fn status_label_clears_once_applied() {
        assert_eq!(super::backend_status_label("ollama", "ollama", true), "Applied: Remote.");
        assert!(super::backend_status_label("ollama", "local", true).starts_with("Pending backend: Remote"));
        assert!(super::backend_status_label("ollama", "ollama", false).starts_with("Pending"));
        assert_eq!(super::backend_wording("openai"), "Remote");
        assert_eq!(super::backend_wording("local"), "Local");
    }

    #[test]
    fn pending_backend_label_uses_user_wording() {
        assert_eq!(super::pending_backend_label("local"), "Pending backend: Local. Changes activate only on Apply.");
        assert!(super::pending_backend_label("ollama").contains("Remote"));
        assert!(!super::pending_backend_label("ollama").contains("ollama"));
    }

    #[test]
    fn labels_do_not_confuse_remote_and_local_selection() {
        assert!(super::local_model_selection_label("local", true).contains("local backend active"));
        assert!(super::local_model_selection_label("ollama", true).contains("current backend is remote"));
        assert!(super::local_model_selection_label("ollama", false).contains("Not selected"));
        assert!(super::local_model_selection_label("local", false).contains("does not switch backend"));
    }
}

fn ai_model_download_view(
    common: Rc<CommonData>,
    entry: &'static lapce_ai::catalog::ModelEntry,
) -> impl View {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        sync::Mutex,
    };
    let state = create_rw_signal("No download started in this view. You can select an existing installation.".to_string());
    let busy = create_rw_signal(false);
    let child = Arc::new(Mutex::new(None::<std::process::Child>));
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let progress = floem::ext_event::create_signal_from_channel(rx);
    create_effect(move |_| {
        if let Some(message) = progress.get() {
            if message.starts_with("Ready")
                || message.starts_with("Error")
                || message == "Cancelled"
            {
                busy.set(false);
            }
            state.set(message);
        }
    });
    let cancel_child = child.clone();
    let cancel_tx = tx.clone();
    let config = common.config;
    stack((
        label(move || entry.label.to_string()).style(|s| s.max_width_pct(100.0)
            .flex_shrink(0.0).font_bold()
            .text_overflow(floem::style::TextOverflow::Wrap)),
        label(move || {
            let config = config.get();
            let effective_ai = config.effective_ai_autocomplete();
            let (backend, selected) = if entry.chat {
                (&config.ai_chat.backend, &config.ai_chat.local_model)
            } else {
                (&effective_ai.backend, &effective_ai.local_model)
            };
            local_model_selection_label(backend, selected == entry.id)
        }).style(|s| s.max_width_pct(100.0).flex_shrink(0.0)
            .text_overflow(floem::style::TextOverflow::Wrap)),
        label(move || state.get()).style(|s| s.max_width_pct(100.0).flex_shrink(0.0)
            .text_overflow(floem::style::TextOverflow::Wrap)),
        label(|| "Download from Hugging Face (explicit network request; no source code upload). Source and licence details: docs/ai-chat.md".to_string())
            .style(move |s| {
                s.max_width_pct(100.0)
                    .text_overflow(floem::style::TextOverflow::Wrap)
                    .flex_shrink(0.0)
                    .color(config.get().color(LapceColor::EDITOR_FOREGROUND))
            }),
        stack((
        label(move || if busy.get() { "Downloading..." } else { "Download model" }.to_string()).on_click_stop(move |_| {
            if busy.get_untracked() {return;}
            busy.set(true);state.set("Starting download...".into());
            let child=child.clone();let tx=tx.clone();
            std::thread::spawn(move || {
                let run=(||->anyhow::Result<()> {
                    let root=lapce_core::directory::Directory::data_local_directory().ok_or_else(||anyhow::anyhow!("No data directory"))?.join("ai-models");
                    let mut process=Command::new(std::env::current_exe()?).arg("--ai-download").arg(root).arg(entry.id).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
                    let output=process.stdout.take().unwrap();*child.lock().unwrap()=Some(process);
                    for line in BufReader::new(output).lines() {
                        let event:lapce_ai::DownloadEvent=serde_json::from_str(&line?)?;
                        let message=match event.state.as_str() {
                            "ready"=>format!("Ready: {}", entry.id),
                            "error"=>format!("Error: {}",event.message),
                            "verifying"=>"Verifying SHA-256...".to_string(),
                            _=>format!("Downloading: {} / {} MB",event.bytes/1_000_000,event.total/1_000_000),
                        };let _=tx.send(message);
                    }
                    if let Some(mut c)=child.lock().unwrap().take() {if !c.wait()?.success() {anyhow::bail!("Download stopped; retry to resume");}}
                    Ok(())
                })();
                if let Err(e)=run {let _=tx.send(format!("Error: {e}"));}
            });
        }).keyboard_navigable().disabled(move || busy.get()).style(move |s| ai_button_style(s, config)),
        label(|| "Select local model".to_string()).on_click_stop(move |_| {
            if busy.get_untracked() { return; }
            let root = lapce_core::directory::Directory::data_local_directory().map(|p| p.join("ai-models"));
            if root.is_none_or(|r| !r.join(format!("installed-{}.json", entry.id)).exists()) {
                state.set("Download this model first".into()); return;
            }
            if LapceConfig::update_file(if entry.chat { "ai-chat" } else { "ai-autocomplete" }, "local-model", toml_edit::Value::from(entry.id)).is_none() {
                state.set("Could not save local model selection".into());
                return;
            }
            state.set("Local model selection saved. Backend and remote model are unchanged.".into());
        }).keyboard_navigable().disabled(move || busy.get()).style(move |s| ai_button_style(s, config)),
        label(||"Cancel download".to_string()).on_click_stop(move |_| {
            if !busy.get_untracked() { return; }
            if let Some(c)=cancel_child.lock().unwrap().as_mut() {let _=c.kill();}
            let _=cancel_tx.send("Cancelled".to_string());
        }).keyboard_navigable().disabled(move || !busy.get()).style(move |s| ai_button_style(s, config)),
        ))
        .style(|s| s.flex_row().flex_wrap(floem::style::FlexWrap::Wrap).gap(8.0)),
    )).style(move |s|s.flex_col().flex_shrink(0.0).gap(8.0).padding_bottom(18.0).font_size(config.get().ui.font_size() as f32))
}

pub(crate) fn ai_button_style(
    s: floem::style::Style,
    config: ReadSignal<Arc<LapceConfig>>,
) -> floem::style::Style {
    s.padding_horiz(12.0)
        .padding_vert(6.0)
        .border(1.0)
        .border_radius(8.0)
        .border_color(config.get().color(LapceColor::LAPCE_BORDER))
        .background(config.get().color(LapceColor::EDITOR_BACKGROUND))
        .cursor(CursorStyle::Pointer)
        .focus_visible(|s| s.border_color(config.get().color(LapceColor::EDITOR_FOCUS)))
        .disabled(|s| s.cursor(CursorStyle::Default).color(config.get().color(LapceColor::LAPCE_ICON_INACTIVE)))
        .hover(|s| {
            s.background(config.get().color(LapceColor::PANEL_HOVERED_BACKGROUND))
        })
        .active(|s| {
            s.background(
                config.get().color(LapceColor::PANEL_HOVERED_ACTIVE_BACKGROUND),
            )
        })
}

fn curated_models_view(common: Rc<CommonData>) -> impl View {
    floem::views::stack_from_iter(
        lapce_ai::catalog::MODELS
            .iter()
            .map(|entry| ai_model_download_view(common.clone(), entry)),
    )
    .style(|s| s.flex_col().flex_shrink(0.0))
}

/// Dedicated secret input: actual key text never enters an editor document,
/// layout, clipboard-copy action, settings search map or Debug config.
fn llm_connection_view(common: Rc<CommonData>) -> impl View {
    use floem::{event::{Event, EventPropagation}, keyboard::{Key, NamedKey, PhysicalKey, KeyCode}, Clipboard};
    let config = common.config;
    let initial = config.get_untracked();
    let backend = create_rw_signal(initial.ai_chat.backend.clone());
    let endpoint = create_rw_signal(initial.ai_chat.endpoint.clone());
    let model = create_rw_signal(initial.ai_chat.model.clone());
    // Debug-only visual fixture: fixed dummy text, never an arbitrary secret.
    // This validates masking pixels only, not keyboard/paste interaction.
    let fixture_key = if cfg!(debug_assertions)
        && std::env::var("LAPCE_UI_FIXTURE").ok().as_deref() == Some("masked-key")
    {
        "dummy-ui-key-not-a-secret".to_string()
    } else {
        String::new()
    };
    let key = create_rw_signal(fixture_key);
    let key_focused = create_rw_signal(false);
    let model_input = floem::views::text_input(model).style(move |s| {
        s.width_pct(100.0).min_width(0.0).flex_shrink(0.0)
            .padding(8.0).border(1.0).border_radius(10.0)
            .border_color(config.get().color(LapceColor::LAPCE_BORDER))
            .focus(|s| s.border_color(config.get().color(LapceColor::EDITOR_FOCUS)))
    });
    let model_id = model_input.id();
    let state = create_rw_signal("Type or paste a key in the masked field above. An empty entry preserves any saved key.".to_string());
    let busy = create_rw_signal(false);
    let credentials_version = create_rw_signal(0u64);
    let probe = create_rw_signal(None::<(String, String, u64, String)>);
    let settings_section_pin = common.settings_section;
    let save_button = label(|| "Apply shared connection to Chat and ghost text".to_string()).on_click_stop(move |_| {
                if busy.get_untracked() { return; }
                let endpoint_value = endpoint.get_untracked();
                if crate::chat::completion_url(&endpoint_value).is_err() || model.get_untracked().trim().is_empty() {
                    state.set("Enter a valid endpoint and model".into()); return;
                }
                let value = key.get_untracked();
                // Empty entry preserves an existing key; deletion is explicit.
                if !value.is_empty() {
                    if let Err(message) = crate::chat_credentials::save(&endpoint_value, &value) {
                        state.set(message); return;
                    }
                }
                credentials_version.update(|v| *v += 1);
                if LapceConfig::apply_shared_ai(&backend.get_untracked(), endpoint_value.trim(), model.get_untracked().trim()).is_none() {
                    state.set("Could not save endpoint/model settings".into()); return;
                }
                key.set(String::new());
                // Applying rewrites AI config, which rebuilds rows and clamps
                // the scroll to the top (Core). Pin the section to AI.
                settings_section_pin.set(Some(ai_settings_section("AI Chat").to_string()));
                state.set("Shared connection applied to Chat and ghost text. Legacy ghost connection remains stored. LAPCE_LLM_API_KEY overrides the saved key if set.".into());
            }).keyboard_navigable()
            .style(move |s| ai_button_style(s, config).focus(|s|
                s.border_color(config.get().color(LapceColor::EDITOR_FOCUS))));
    let save_id = save_button.id();
    let common_focus = common.focus;
    let keyboard_focus = common.keyboard_focus;
    let field = label(move || {
        if key.with(|value| value.is_empty()) {
            if key_focused.get() { "API key entry focused: type or paste (masked)".to_string() }
            else { "Click here, then type or paste API key".to_string() }
        }
        else { "•••••••• (new key, not yet saved)".to_string() }
    }).keyboard_navigable();
    let field_id = field.id();
    let save_button = save_button.on_event(EventListener::KeyDown, move |event| {
        if let Event::KeyDown(event) = event {
            if matches!(event.key.physical_key, PhysicalKey::Code(KeyCode::Tab))
                || matches!(&event.key.logical_key, Key::Named(NamedKey::Tab)) {
                if event.modifiers.contains(Modifiers::SHIFT) {
                    save_id.clear_focus();
                    field_id.request_focus();
                    return EventPropagation::Stop;
                }
            }
        }
        EventPropagation::Continue
    });
    let field = field.on_event_stop(EventListener::PointerDown, move |_| {
            common_focus.set(crate::window_tab::Focus::Workbench);
            keyboard_focus.set(Some(field_id));
            key_focused.set(true);
            field_id.request_focus();
        })
        .on_event_stop(EventListener::FocusGained, move |_| {
            keyboard_focus.set(Some(field_id));
            key_focused.set(true);
        })
        .on_event_stop(EventListener::FocusLost, move |_| {
            key_focused.set(false);
            if keyboard_focus.get_untracked() == Some(field_id) { keyboard_focus.set(None); }
        })
        .on_event(EventListener::KeyDown, move |event| {
            if let Event::KeyDown(event) = event {
                // Harness/platform events may report Tab as a physical key
                // or a control character instead of Named(Tab).
                if matches!(&event.key.logical_key, Key::Named(NamedKey::Tab))
                    || matches!(&event.key.logical_key, Key::Character(text) if text.as_str() == "\t")
                    || matches!(event.key.physical_key, PhysicalKey::Code(KeyCode::Tab))
                {
                    key_focused.set(false);
                    keyboard_focus.set(None);
                    field_id.clear_focus();
                    let target = if event.modifiers.contains(Modifiers::SHIFT) {
                        model_id
                    } else {
                        save_id
                    };
                    target.request_focus();
                    return EventPropagation::Stop;
                }
                // Workbench shortcuts must reach the window dispatcher.
                if event.modifiers.intersects(Modifiers::CONTROL | Modifiers::META)
                    && !matches!(&event.key.logical_key, Key::Character(text) if text.eq_ignore_ascii_case("v")) {
                    key_focused.set(false);
                    keyboard_focus.set(None);
                    return EventPropagation::Continue;
                }
                match &event.key.logical_key {
                    Key::Named(NamedKey::Backspace) => key.update(|value| { value.pop(); }),
                    Key::Named(NamedKey::Escape) => key.set(String::new()),
                    Key::Character(text) if (event.modifiers.contains(Modifiers::CONTROL) || event.modifiers.contains(Modifiers::META)) && text.eq_ignore_ascii_case("v") => {
                        if let Ok(text) = Clipboard::get_contents() {
                            key.update(|value| crate::chat_credentials::append_key(value, text.trim()));
                        }
                    }
                    Key::Character(text) if !event.modifiers.intersects(Modifiers::CONTROL | Modifiers::META | Modifiers::ALT) => {
                        key.update(|value| crate::chat_credentials::append_key(value, text));
                    }
                    _ => {}
                }
            }
            EventPropagation::Stop
        }).style(move |s| s.padding(8.0).border(1.0).border_radius(10.0)
            .max_width_pct(100.0).flex_shrink(0.0)
            .text_overflow(floem::style::TextOverflow::Wrap)
            .border_color(config.get().color(LapceColor::LAPCE_BORDER))
            .focus(|s| s.border_color(config.get().color(LapceColor::EDITOR_FOCUS))));
    let (tx, rx) = std::sync::mpsc::channel::<(String, String, u64, String)>();
    let result = floem::ext_event::create_signal_from_channel(rx);
    create_effect(move |_| {
        if let Some(message) = result.get() { probe.set(Some(message)); busy.set(false); }
    });
    stack((
        label(|| "Shared AI connection".to_string())
            .style(|s| s.font_bold().max_width_pct(100.0)
                .text_overflow(floem::style::TextOverflow::Wrap)),
        label(move || {
            let c = config.get();
            backend_status_label(&backend.get(), &c.ai_chat.backend, c.ai_chat.shared_connection)
        })
            .style(|s| s.max_width_pct(100.0)
                .text_overflow(floem::style::TextOverflow::Wrap)),
        label(|| "Quick setup (changes stay pending until Apply)".to_string())
            .style(|s| s.font_bold().max_width_pct(100.0)
                .text_overflow(floem::style::TextOverflow::Wrap)),
        stack((
            label(|| crate::provider_setup_ui::Setup::LocalCpu.label().to_string())
                .keyboard_navigable().on_click_stop(move |_| {
                    if busy.get_untracked() { return; }
                    let (choice, target, hint) = crate::provider_setup_ui::Setup::LocalCpu.pending();
                    backend.set(choice.into());
                    if let Some(target) = target {
                        endpoint.set(target.into());
                        model.set(String::new());
                        key.set(String::new());
                    }
                    probe.set(None);
                    state.set(hint.into());
                }).style(move |s| ai_button_style(s, config)),
            label(|| crate::provider_setup_ui::Setup::Ollama.label().to_string())
                .keyboard_navigable().on_click_stop(move |_| {
                    if busy.get_untracked() { return; }
                    let (choice, target, hint) = crate::provider_setup_ui::Setup::Ollama.pending();
                    backend.set(choice.into());
                    if let Some(target) = target {
                        endpoint.set(target.into());
                        model.set(String::new());
                        key.set(String::new());
                    }
                    probe.set(None);
                    state.set(hint.into());
                }).style(move |s| ai_button_style(s, config)),
            label(|| crate::provider_setup_ui::Setup::LmStudio.label().to_string())
                .keyboard_navigable().on_click_stop(move |_| {
                    if busy.get_untracked() { return; }
                    let (choice, target, hint) = crate::provider_setup_ui::Setup::LmStudio.pending();
                    backend.set(choice.into());
                    if let Some(target) = target {
                        endpoint.set(target.into());
                        model.set(String::new());
                        key.set(String::new());
                    }
                    probe.set(None);
                    state.set(hint.into());
                }).style(move |s| ai_button_style(s, config)),
        )).style(|s| s.flex_col().width_pct(100.0).gap(AI_FIELD_GAP)),
        label(|| "This computer means where Gravity is running, not an SSH workspace. Setup never installs or starts a model server. A custom endpoint remains editable below. Changing endpoint clears only an unsaved key entry; saved endpoint keys stay separate.".to_string())
            .style(|s| s.max_width_pct(100.0).text_overflow(floem::style::TextOverflow::Wrap)),
        label(move || if backend.get() == "local" {
            "Local (on-device). Click to choose remote.".to_string()
        } else {
            "Remote (opt-in). Click to choose local.".to_string()
        }).keyboard_navigable().on_click_stop(move |_| {
            backend.update(|b| *b = if b == "local" { "ollama".into() } else { "local".into() });
        }).style(move |s| ai_button_style(s, config)),
        label(|| "Applying remote sends Chat context on Send and ghost code context on manual trigger or every enabled typing pause to this endpoint, using the same key. Check ghost model and automatic-trigger controls below before Apply. Local never falls back to remote.".to_string())
            .style(|s| s.max_width_pct(100.0).text_overflow(floem::style::TextOverflow::Wrap)),
        stack((
            label(|| "Endpoint".to_string()),
            floem::views::text_input(endpoint).style(move |s| {
                s.width_pct(100.0).min_width(0.0).flex_shrink(0.0)
                    .padding(8.0).border(1.0).border_radius(10.0)
                    .border_color(config.get().color(LapceColor::LAPCE_BORDER))
            }),
        )).style(|s| s.flex_col().width_pct(100.0).flex_shrink(0.0).gap(AI_FIELD_GAP)),
        stack((
            label(|| "Chat remote model".to_string()),
            model_input,
        )).style(|s| s.flex_col().width_pct(100.0).flex_shrink(0.0).gap(AI_FIELD_GAP)),
        label(|| "API key (masked): paste/type, Backspace deletes last character, Esc clears entry".to_string()),
        field,
        label(move || {
            let _ = credentials_version.get();
            crate::chat_credentials::source_label(
                crate::chat::api_key().is_some(),
                crate::chat_credentials::saved_key_exists(&endpoint.get()),
                crate::chat::build_default_key_available(&endpoint.get()),
            )
        }).style(|s| s.max_width_pct(100.0).flex_shrink(0.0)
            .text_overflow(floem::style::TextOverflow::Wrap)),
        stack((
            save_button,
            label(|| "Remove saved key".to_string()).on_click_stop(move |_| {
                if busy.get_untracked() { return; }
                match crate::chat_credentials::save(&endpoint.get_untracked(), "") {
                    Ok(()) => { credentials_version.update(|v| *v += 1); key.set(String::new()); state.set("Saved key removed; environment/build fallback is unchanged".into()); }
                    Err(message) => state.set(message),
                }
            }).keyboard_navigable().disabled(move || busy.get()).style(move |s| ai_button_style(s, config)),
            label(move || if busy.get() { "Testing..." } else { "Test connection" }.to_string()).on_click_stop(move |_| {
                if busy.get_untracked() { return; }
                if key.with_untracked(|value| !value.is_empty()) { state.set("Save the new key before testing".into()); return; }
                let endpoint = endpoint.get_untracked(); let model = model.get_untracked();
                let version = credentials_version.get_untracked();
                busy.set(true);
                state.set("Connection test uses the current field values, including unsaved endpoint/model edits. No project code is sent.".into());
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let message = crate::chat::test_connection(&endpoint, &model);
                    let _ = tx.send((endpoint, model, version, message));
                });
            }).keyboard_navigable().disabled(move || busy.get()).style(move |s| ai_button_style(s, config)),
        )).style(|s| s.flex_row().flex_wrap(floem::style::FlexWrap::Wrap).gap(8.0)),
        label(move || state.get()).style(|s| s.max_width_pct(100.0).flex_shrink(0.0)
            .text_overflow(floem::style::TextOverflow::Wrap)),
        label(move || {
            if busy.get() { return "Testing connection (up to 20 seconds)...".to_string(); }
            let Some((tested_endpoint, tested_model, version, message)) = probe.get() else {
                return "Connection not tested in this view.".to_string();
            };
            if !crate::chat_credentials::probe_is_current(
                (&tested_endpoint, &tested_model, version),
                (&endpoint.get(), &model.get(), credentials_version.get()),
                key.with(|value| !value.is_empty()),
            ) {
                return "Previous test is out of date. Test again after saving any new key.".to_string();
            }
            format!("{message} (current endpoint/model fields; not proof that settings are saved)")
        }).style(|s| s.max_width_pct(100.0).flex_shrink(0.0)
            .text_overflow(floem::style::TextOverflow::Wrap)),
        label(|| "Test sends a one-token request, which may use provider quota. Saved keys are local plaintext in a private file (0600 on Unix), not encrypted. Never commit that file.".to_string())
            .style(|s| s.max_width_pct(100.0)),
    )).style(move |s| s.flex_col().width_pct(100.0).flex_shrink(0.0).gap(AI_CARD_GAP)
        .padding(12.0).margin_bottom(16.0).border(1.0).border_radius(10.0)
        .border_color(config.get().color(LapceColor::LAPCE_BORDER)))
}


fn debug_connection_view(common: Rc<CommonData>) -> impl View {
    let config = common.config;
    let busy = create_rw_signal(false);
    let status = create_rw_signal(String::from("No connection test run. Settings apply to new sessions."));
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let result = floem::ext_event::create_signal_from_channel(rx);
    create_effect(move |_| {
        if let Some(message) = result.get() { status.set(message); busy.set(false); }
    });
    stack((
        label(|| "PHP / Xdebug uses the existing DAP adapter. Configure PHP xdebug.client_host and xdebug.client_port to reach this listener; an available port is not proof of a PHP handshake.".to_string())
            .style(|s| s.max_width_pct(100.0).text_overflow(floem::style::TextOverflow::Wrap)),
        label(|| "Test Xdebug listener address".to_string()).keyboard_navigable()
            .on_click_stop(move |_| {
                if busy.get_untracked() { return; }
                let options = config.get_untracked().debug.options();
                if let Err(error) = options.validate() { status.set(error); return; }
                let Ok(ip) = options.xdebug_host.parse::<std::net::IpAddr>() else {
                    status.set("Listener test requires a numeric local IP address (for example 127.0.0.1 or ::1). No connection attempted.".into());
                    return;
                };
                busy.set(true);
                status.set("Checking local listener address...".into());
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let address = std::net::SocketAddr::new(ip, options.xdebug_port as u16);
                    let message = match std::net::TcpListener::bind(address) {
                        Ok(listener) => { drop(listener); format!("Listener address {address} is available. Test socket closed. Start a PHP debug session to verify Xdebug connects.") },
                        Err(error) => format!("Cannot listen on {address}: {error}. An active debug session may already own this port."),
                    };
                    let _ = tx.send(message);
                });
            }).style(move |s| ai_button_style(s, config)),
        label(move || status.get()).style(|s| s.max_width_pct(100.0).text_overflow(floem::style::TextOverflow::Wrap)),
        label(|| "Open editor logs".to_string()).keyboard_navigable()
            .on_click_stop(move |_| {
                if let Some(path) = lapce_core::directory::Directory::logs_directory() {
                    crate::window_tab::open_uri(&path);
                }
            }).style(move |s| ai_button_style(s, config)),
        label(|| format!("Editor-process logs and always-on panic/freeze reports (may contain private paths): {}. Separate proxy/DAP/remote logs are not relocated.", lapce_core::directory::Directory::logs_directory().map(|p| p.display().to_string()).unwrap_or_else(|| "unavailable".into())))
            .style(|s| s.max_width_pct(100.0).text_overflow(floem::style::TextOverflow::Wrap)),
    )).style(|s| s.flex_col().gap(10.0).padding_vert(12.0).width_pct(100.0))
}


fn settings_row_kind(section: &str) -> String {
    section.to_lowercase().replace(' ', "-")
}
#[cfg(test)]
mod debug_settings_row_tests {
    #[test]
    fn debug_field_row_uses_persistence_table_kind() {
        assert_eq!(super::settings_row_kind("Debug"), "debug");
        let source = include_str!("settings.rs");
        assert!(source.contains("let kind = settings_row_kind(kind);"));
    }
}
