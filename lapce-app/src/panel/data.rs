use std::{rc::Rc, sync::Arc};

use floem::{
    kurbo::Size,
    reactive::{
        Memo, RwSignal, Scope, SignalGet, SignalUpdate, SignalWith, use_context,
    },
};
use serde::{Deserialize, Serialize};

use super::{
    kind::PanelKind,
    position::{PanelContainerPosition, PanelPosition},
    style::PanelStyle,
};
use crate::{
    db::LapceDb,
    window_tab::{CommonData, Focus},
};

pub type PanelOrder = im::HashMap<PanelPosition, im::Vector<PanelKind>>;

pub fn default_panel_order() -> PanelOrder {
    let mut order = PanelOrder::new();
    order.insert(
        PanelPosition::LeftTop,
        im::vector![
            PanelKind::FileExplorer,
            PanelKind::SourceControl,
            PanelKind::Plugin,
            PanelKind::Debug,
        ],
    );
    order.insert(
        PanelPosition::BottomLeft,
        im::vector![
            PanelKind::Terminal,
            PanelKind::Search,
            PanelKind::Problem,
            PanelKind::CallHierarchy,
            PanelKind::References,
            PanelKind::Implementation,
            PanelKind::AgentPlanning,
        ],
    );
    order.insert(
        PanelPosition::RightTop,
        im::vector![PanelKind::DocumentSymbol, PanelKind::Chat,],
    );

    order
}

/// Add panels that older saved layouts do not list. Shared by a fresh layout
/// and by a restored one, so a restored workspace never opens a right
/// container without the Chat panel in it.
pub fn ensure_core_panels(panels: &mut PanelOrder) {
    restore_debug_panel(panels);
    // Phase-1 layouts omit the plugin panel too.
    if !panels.values().any(|items| items.contains(&PanelKind::Plugin)) {
        panels.entry(PanelPosition::LeftTop).or_default().push_back(PanelKind::Plugin);
    }
    if !panels.values().any(|items| items.contains(&PanelKind::Chat)) {
        panels.entry(PanelPosition::RightTop).or_default().push_back(PanelKind::Chat);
    }
    if !panels.values().any(|items| items.contains(&PanelKind::AgentPlanning)) {
        panels.entry(PanelPosition::BottomLeft).or_default().push_back(PanelKind::AgentPlanning);
    }
}

/// Make restored styles consistent with the panel order: an active index past
/// the end falls back to the last panel, and a position with no panels cannot
/// be shown (it would draw an empty container).
pub fn clamp_styles(
    styles: &mut im::HashMap<PanelPosition, PanelStyle>,
    panels: &PanelOrder,
) {
    for (position, style) in styles.iter_mut() {
        let len = panels.get(position).map(|p| p.len()).unwrap_or(0);
        if len == 0 {
            style.shown = false;
            style.active = 0;
        } else if style.active >= len {
            style.active = len - 1;
        }
    }
}

/// Layouts saved before the right container defaulted to Chat carry
/// active = 0, which is Document Symbol and draws blank without symbols.
/// Move that default-looking state to Chat once on restore. A user who picked
/// Document Symbol on purpose can switch back with its tab; the choice then
/// persists as before (the migration only runs when index 0 is active and the
/// order still lists Document Symbol first).
pub fn prefer_chat_on_right(
    styles: &mut im::HashMap<PanelPosition, PanelStyle>,
    panels: &PanelOrder,
) {
    let Some(order) = panels.get(&PanelPosition::RightTop) else { return };
    let Some(chat) = order.iter().position(|k| *k == PanelKind::Chat) else { return };
    if order.front() != Some(&PanelKind::DocumentSymbol) {
        return;
    }
    if let Some(style) = styles.get_mut(&PanelPosition::RightTop) {
        if style.active == 0 {
            style.active = chat;
        }
    }
}

// Persisted layouts from builds without debugging do not contain this panel.
// Append only when absent: preserve custom placement and active panel indices.
fn restore_debug_panel(panels: &mut PanelOrder) {
    if !panels
        .values()
        .any(|items| items.contains(&PanelKind::Debug))
    {
        panels
            .entry(PanelPosition::LeftTop)
            .or_default()
            .push_back(PanelKind::Debug);
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, Hash, PartialEq, Eq)]
pub enum PanelSection {
    OpenEditor,
    FileExplorer,
    Error,
    Warn,
    Changes,
    StagedChanges,
    Installed,
    Available,
    VsxInstalled,
    VsxSearch,
    Process,
    Variable,
    StackFrame,
    Breakpoint,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PanelSize {
    pub left: f64,
    pub left_split: f64,
    pub bottom: f64,
    pub bottom_split: f64,
    pub right: f64,
    pub right_split: f64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PanelInfo {
    pub panels: PanelOrder,
    pub styles: im::HashMap<PanelPosition, PanelStyle>,
    pub size: PanelSize,
    pub sections: im::HashMap<PanelSection, bool>,
}

#[derive(Clone)]
pub struct PanelData {
    pub panels: RwSignal<PanelOrder>,
    pub styles: RwSignal<im::HashMap<PanelPosition, PanelStyle>>,
    pub size: RwSignal<PanelSize>,
    pub available_size: Memo<Size>,
    pub sections: RwSignal<im::HashMap<PanelSection, RwSignal<bool>>>,
    pub common: Rc<CommonData>,
}

impl PanelData {
    pub fn new(
        cx: Scope,
        panels: im::HashMap<PanelPosition, im::Vector<PanelKind>>,
        available_size: Memo<Size>,
        sections: im::HashMap<PanelSection, bool>,
        common: Rc<CommonData>,
    ) -> Self {
        let mut panels = panels;
        ensure_core_panels(&mut panels);
        let panels = cx.create_rw_signal(panels);

        let mut styles = im::HashMap::new();
        styles.insert(
            PanelPosition::LeftTop,
            PanelStyle {
                active: 0,
                shown: true,
                maximized: false,
            },
        );
        styles.insert(
            PanelPosition::LeftBottom,
            PanelStyle {
                active: 0,
                shown: false,
                maximized: false,
            },
        );
        styles.insert(
            PanelPosition::BottomLeft,
            PanelStyle {
                active: 0,
                shown: true,
                maximized: false,
            },
        );
        styles.insert(
            PanelPosition::BottomRight,
            PanelStyle {
                active: 0,
                shown: false,
                maximized: false,
            },
        );
        styles.insert(
            PanelPosition::RightTop,
            PanelStyle {
                active: 0,
                shown: false,
                maximized: false,
            },
        );
        styles.insert(
            PanelPosition::RightBottom,
            PanelStyle {
                active: 0,
                shown: false,
                maximized: false,
            },
        );
        // A fresh right container opens on Chat, not on its first tab.
        let chat_index = panels.with_untracked(|panels| {
            panels
                .get(&PanelPosition::RightTop)
                .and_then(|order| order.iter().position(|k| *k == PanelKind::Chat))
        });
        if let Some(index) = chat_index {
            if let Some(style) = styles.get_mut(&PanelPosition::RightTop) {
                style.active = index;
            }
        }
        let styles = cx.create_rw_signal(styles);
        let size = cx.create_rw_signal(PanelSize {
            left: 250.0,
            left_split: 0.5,
            bottom: 300.0,
            bottom_split: 0.5,
            right: 300.0,
            right_split: 0.5,
        });
        let sections = cx.create_rw_signal(
            sections
                .into_iter()
                .map(|(key, value)| (key, cx.create_rw_signal(value)))
                .collect(),
        );

        Self {
            panels,
            styles,
            size,
            available_size,
            sections,
            common,
        }
    }

    pub fn panel_info(&self) -> PanelInfo {
        PanelInfo {
            panels: self.panels.get_untracked(),
            styles: self.styles.get_untracked(),
            size: self.size.get_untracked(),
            sections: self
                .sections
                .get_untracked()
                .into_iter()
                .map(|(key, value)| (key, value.get_untracked()))
                .collect(),
        }
    }

    pub fn is_container_shown(
        &self,
        position: &PanelContainerPosition,
        tracked: bool,
    ) -> bool {
        self.is_position_shown(&position.first(), tracked)
            || self.is_position_shown(&position.second(), tracked)
    }

    pub fn is_position_empty(
        &self,
        position: &PanelPosition,
        tracked: bool,
    ) -> bool {
        if tracked {
            self.panels
                .with(|panels| panels.get(position).map(|p| p.is_empty()))
                .unwrap_or(true)
        } else {
            self.panels
                .with_untracked(|panels| panels.get(position).map(|p| p.is_empty()))
                .unwrap_or(true)
        }
    }

    pub fn is_position_shown(
        &self,
        position: &PanelPosition,
        tracked: bool,
    ) -> bool {
        let styles = if tracked {
            self.styles.get()
        } else {
            self.styles.get_untracked()
        };
        styles.get(position).map(|s| s.shown).unwrap_or(false)
    }

    pub fn panel_position(
        &self,
        kind: &PanelKind,
    ) -> Option<(usize, PanelPosition)> {
        self.panels
            .with_untracked(|panels| panel_position(panels, kind))
    }

    pub fn is_panel_visible(&self, kind: &PanelKind) -> bool {
        if let Some((index, position)) = self.panel_position(kind) {
            if let Some(style) = self
                .styles
                .with_untracked(|styles| styles.get(&position).cloned())
            {
                return style.active == index && style.shown;
            }
        }
        false
    }

    pub fn show_panel(&self, kind: &PanelKind) {
        if let Some((index, position)) = self.panel_position(kind) {
            self.styles.update(|styles| {
                if let Some(style) = styles.get_mut(&position) {
                    style.shown = true;
                    style.active = index;
                }
            });
        }
    }

    pub fn hide_panel(&self, kind: &PanelKind) {
        if let Some((_, position)) = self.panel_position(kind) {
            if let Some((active_panel, _)) =
                self.active_panel_at_position(&position, false)
            {
                if &active_panel == kind {
                    self.set_shown(&position, false);
                    let peer_position = position.peer();
                    if let Some(order) = self
                        .panels
                        .with_untracked(|panels| panels.get(&peer_position).cloned())
                    {
                        if order.is_empty() {
                            self.set_shown(&peer_position, false);
                        }
                    }
                }
            }
        }
    }

    /// Get the active panel kind at that position, if any.  
    /// `tracked` decides whether it should track the signal or not.
    pub fn active_panel_at_position(
        &self,
        position: &PanelPosition,
        tracked: bool,
    ) -> Option<(PanelKind, bool)> {
        let style = if tracked {
            self.styles.with(|styles| styles.get(position).cloned())?
        } else {
            self.styles
                .with_untracked(|styles| styles.get(position).cloned())?
        };
        let order = if tracked {
            self.panels.with(|panels| panels.get(position).cloned())?
        } else {
            self.panels
                .with_untracked(|panels| panels.get(position).cloned())?
        };
        order
            .get(style.active)
            .cloned()
            .or_else(|| order.last().cloned())
            .map(|p| (p, style.shown))
    }

    pub fn set_shown(&self, position: &PanelPosition, shown: bool) {
        self.styles.update(|styles| {
            if let Some(style) = styles.get_mut(position) {
                style.shown = shown;
            }
        });
    }

    pub fn toggle_active_maximize(&self) {
        let focus = self.common.focus.get_untracked();
        if let Focus::Panel(kind) = focus {
            if let Some((_, pos)) = self.panel_position(&kind) {
                if pos.is_bottom() {
                    self.toggle_bottom_maximize();
                }
            }
        }
    }

    pub fn toggle_maximize(&self, kind: &PanelKind) {
        if let Some((_, p)) = self.panel_position(kind) {
            if p.is_bottom() {
                self.toggle_bottom_maximize();
            }
        }
    }

    pub fn toggle_bottom_maximize(&self) {
        let maximized = !self.panel_bottom_maximized(false);
        self.styles.update(|styles| {
            if let Some(style) = styles.get_mut(&PanelPosition::BottomLeft) {
                style.maximized = maximized;
            }
            if let Some(style) = styles.get_mut(&PanelPosition::BottomRight) {
                style.maximized = maximized;
            }
        });
    }

    pub fn panel_bottom_maximized(&self, tracked: bool) -> bool {
        let styles = if tracked {
            self.styles.get()
        } else {
            self.styles.get_untracked()
        };
        styles
            .get(&PanelPosition::BottomLeft)
            .map(|p| p.maximized)
            .unwrap_or(false)
            || styles
                .get(&PanelPosition::BottomRight)
                .map(|p| p.maximized)
                .unwrap_or(false)
    }

    pub fn toggle_container_visual(&self, position: &PanelContainerPosition) {
        let is_hidden = !self.is_container_shown(position, false);
        if is_hidden {
            self.styles.update(|styles| {
                let style = styles.entry(position.first()).or_default();
                style.shown = true;
                let style = styles.entry(position.second()).or_default();
                style.shown = true;
            });
        } else {
            if let Some((kind, _)) =
                self.active_panel_at_position(&position.second(), false)
            {
                self.hide_panel(&kind);
            }
            if let Some((kind, _)) =
                self.active_panel_at_position(&position.first(), false)
            {
                self.hide_panel(&kind);
            }
            self.styles.update(|styles| {
                let style = styles.entry(position.first()).or_default();
                style.shown = false;
                let style = styles.entry(position.second()).or_default();
                style.shown = false;
            });
        }
    }

    pub fn move_panel_to_position(&self, kind: PanelKind, position: &PanelPosition) {
        let current_position = self.panel_position(&kind);
        if current_position.as_ref().map(|(_, pos)| pos) == Some(position) {
            return;
        }

        let mut new_index_at_old_position = None;
        let index = self
            .panels
            .try_update(|panels| {
                if let Some((index, current_position)) = current_position {
                    if let Some(panels) = panels.get_mut(&current_position) {
                        panels.remove(index);

                        let max_index = panels.len().saturating_sub(1);
                        if index > max_index {
                            new_index_at_old_position = Some(max_index);
                        }
                    }
                }
                let panels = panels.entry(*position).or_default();
                panels.push_back(kind);
                panels.len() - 1
            })
            .unwrap();
        self.styles.update(|styles| {
            if let Some((_, current_position)) = current_position {
                if let Some(new_index) = new_index_at_old_position {
                    let style = styles.entry(current_position).or_default();
                    style.active = new_index;
                }
            }

            let style = styles.entry(*position).or_default();
            style.active = index;
            style.shown = true;
        });

        let db: Arc<LapceDb> = use_context().unwrap();
        db.save_panel_orders(self.panels.get_untracked());
    }

    pub fn section_open(&self, section: PanelSection) -> RwSignal<bool> {
        let open = self
            .sections
            .with_untracked(|sections| sections.get(&section).cloned());
        if let Some(open) = open {
            return open;
        }

        let open = self.common.scope.create_rw_signal(true);
        self.sections.update(|sections| {
            sections.insert(section, open);
        });
        open
    }
}

pub fn panel_position(
    order: &PanelOrder,
    kind: &PanelKind,
) -> Option<(usize, PanelPosition)> {
    for (pos, panels) in order.iter() {
        let index = panels.iter().position(|k| k == kind);
        if let Some(index) = index {
            return Some((index, *pos));
        }
    }
    None
}

#[cfg(test)]
mod debug_panel_tests {
    use super::*;

    #[test]
    fn agent_planning_restores_once_and_preserves_user_placement() {
        let mut order = PanelOrder::new();
        order.insert(PanelPosition::BottomLeft, im::vector![PanelKind::Terminal]);
        ensure_core_panels(&mut order);
        ensure_core_panels(&mut order);
        assert_eq!(order[&PanelPosition::BottomLeft], im::vector![PanelKind::Terminal, PanelKind::AgentPlanning]);
        order.insert(PanelPosition::RightTop, im::vector![PanelKind::Chat, PanelKind::AgentPlanning]);
        order.insert(PanelPosition::BottomLeft, im::vector![PanelKind::Terminal]);
        ensure_core_panels(&mut order);
        assert_eq!(order[&PanelPosition::RightTop], im::vector![PanelKind::Chat, PanelKind::AgentPlanning]);
        assert_eq!(order[&PanelPosition::BottomLeft], im::vector![PanelKind::Terminal]);
    }

    #[test]
    fn debug_is_in_default_layout() {
        assert_eq!(
            PanelKind::Debug.position(&default_panel_order()).unwrap().1,
            PanelPosition::LeftTop
        );
    }

    #[test]
    fn old_layout_restores_debug_once_without_reordering() {
        let mut panels = PanelOrder::new();
        panels.insert(PanelPosition::LeftTop, im::vector![PanelKind::FileExplorer]);
        restore_debug_panel(&mut panels);
        restore_debug_panel(&mut panels);
        assert_eq!(
            panels[&PanelPosition::LeftTop],
            im::vector![PanelKind::FileExplorer, PanelKind::Debug]
        );
    }

    #[test]
    fn custom_debug_position_is_preserved() {
        let mut panels = PanelOrder::new();
        panels.insert(PanelPosition::RightBottom, im::vector![PanelKind::Debug]);
        let original = panels.clone();
        restore_debug_panel(&mut panels);
        assert_eq!(panels, original);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_layout_without_chat_gets_chat_and_plugin() {
        let mut order = PanelOrder::new();
        order.insert(PanelPosition::LeftTop, im::vector![PanelKind::FileExplorer]);
        order.insert(PanelPosition::RightTop, im::vector![PanelKind::DocumentSymbol]);
        ensure_core_panels(&mut order);
        assert!(order[&PanelPosition::RightTop].contains(&PanelKind::Chat));
        assert!(order[&PanelPosition::LeftTop].contains(&PanelKind::Plugin));
        // Idempotent: a second pass adds nothing.
        let before = order.clone();
        ensure_core_panels(&mut order);
        assert_eq!(order, before);
    }

    #[test]
    fn old_default_right_tab_migrates_to_chat() {
        let mut order = PanelOrder::new();
        order.insert(PanelPosition::RightTop, im::vector![PanelKind::DocumentSymbol, PanelKind::Chat]);
        let mut styles = im::HashMap::new();
        styles.insert(PanelPosition::RightTop, PanelStyle { active: 0, shown: true, maximized: false });
        prefer_chat_on_right(&mut styles, &order);
        assert_eq!(styles[&PanelPosition::RightTop].active, 1);
        // An explicit later choice (active already Chat or another index) is kept.
        styles.get_mut(&PanelPosition::RightTop).unwrap().active = 1;
        prefer_chat_on_right(&mut styles, &order);
        assert_eq!(styles[&PanelPosition::RightTop].active, 1);
        // A custom order that does not start with Document Symbol is untouched.
        let mut custom = PanelOrder::new();
        custom.insert(PanelPosition::RightTop, im::vector![PanelKind::Chat, PanelKind::DocumentSymbol]);
        styles.get_mut(&PanelPosition::RightTop).unwrap().active = 0;
        prefer_chat_on_right(&mut styles, &custom);
        assert_eq!(styles[&PanelPosition::RightTop].active, 0);
    }

    #[test]
    fn clamp_styles_fixes_stale_active_and_empty_positions() {
        let mut order = PanelOrder::new();
        order.insert(PanelPosition::RightTop, im::vector![PanelKind::DocumentSymbol, PanelKind::Chat]);
        let mut styles = im::HashMap::new();
        styles.insert(PanelPosition::RightTop, PanelStyle { active: 7, shown: true, maximized: false });
        styles.insert(PanelPosition::RightBottom, PanelStyle { active: 3, shown: true, maximized: false });
        clamp_styles(&mut styles, &order);
        assert_eq!(styles[&PanelPosition::RightTop].active, 1);
        assert!(styles[&PanelPosition::RightTop].shown);
        assert!(!styles[&PanelPosition::RightBottom].shown);
        assert_eq!(styles[&PanelPosition::RightBottom].active, 0);
    }
}
