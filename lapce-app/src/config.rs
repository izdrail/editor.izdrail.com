use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use ::core::slice;
use floem::{peniko::Color, prelude::palette::css};
use itertools::Itertools;
use lapce_core::directory::Directory;
use lapce_proxy::plugin::find_all_volts;
use lapce_rpc::plugin::VoltID;
use lsp_types::{CompletionItemKind, SymbolKind};
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use serde::Deserialize;
use strum::VariantNames;
use tracing::error;

use self::{
    color::LapceColor,
    color_theme::{ColorThemeConfig, ThemeColor, ThemeColorPreference},
    core::CoreConfig,
    editor::{EditorConfig, SCALE_OR_SIZE_LIMIT, WrapStyle},
    icon::LapceIcons,
    icon_theme::IconThemeConfig,
    svg::SvgStore,
    terminal::TerminalConfig,
    ui::UIConfig,
};
use crate::workspace::{LapceWorkspace, LapceWorkspaceType};

pub mod ai;
pub mod chat;
pub mod color;
pub mod color_theme;
pub mod core;
pub mod debug;
pub mod editor;
pub mod icon;
pub mod icon_theme;
pub mod svg;
pub mod terminal;
pub mod ui;
pub mod watcher;

pub const LOGO: &str = include_str!("../../extra/images/logo.svg");
const DEFAULT_SETTINGS: &str = include_str!("../../defaults/settings.toml");
const DEFAULT_LIGHT_THEME: &str = include_str!("../../defaults/light-theme.toml");
const DEFAULT_DARK_THEME: &str = include_str!("../../defaults/dark-theme.toml");
const DEFAULT_ICON_THEME: &str = include_str!("../../defaults/icon-theme.toml");

static DEFAULT_CONFIG: Lazy<config::Config> = Lazy::new(LapceConfig::default_config);
static DEFAULT_LAPCE_CONFIG: Lazy<LapceConfig> =
    Lazy::new(LapceConfig::default_lapce_config);

static DEFAULT_DARK_THEME_CONFIG: Lazy<config::Config> = Lazy::new(|| {
    config::Config::builder()
        .add_source(config::File::from_str(
            DEFAULT_DARK_THEME,
            config::FileFormat::Toml,
        ))
        .build()
        .unwrap()
});

/// The default theme is the dark theme.
static DEFAULT_DARK_THEME_COLOR_CONFIG: Lazy<ColorThemeConfig> = Lazy::new(|| {
    let (_, theme) =
        LapceConfig::load_color_theme_from_str(DEFAULT_DARK_THEME).unwrap();
    theme.get::<ColorThemeConfig>("color-theme")
    .expect("Failed to load default dark theme. This is likely due to a missing or misnamed field in dark-theme.toml")
});

static DEFAULT_ICON_THEME_CONFIG: Lazy<config::Config> = Lazy::new(|| {
    config::Config::builder()
        .add_source(config::File::from_str(
            DEFAULT_ICON_THEME,
            config::FileFormat::Toml,
        ))
        .build()
        .unwrap()
});
static DEFAULT_ICON_THEME_ICON_CONFIG: Lazy<IconThemeConfig> = Lazy::new(|| {
    DEFAULT_ICON_THEME_CONFIG.get::<IconThemeConfig>("icon-theme")
    .expect("Failed to load default icon theme. This is likely due to a missing or misnamed field in icon-theme.toml")
});

/// Used for creating a `DropdownData` for a setting
#[derive(Debug, Clone)]
pub struct DropdownInfo {
    /// The currently selected item.
    pub active_index: usize,
    pub items: im::Vector<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub struct LapceConfig {
    #[serde(skip)]
    pub id: u64,
    pub core: CoreConfig,
    pub ui: UIConfig,
    pub editor: EditorConfig,
    #[serde(default)]
    pub debug: debug::DebugConfig,
    #[serde(default)]
    pub ai_autocomplete: ai::AiConfig,
    #[serde(default)]
    pub ai_chat: chat::ChatConfig,
    pub terminal: TerminalConfig,
    #[serde(default)]
    pub color_theme: ColorThemeConfig,
    #[serde(default)]
    pub icon_theme: IconThemeConfig,
    #[serde(flatten)]
    pub plugins: HashMap<String, HashMap<String, serde_json::Value>>,
    #[serde(skip)]
    pub color: ThemeColor,
    #[serde(skip)]
    pub available_color_themes: HashMap<String, (String, config::Config)>,
    #[serde(skip)]
    pub available_icon_themes:
        HashMap<String, (String, config::Config, Option<PathBuf>)>,
    // #[serde(skip)]
    // tab_layout_info: Arc<RwLock<HashMap<(FontFamily, usize), f64>>>,
    #[serde(skip)]
    svg_store: Arc<RwLock<SvgStore>>,
    /// A list of the themes that are available. This is primarily for populating
    /// the theme picker, and serves as a cache.
    #[serde(skip)]
    color_theme_list: im::Vector<String>,
    #[serde(skip)]
    icon_theme_list: im::Vector<String>,
    /// The couple names for the wrap style
    #[serde(skip)]
    wrap_style_list: im::Vector<String>,
}

impl LapceConfig {
    pub fn load(
        workspace: &LapceWorkspace,
        disabled_volts: &[VoltID],
        extra_plugin_paths: &[PathBuf],
    ) -> Self {
        let config = Self::merge_config(workspace, None, None);
        let mut lapce_config: LapceConfig = match config.try_deserialize() {
            Ok(config) => config,
            Err(error) => {
                error!("Failed to deserialize configuration file: {error}");
                DEFAULT_LAPCE_CONFIG.clone()
            }
        };

        lapce_config.available_color_themes =
            Self::load_color_themes(disabled_volts, extra_plugin_paths);
        lapce_config.available_icon_themes =
            Self::load_icon_themes(disabled_volts, extra_plugin_paths);
        lapce_config.resolve_theme(workspace);

        lapce_config.color_theme_list = lapce_config
            .available_color_themes
            .values()
            .map(|(name, _)| name.clone())
            .sorted()
            .collect();
        lapce_config.color_theme_list.sort();

        lapce_config.icon_theme_list = lapce_config
            .available_icon_themes
            .values()
            .map(|(name, _, _)| name.clone())
            .sorted()
            .collect();
        lapce_config.icon_theme_list.sort();

        lapce_config.wrap_style_list = im::vector![
            WrapStyle::None.to_string(),
            WrapStyle::EditorWidth.to_string(),
            // TODO: WrapStyle::WrapColumn.to_string(),
            WrapStyle::WrapWidth.to_string()
        ];

        lapce_config.terminal.get_indexed_colors();

        lapce_config
    }

    fn merge_config(
        workspace: &LapceWorkspace,
        color_theme_config: Option<config::Config>,
        icon_theme_config: Option<config::Config>,
    ) -> config::Config {
        let mut config = DEFAULT_CONFIG.clone();

        if let Some(theme) = color_theme_config {
            // TODO: use different color theme basis if the theme declares its color preference
            // differently
            config = config::Config::builder()
                .add_source(config.clone())
                .add_source(DEFAULT_DARK_THEME_CONFIG.clone())
                .add_source(theme)
                .build()
                .unwrap_or_else(|_| config.clone());
        }

        if let Some(theme) = icon_theme_config {
            config = config::Config::builder()
                .add_source(config.clone())
                .add_source(theme)
                .build()
                .unwrap_or_else(|_| config.clone());
        }

        if let Some(path) = Self::settings_file() {
            config = config::Config::builder()
                .add_source(config.clone())
                .add_source(config::File::from(path.as_path()).required(false))
                .build()
                .unwrap_or_else(|_| config.clone());
        }

        match workspace.kind {
            LapceWorkspaceType::Local => {
                if let Some(path) = workspace.path.as_ref() {
                    let path = path.join("./.lapce/settings.toml");
                    config = config::Config::builder()
                        .add_source(config.clone())
                        .add_source(
                            config::File::from(path.as_path()).required(false),
                        )
                        .build()
                        .unwrap_or_else(|_| config.clone());
                }
            }
            LapceWorkspaceType::RemoteSSH(_) => {}
            #[cfg(windows)]
            LapceWorkspaceType::RemoteWSL(_) => {}
        }

        config
    }

    fn update_id(&mut self) {
        self.id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
    }

    fn default_config() -> config::Config {
        config::Config::builder()
            .add_source(config::File::from_str(
                DEFAULT_SETTINGS,
                config::FileFormat::Toml,
            ))
            .build()
            .unwrap()
    }

    fn default_lapce_config() -> LapceConfig {
        let mut default_lapce_config: LapceConfig =
            DEFAULT_CONFIG.clone().try_deserialize().expect("Failed to deserialize default config, this likely indicates a missing or misnamed field in settings.toml");
        default_lapce_config.color_theme = DEFAULT_DARK_THEME_COLOR_CONFIG.clone();
        default_lapce_config.icon_theme = DEFAULT_ICON_THEME_ICON_CONFIG.clone();
        default_lapce_config.resolve_colors(None);
        default_lapce_config
    }

    fn resolve_theme(&mut self, workspace: &LapceWorkspace) {
        let default_lapce_config = DEFAULT_LAPCE_CONFIG.clone();

        let color_theme_config = self
            .available_color_themes
            .get(&self.core.color_theme.to_lowercase())
            .map(|(_, config)| config)
            .unwrap_or(&DEFAULT_DARK_THEME_CONFIG);

        let icon_theme_config = self
            .available_icon_themes
            .get(&self.core.icon_theme.to_lowercase())
            .map(|(_, config, _)| config)
            .unwrap_or(&DEFAULT_ICON_THEME_CONFIG);

        let icon_theme_path = self
            .available_icon_themes
            .get(&self.core.icon_theme.to_lowercase())
            .map(|(_, _, path)| path);

        if let Ok(new) = Self::merge_config(
            workspace,
            Some(color_theme_config.clone()),
            Some(icon_theme_config.clone()),
        )
        .try_deserialize::<LapceConfig>()
        {
            self.core = new.core;
            self.ui = new.ui;
            self.editor = new.editor;
            self.ai_chat = new.ai_chat;
            self.ai_autocomplete = new.ai_autocomplete;
            self.terminal = new.terminal;
            self.terminal.get_indexed_colors();

            self.color_theme = new.color_theme;
            self.icon_theme = new.icon_theme;
            if let Some(icon_theme_path) = icon_theme_path {
                self.icon_theme.path = icon_theme_path.clone().unwrap_or_default();
            }
            self.plugins = new.plugins;
        }
        self.resolve_colors(Some(&default_lapce_config));
        self.update_id();
    }

    fn load_color_themes(
        disabled_volts: &[VoltID],
        extra_plugin_paths: &[PathBuf],
    ) -> HashMap<String, (String, config::Config)> {
        let mut themes = Self::load_local_themes().unwrap_or_default();

        for (key, theme) in
            Self::load_plugin_color_themes(disabled_volts, extra_plugin_paths)
        {
            themes.insert(key, theme);
        }

        let (name, theme) =
            Self::load_color_theme_from_str(DEFAULT_LIGHT_THEME).unwrap();
        themes.insert(name.to_lowercase(), (name, theme));
        let (name, theme) =
            Self::load_color_theme_from_str(DEFAULT_DARK_THEME).unwrap();
        themes.insert(name.to_lowercase(), (name, theme));

        themes
    }

    pub fn default_color_theme(&self) -> &ColorThemeConfig {
        &DEFAULT_DARK_THEME_COLOR_CONFIG
    }

    /// Set the active color theme.
    /// Note that this does not save the config.
    pub fn set_color_theme(&mut self, workspace: &LapceWorkspace, theme: &str) {
        self.core.color_theme = theme.to_string();
        self.resolve_theme(workspace);
    }

    /// Set the active icon theme.  
    /// Note that this does not save the config.
    pub fn set_icon_theme(&mut self, workspace: &LapceWorkspace, theme: &str) {
        self.core.icon_theme = theme.to_string();
        self.resolve_theme(workspace);
    }

    pub fn set_modal(&mut self, _workspace: &LapceWorkspace, modal: bool) {
        self.core.modal = modal;
    }

    /// Get the color by the name from the current theme if it exists
    /// Otherwise, get the color from the base them
    /// # Panics
    /// If the color was not able to be found in either theme, which may be indicative that
    /// it is misspelled or needs to be added to the base-theme.
    pub fn color(&self, name: &str) -> Color {
        match self.color.ui.get(name) {
            Some(c) => *c,
            None => {
                error!("Failed to find key: {name}");
                css::HOT_PINK
            }
        }
    }

    /// Retrieve a color value whose key starts with "style."
    pub fn style_color(&self, name: &str) -> Option<Color> {
        if let Some(c) = self.color.syntax.get(name) {
            return Some(*c);
        }
        // TextMate styles are a space separated scope stack, innermost first.
        // Like VS Code themes, match each scope by its longest dotted prefix.
        if !name.contains('.') && !name.contains(' ') {
            return None;
        }
        for scope in name.split(' ') {
            let mut s = scope;
            loop {
                if let Some(c) = self.color.syntax.get(s) {
                    return Some(*c);
                }
                match s.rfind('.') {
                    Some(i) => s = &s[..i],
                    None => break,
                }
            }
        }
        None
    }

    pub fn completion_color(
        &self,
        kind: Option<CompletionItemKind>,
    ) -> Option<Color> {
        let kind = kind?;
        let theme_str = match kind {
            CompletionItemKind::METHOD => "method",
            CompletionItemKind::FUNCTION => "method",
            CompletionItemKind::ENUM => "enum",
            CompletionItemKind::ENUM_MEMBER => "enum-member",
            CompletionItemKind::CLASS => "class",
            CompletionItemKind::VARIABLE => "field",
            CompletionItemKind::STRUCT => "structure",
            CompletionItemKind::KEYWORD => "keyword",
            CompletionItemKind::CONSTANT => "constant",
            CompletionItemKind::PROPERTY => "property",
            CompletionItemKind::FIELD => "field",
            CompletionItemKind::INTERFACE => "interface",
            CompletionItemKind::SNIPPET => "snippet",
            CompletionItemKind::MODULE => "builtinType",
            _ => "string",
        };

        self.style_color(theme_str)
    }

    fn resolve_colors(&mut self, default_config: Option<&LapceConfig>) {
        self.color.base = self
            .color_theme
            .base
            .resolve(default_config.map(|c| &c.color_theme.base));
        self.color.ui = self
            .color_theme
            .resolve_ui_color(&self.color.base, default_config.map(|c| &c.color.ui));
        self.color.syntax = self.color_theme.resolve_syntax_color(
            &self.color.base,
            default_config.map(|c| &c.color.syntax),
        );

        let fg = self.color(LapceColor::EDITOR_FOREGROUND).to_rgba8();
        let bg = self.color(LapceColor::EDITOR_BACKGROUND).to_rgba8();
        let is_light = fg.r as u32 + fg.g as u32 + fg.b as u32
            > bg.r as u32 + bg.g as u32 + bg.b as u32;
        let high_contrast = self.color_theme.high_contrast.unwrap_or(false);
        self.color.color_preference = match (is_light, high_contrast) {
            (true, true) => ThemeColorPreference::HighContrastLight,
            (false, true) => ThemeColorPreference::HighContrastDark,
            (true, false) => ThemeColorPreference::Light,
            (false, false) => ThemeColorPreference::Dark,
        };
    }

    fn load_local_themes() -> Option<HashMap<String, (String, config::Config)>> {
        let themes_folder = Directory::themes_directory()?;
        let themes: HashMap<String, (String, config::Config)> =
            std::fs::read_dir(themes_folder)
                .ok()?
                .filter_map(|entry| {
                    entry
                        .ok()
                        .and_then(|entry| Self::load_color_theme(&entry.path()))
                })
                .collect();
        Some(themes)
    }

    fn load_color_theme(path: &Path) -> Option<(String, (String, config::Config))> {
        if !path.is_file() {
            return None;
        }
        let config = config::Config::builder()
            .add_source(config::File::from(path))
            .build()
            .ok()?;
        let table = config.get_table("color-theme").ok()?;
        let name = table.get("name")?.to_string();
        Some((name.to_lowercase(), (name, config)))
    }

    /// Load the given theme by its contents.  
    /// Returns `(name, theme fields)`
    fn load_color_theme_from_str(s: &str) -> Option<(String, config::Config)> {
        let config = config::Config::builder()
            .add_source(config::File::from_str(s, config::FileFormat::Toml))
            .build()
            .ok()?;
        let table = config.get_table("color-theme").ok()?;
        let name = table.get("name")?.to_string();
        Some((name, config))
    }

    fn load_icon_themes(
        disabled_volts: &[VoltID],
        extra_plugin_paths: &[PathBuf],
    ) -> HashMap<String, (String, config::Config, Option<PathBuf>)> {
        let mut themes = HashMap::new();

        for (key, (name, theme, path)) in
            Self::load_plugin_icon_themes(disabled_volts, extra_plugin_paths)
        {
            themes.insert(key, (name, theme, Some(path)));
        }

        let (name, theme) =
            Self::load_icon_theme_from_str(DEFAULT_ICON_THEME).unwrap();
        themes.insert(name.to_lowercase(), (name, theme, None));

        themes
    }

    fn load_icon_theme_from_str(s: &str) -> Option<(String, config::Config)> {
        let config = config::Config::builder()
            .add_source(config::File::from_str(s, config::FileFormat::Toml))
            .build()
            .ok()?;
        let table = config.get_table("icon-theme").ok()?;
        let name = table.get("name")?.to_string();
        Some((name, config))
    }

    fn load_plugin_color_themes(
        disabled_volts: &[VoltID],
        extra_plugin_paths: &[PathBuf],
    ) -> HashMap<String, (String, config::Config)> {
        let mut themes: HashMap<String, (String, config::Config)> = HashMap::new();
        for meta in find_all_volts(extra_plugin_paths) {
            if disabled_volts.contains(&meta.id()) {
                continue;
            }
            if let Some(plugin_themes) = meta.color_themes.as_ref() {
                for theme_path in plugin_themes {
                    if let Some((key, theme)) =
                        Self::load_color_theme(&PathBuf::from(theme_path))
                    {
                        themes.insert(key, theme);
                    }
                }
            }
        }
        themes
    }

    fn load_plugin_icon_themes(
        disabled_volts: &[VoltID],
        extra_plugin_paths: &[PathBuf],
    ) -> HashMap<String, (String, config::Config, PathBuf)> {
        let mut themes: HashMap<String, (String, config::Config, PathBuf)> =
            HashMap::new();
        for meta in find_all_volts(extra_plugin_paths) {
            if disabled_volts.contains(&meta.id()) {
                continue;
            }
            if let Some(plugin_themes) = meta.icon_themes.as_ref() {
                for theme_path in plugin_themes {
                    if let Some((key, theme)) =
                        Self::load_icon_theme(&PathBuf::from(theme_path))
                    {
                        themes.insert(key, theme);
                    }
                }
            }
        }
        themes
    }

    fn load_icon_theme(
        path: &Path,
    ) -> Option<(String, (String, config::Config, PathBuf))> {
        if !path.is_file() {
            return None;
        }
        let config = config::Config::builder()
            .add_source(config::File::from(path))
            .build()
            .ok()?;
        let table = config.get_table("icon-theme").ok()?;
        let name = table.get("name")?.to_string();
        Some((
            name.to_lowercase(),
            (name, config, path.parent().unwrap().to_path_buf()),
        ))
    }

    pub fn export_theme(&self) -> String {
        let mut table = toml::value::Table::new();
        let mut theme = self.color_theme.clone();
        theme.name = "".to_string();
        table.insert(
            "color-theme".to_string(),
            toml::Value::try_from(&theme).unwrap(),
        );
        table.insert("ui".to_string(), toml::Value::try_from(&self.ui).unwrap());
        let value = toml::Value::Table(table);
        toml::to_string_pretty(&value).unwrap()
    }

    pub fn settings_file() -> Option<PathBuf> {
        let path = Directory::config_directory()?.join("settings.toml");

        if !path.exists() {
            if let Err(err) = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
            {
                tracing::error!("{:?}", err);
            }
        }

        Some(path)
    }

    pub fn keymaps_file() -> Option<PathBuf> {
        let path = Directory::config_directory()?.join("keymaps.toml");

        if !path.exists() {
            if let Err(err) = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&path)
            {
                tracing::error!("{:?}", err);
            }
        }

        Some(path)
    }

    pub fn ui_svg(&self, icon: &'static str) -> String {
        let svg = self.icon_theme.ui.get(icon).and_then(|path| {
            let path = self.icon_theme.path.join(path);
            self.svg_store.write().get_svg_on_disk(&path)
        });

        svg.unwrap_or_else(|| {
            let name = DEFAULT_ICON_THEME_ICON_CONFIG.ui.get(icon).unwrap();
            self.svg_store.write().get_default_svg(name)
        })
    }

    pub fn files_svg(&self, paths: &[&Path]) -> (String, Option<Color>) {
        let svg = self
            .icon_theme
            .resolve_path_to_icon(paths)
            .and_then(|p| self.svg_store.write().get_svg_on_disk(&p));

        if let Some(svg) = svg {
            let color = if self.icon_theme.use_editor_color.unwrap_or(false) {
                Some(self.color(LapceColor::LAPCE_ICON_ACTIVE))
            } else {
                None
            };
            (svg, color)
        } else {
            // Bundled file-type assets are embedded, not relative disk paths.
            // A valid custom icon above always wins; missing assets use these
            // defaults before the generic file icon.
            let bundled = DEFAULT_ICON_THEME_ICON_CONFIG
                .resolve_path_to_icon(paths)
                .and_then(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned)
                })
                .map(|name| self.svg_store.write().get_default_svg(&name));
            (
                bundled.unwrap_or_else(|| self.ui_svg(LapceIcons::FILE)),
                Some(self.color(LapceColor::LAPCE_ICON_ACTIVE)),
            )
        }
    }

    pub fn file_svg(&self, path: &Path) -> (String, Option<Color>) {
        self.files_svg(slice::from_ref(&path))
    }

    pub fn symbol_svg(&self, kind: &SymbolKind) -> Option<String> {
        let kind_str = match *kind {
            SymbolKind::ARRAY => LapceIcons::SYMBOL_KIND_ARRAY,
            SymbolKind::BOOLEAN => LapceIcons::SYMBOL_KIND_BOOLEAN,
            SymbolKind::CLASS => LapceIcons::SYMBOL_KIND_CLASS,
            SymbolKind::CONSTANT => LapceIcons::SYMBOL_KIND_CONSTANT,
            SymbolKind::ENUM_MEMBER => LapceIcons::SYMBOL_KIND_ENUM_MEMBER,
            SymbolKind::ENUM => LapceIcons::SYMBOL_KIND_ENUM,
            SymbolKind::EVENT => LapceIcons::SYMBOL_KIND_EVENT,
            SymbolKind::FIELD => LapceIcons::SYMBOL_KIND_FIELD,
            SymbolKind::FILE => LapceIcons::SYMBOL_KIND_FILE,
            SymbolKind::INTERFACE => LapceIcons::SYMBOL_KIND_INTERFACE,
            SymbolKind::KEY => LapceIcons::SYMBOL_KIND_KEY,
            SymbolKind::FUNCTION => LapceIcons::SYMBOL_KIND_FUNCTION,
            SymbolKind::METHOD => LapceIcons::SYMBOL_KIND_METHOD,
            SymbolKind::OBJECT => LapceIcons::SYMBOL_KIND_OBJECT,
            SymbolKind::NAMESPACE => LapceIcons::SYMBOL_KIND_NAMESPACE,
            SymbolKind::NUMBER => LapceIcons::SYMBOL_KIND_NUMBER,
            SymbolKind::OPERATOR => LapceIcons::SYMBOL_KIND_OPERATOR,
            SymbolKind::TYPE_PARAMETER => LapceIcons::SYMBOL_KIND_TYPE_PARAMETER,
            SymbolKind::PROPERTY => LapceIcons::SYMBOL_KIND_PROPERTY,
            SymbolKind::STRING => LapceIcons::SYMBOL_KIND_STRING,
            SymbolKind::STRUCT => LapceIcons::SYMBOL_KIND_STRUCT,
            SymbolKind::VARIABLE => LapceIcons::SYMBOL_KIND_VARIABLE,
            _ => return None,
        };

        Some(self.ui_svg(kind_str))
    }

    pub fn symbol_color(&self, kind: &SymbolKind) -> Option<Color> {
        let theme_str = match *kind {
            SymbolKind::METHOD => "method",
            SymbolKind::FUNCTION => "method",
            SymbolKind::ENUM => "enum",
            SymbolKind::ENUM_MEMBER => "enum-member",
            SymbolKind::CLASS => "class",
            SymbolKind::VARIABLE => "field",
            SymbolKind::STRUCT => "structure",
            SymbolKind::CONSTANT => "constant",
            SymbolKind::PROPERTY => "property",
            SymbolKind::FIELD => "field",
            SymbolKind::INTERFACE => "interface",
            SymbolKind::ARRAY => "",
            SymbolKind::BOOLEAN => "",
            SymbolKind::EVENT => "",
            SymbolKind::FILE => "",
            SymbolKind::KEY => "",
            SymbolKind::OBJECT => "",
            SymbolKind::NAMESPACE => "",
            SymbolKind::NUMBER => "number",
            SymbolKind::OPERATOR => "",
            SymbolKind::TYPE_PARAMETER => "",
            SymbolKind::STRING => "string",
            _ => return None,
        };

        self.style_color(theme_str)
    }

    pub fn logo_svg(&self) -> String {
        self.svg_store.read().logo_svg()
    }

    /// List of the color themes that are available by their display names.
    pub fn color_theme_list(&self) -> im::Vector<String> {
        self.color_theme_list.clone()
    }

    /// List of the icon themes that are available by their display names.
    pub fn icon_theme_list(&self) -> im::Vector<String> {
        self.icon_theme_list.clone()
    }

    pub fn terminal_font_family(&self) -> &str {
        if self.terminal.font_family.is_empty() {
            self.editor.font_family.as_str()
        } else {
            self.terminal.font_family.as_str()
        }
    }

    pub fn terminal_font_size(&self) -> usize {
        if self.terminal.font_size > 0 {
            self.terminal.font_size
        } else {
            self.editor.font_size()
        }
    }

    pub fn terminal_line_height(&self) -> usize {
        let font_size = self.terminal_font_size();

        if self.terminal.line_height > 0.0 {
            let line_height = if self.terminal.line_height < SCALE_OR_SIZE_LIMIT {
                self.terminal.line_height * font_size as f64
            } else {
                self.terminal.line_height
            };

            // Prevent overlapping lines
            (line_height.round() as usize).max(font_size)
        } else {
            self.editor.line_height()
        }
    }

    pub fn terminal_get_color(
        &self,
        color: &alacritty_terminal::vte::ansi::Color,
        colors: &alacritty_terminal::term::color::Colors,
    ) -> Color {
        match color {
            alacritty_terminal::vte::ansi::Color::Named(color) => {
                self.terminal_get_named_color(color)
            }
            alacritty_terminal::vte::ansi::Color::Spec(rgb) => {
                Color::from_rgb8(rgb.r, rgb.g, rgb.b)
            }
            alacritty_terminal::vte::ansi::Color::Indexed(index) => {
                if let Some(rgb) = colors[*index as usize] {
                    return Color::from_rgb8(rgb.r, rgb.g, rgb.b);
                }
                const NAMED_COLORS: [alacritty_terminal::vte::ansi::NamedColor; 16] = [
                    alacritty_terminal::vte::ansi::NamedColor::Black,
                    alacritty_terminal::vte::ansi::NamedColor::Red,
                    alacritty_terminal::vte::ansi::NamedColor::Green,
                    alacritty_terminal::vte::ansi::NamedColor::Yellow,
                    alacritty_terminal::vte::ansi::NamedColor::Blue,
                    alacritty_terminal::vte::ansi::NamedColor::Magenta,
                    alacritty_terminal::vte::ansi::NamedColor::Cyan,
                    alacritty_terminal::vte::ansi::NamedColor::White,
                    alacritty_terminal::vte::ansi::NamedColor::BrightBlack,
                    alacritty_terminal::vte::ansi::NamedColor::BrightRed,
                    alacritty_terminal::vte::ansi::NamedColor::BrightGreen,
                    alacritty_terminal::vte::ansi::NamedColor::BrightYellow,
                    alacritty_terminal::vte::ansi::NamedColor::BrightBlue,
                    alacritty_terminal::vte::ansi::NamedColor::BrightMagenta,
                    alacritty_terminal::vte::ansi::NamedColor::BrightCyan,
                    alacritty_terminal::vte::ansi::NamedColor::BrightWhite,
                ];
                if (*index as usize) < NAMED_COLORS.len() {
                    self.terminal_get_named_color(&NAMED_COLORS[*index as usize])
                } else {
                    self.terminal.indexed_colors.get(index).cloned().unwrap()
                }
            }
        }
    }

    fn terminal_get_named_color(
        &self,
        color: &alacritty_terminal::vte::ansi::NamedColor,
    ) -> Color {
        let (color, alpha) = match color {
            alacritty_terminal::vte::ansi::NamedColor::Cursor => {
                (LapceColor::TERMINAL_CURSOR, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::Foreground => {
                (LapceColor::TERMINAL_FOREGROUND, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::Background => {
                (LapceColor::TERMINAL_BACKGROUND, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::Blue => {
                (LapceColor::TERMINAL_BLUE, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::Green => {
                (LapceColor::TERMINAL_GREEN, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::Yellow => {
                (LapceColor::TERMINAL_YELLOW, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::Red => {
                (LapceColor::TERMINAL_RED, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::White => {
                (LapceColor::TERMINAL_WHITE, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::Black => {
                (LapceColor::TERMINAL_BLACK, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::Cyan => {
                (LapceColor::TERMINAL_CYAN, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::Magenta => {
                (LapceColor::TERMINAL_MAGENTA, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::BrightBlue => {
                (LapceColor::TERMINAL_BRIGHT_BLUE, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::BrightGreen => {
                (LapceColor::TERMINAL_BRIGHT_GREEN, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::BrightYellow => {
                (LapceColor::TERMINAL_BRIGHT_YELLOW, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::BrightRed => {
                (LapceColor::TERMINAL_BRIGHT_RED, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::BrightWhite => {
                (LapceColor::TERMINAL_BRIGHT_WHITE, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::BrightBlack => {
                (LapceColor::TERMINAL_BRIGHT_BLACK, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::BrightCyan => {
                (LapceColor::TERMINAL_BRIGHT_CYAN, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::BrightMagenta => {
                (LapceColor::TERMINAL_BRIGHT_MAGENTA, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::BrightForeground => {
                (LapceColor::TERMINAL_FOREGROUND, 1.0)
            }
            alacritty_terminal::vte::ansi::NamedColor::DimBlack => {
                (LapceColor::TERMINAL_BLACK, 0.66)
            }
            alacritty_terminal::vte::ansi::NamedColor::DimRed => {
                (LapceColor::TERMINAL_RED, 0.66)
            }
            alacritty_terminal::vte::ansi::NamedColor::DimGreen => {
                (LapceColor::TERMINAL_GREEN, 0.66)
            }
            alacritty_terminal::vte::ansi::NamedColor::DimYellow => {
                (LapceColor::TERMINAL_YELLOW, 0.66)
            }
            alacritty_terminal::vte::ansi::NamedColor::DimBlue => {
                (LapceColor::TERMINAL_BLUE, 0.66)
            }
            alacritty_terminal::vte::ansi::NamedColor::DimMagenta => {
                (LapceColor::TERMINAL_MAGENTA, 0.66)
            }
            alacritty_terminal::vte::ansi::NamedColor::DimCyan => {
                (LapceColor::TERMINAL_CYAN, 0.66)
            }
            alacritty_terminal::vte::ansi::NamedColor::DimWhite => {
                (LapceColor::TERMINAL_WHITE, 0.66)
            }
            alacritty_terminal::vte::ansi::NamedColor::DimForeground => {
                (LapceColor::TERMINAL_FOREGROUND, 0.66)
            }
        };
        self.color(color).multiply_alpha(alpha)
    }

    /// Get the dropdown information for the specific setting, used for the settings UI.
    /// This should aim to efficiently return the data, because it is used to determine whether to
    /// update the dropdown items.
    pub fn get_dropdown_info(&self, kind: &str, key: &str) -> Option<DropdownInfo> {
        match (kind, key) {
            ("editor", "lexer") => Some(DropdownInfo {
                active_index: usize::from(self.editor.lexer == editor::Lexer::Lexilla),
                items: im::vector!["logos".into(), "lexilla".into()],
            }),
            ("ai autocomplete" | "ai-autocomplete", "backend") => Some(DropdownInfo {
                active_index: usize::from(self.ai_autocomplete.backend == "ollama"),
                items: im::vector!["local".into(), "ollama".into()],
            }),
            ("ai chat" | "ai-chat", "backend") => Some(DropdownInfo {
                active_index: usize::from(self.ai_chat.backend == "ollama"),
                items: im::vector!["local".into(), "ollama".into()],
            }),
            ("ai chat" | "ai-chat", "local-model")
            | ("ai autocomplete" | "ai-autocomplete", "local-model") => {
                let chat = kind == "ai chat" || kind == "ai-chat";
                let selected = if chat {
                    &self.ai_chat.local_model
                } else {
                    &self.ai_autocomplete.local_model
                };
                let items: im::Vector<String> = lapce_ai::catalog::MODELS
                    .iter()
                    .filter(|m| m.chat == chat)
                    .map(|m| m.id.to_string())
                    .collect();
                Some(DropdownInfo {
                    active_index: items
                        .iter()
                        .position(|id| id == selected)
                        .unwrap_or(0),
                    items,
                })
            }
            ("core", "keymap-preset") => Some(DropdownInfo {
                active_index: crate::keypress::presets::NAMES
                    .iter()
                    .position(|name| *name == self.core.keymap_preset)
                    .unwrap_or(0),
                items: crate::keypress::presets::NAMES
                    .iter()
                    .map(|name| name.to_string())
                    .collect(),
            }),
            ("core", "color-theme") => Some(DropdownInfo {
                active_index: self
                    .color_theme_list
                    .iter()
                    .position(|s| s == &self.color_theme.name)
                    .unwrap_or(0),
                items: self.color_theme_list.clone(),
            }),
            ("core", "icon-theme") => Some(DropdownInfo {
                active_index: self
                    .icon_theme_list
                    .iter()
                    .position(|s| s == &self.icon_theme.name)
                    .unwrap_or(0),
                items: self.icon_theme_list.clone(),
            }),
            ("editor", "wrap-style") => Some(DropdownInfo {
                // TODO: it would be better to have the text not be the default kebab-case when
                // displayed in settings, but we would need to map back from the dropdown's value
                // or index.
                active_index: self
                    .wrap_style_list
                    .iter()
                    .flat_map(|w| WrapStyle::try_from_str(w))
                    .position(|w| w == self.editor.wrap_style)
                    .unwrap_or(0),
                items: self.wrap_style_list.clone(),
            }),
            ("ui", "tab-close-button") => Some(DropdownInfo {
                active_index: self.ui.tab_close_button as usize,
                items: ui::TabCloseButton::VARIANTS
                    .iter()
                    .map(|s| s.to_string())
                    .sorted()
                    .collect(),
            }),
            ("ui", "tab-separator-height") => Some(DropdownInfo {
                active_index: self.ui.tab_separator_height as usize,
                items: ui::TabSeparatorHeight::VARIANTS
                    .iter()
                    .map(|s| s.to_string())
                    .sorted()
                    .collect(),
            }),
            ("terminal", "default-profile") => Some(DropdownInfo {
                active_index: self
                    .terminal
                    .profiles
                    .iter()
                    .position(|(profile_name, _)| {
                        profile_name
                            == self
                                .terminal
                                .default_profile
                                .get(std::env::consts::OS)
                                .unwrap_or(&String::from("default"))
                    })
                    .unwrap_or(0),
                items: self.terminal.profiles.clone().into_keys().collect(),
            }),
            ("ai chat" | "ai-chat", "endpoint")
            | ("ai autocomplete" | "ai-autocomplete", "endpoint") => {
                // Endpoints Stefan runs (both speak the OpenAI /v1
                // wire format the ollama backend uses).
                // llm.izdrail.com is his gateway - the default
                // (Stefan 2026-10-19): ~197 models, `auto` routing,
                // set LAPCE_LLM_API_KEY (it rejects key-less calls
                // with a validated 401; Ollama emulation disabled).
                // ai.izdrail.com is his key-less Ollama, kept
                // selectable. freellm.izdrail.com is not his address
                // and 503s on every path - removed. A custom endpoint
                // stays selectable.
                let chat = kind == "ai chat" || kind == "ai-chat";
                let selected = if chat {
                    &self.ai_chat.endpoint
                } else {
                    &self.ai_autocomplete.endpoint
                };
                let mut items: im::Vector<String> = im::vector![
                    "https://llm.izdrail.com".to_string(),
                    "https://ai.izdrail.com".to_string(),
                ];
                let active_index = match items.iter().position(|u| u == selected)
                {
                    Some(i) => i,
                    None => {
                        items.push_back(selected.clone());
                        items.len() - 1
                    }
                };
                Some(DropdownInfo { active_index, items })
            }
            _ => None,
        }
    }

    /// Preserve legacy choices until the user explicitly applies shared routing.
    pub fn effective_ai_autocomplete(&self) -> ai::AiConfig {
        let mut ai = self.ai_autocomplete.clone();
        if self.ai_chat.shared_connection {
            ai.backend = if self.ai_chat.backend == "ollama" {
                "openai".into()
            } else {
                "local".into()
            };
            ai.endpoint = self.ai_chat.endpoint.clone();
        } else if ai.backend != "ollama" {
            // Before shared routing existed every unknown string used local.
            // A stored value named like our new internal lane is not consent.
            ai.backend = "local".into();
        }
        ai
    }

    /// Save one shared routing decision in one file write, not separate table edits.
    pub fn apply_shared_ai(backend: &str, endpoint: &str, model: &str) -> Option<()> {
        if !["local", "ollama"].contains(&backend) { return None; }
        let mut document = Self::get_file_table().unwrap_or_default();
        if !document.as_table().contains_key("ai-chat") {
            document["ai-chat"] = toml_edit::Item::Table(toml_edit::Table::default());
        }
        let table = document.get_mut("ai-chat")?.as_table_mut()?;
        table.insert("backend", toml_edit::value(backend));
        table.insert("endpoint", toml_edit::value(endpoint));
        table.insert("model", toml_edit::value(model));
        table.insert("shared-connection", toml_edit::value(true));
        std::fs::write(Self::settings_file()?, document.to_string()).ok()?;
        Some(())
    }

    fn get_file_table() -> Option<toml_edit::Document> {
        let path = Self::settings_file()?;
        let content = std::fs::read_to_string(path).ok()?;
        let document: toml_edit::Document = content.parse().ok()?;
        Some(document)
    }

    pub fn reset_setting(parent: &str, key: &str) -> Option<()> {
        let mut main_table = Self::get_file_table().unwrap_or_default();

        // Find the container table
        let mut table = main_table.as_table_mut();
        for key in parent.split('.') {
            if !table.contains_key(key) {
                table.insert(
                    key,
                    toml_edit::Item::Table(toml_edit::Table::default()),
                );
            }
            table = table.get_mut(key)?.as_table_mut()?;
        }

        table.remove(key);

        // Store
        let path = Self::settings_file()?;
        std::fs::write(path, main_table.to_string().as_bytes()).ok()?;

        Some(())
    }

    /// Update the config file with the given edit.  
    /// This should be called whenever the configuration is changed, so that it is persisted.
    /// Commit the dialog's staged fields together. Keep unrelated values and
    /// refuse to overwrite an invalid or unreadable settings file.
    pub(crate) fn apply_dialog_values(
        changes: impl IntoIterator<Item = ((&'static str, &'static str), toml_edit::Value)>,
    ) -> Result<(), String> {
        use std::io::Write;
        let path = Self::settings_file().ok_or("Settings path unavailable.")?;
        if std::fs::symlink_metadata(&path).map_err(|_| "Could not read Settings metadata.")?.is_symlink() {
            return Err("Edit linked Settings through All Settings.".into());
        }
        let mut document = Self::get_file_table().ok_or("Could not read a valid Settings file.")?;
        for ((section, key), value) in changes {
            let table = document.as_table_mut();
            if !table.contains_key(section) {
                table.insert(section, toml_edit::Item::Table(toml_edit::Table::default()));
            }
            let table = table.get_mut(section).and_then(toml_edit::Item::as_table_mut)
                .ok_or("A Settings section is not a table.")?;
            table.insert(key, toml_edit::Item::Value(value));
        }
        let dir = path.parent().ok_or("Settings folder unavailable.")?;
        let mut staged = tempfile::NamedTempFile::new_in(dir).map_err(|_| "Could not stage Settings changes.")?;
        staged.write_all(document.to_string().as_bytes()).map_err(|_| "Could not write Settings changes.")?;
        staged.as_file().sync_all().map_err(|_| "Could not flush Settings changes.")?;
        staged.persist(&path).map_err(|_| "Could not replace the Settings file.")?;
        Ok(())
    }

    pub fn update_file(
        parent: &str,
        key: &str,
        value: toml_edit::Value,
    ) -> Option<()> {
        if parent == "debug" { debug::DebugConfig::validate_setting(key, &value).ok()?; }
        // TODO: This is a hack to fix the fact that terminal default profile is saved in a
        // different manner than other fields. As it is per-operating-system.
        // Thus we have to instead set the terminal.default-profile.{OS}
        // It would be better to not need a special hack.
        let (parent, key) = if parent == "terminal" && key == "default-profile" {
            ("terminal.default-profile", std::env::consts::OS)
        } else {
            (parent, key)
        };

        let mut main_table = Self::get_file_table().unwrap_or_default();

        // Find the container table
        let mut table = main_table.as_table_mut();
        for key in parent.split('.') {
            if !table.contains_key(key) {
                table.insert(
                    key,
                    toml_edit::Item::Table(toml_edit::Table::default()),
                );
            }
            table = table.get_mut(key)?.as_table_mut()?;
        }

        // Update key
        table.insert(key, toml_edit::Item::Value(value));

        // Store
        let path = Self::settings_file()?;
        std::fs::write(path, main_table.to_string().as_bytes()).ok()?;

        Some(())
    }
}

#[cfg(test)]
mod data_theme_tests {
    use super::*;
    #[test]
    fn data_package_loads_via_existing_plugin_theme_loader() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("volt.toml"), "name = 'test'\nauthor = 'test'\nversion = '1'\ndisplay-name = 'Test'\ndescription = 'Test'\ncolor-themes = ['theme.toml']\nicon-themes = ['icons.toml']\n").unwrap();
        std::fs::write(dir.path().join("theme.toml"), "[color-theme]\nname = 'Installed Test Color'\n[color-theme.base]\nblack = '#000000'\n").unwrap();
        std::fs::write(dir.path().join("icons.toml"), "[icon-theme]\nname = 'Installed Test Icons'\n[icon-theme.ui]\nfile = 'file.svg'\n").unwrap();
        std::fs::write(
            dir.path().join("file.svg"),
            "<svg xmlns='http://www.w3.org/2000/svg'/>",
        )
        .unwrap();
        let extra = vec![dir.path().to_path_buf()];
        let color = LapceConfig::load_plugin_color_themes(&[], &extra);
        assert!(color.contains_key("installed test color"));
        let icons = LapceConfig::load_plugin_icon_themes(&[], &extra);
        assert!(icons.contains_key("installed test icons"));
        let meta = lapce_proxy::plugin::load_volt(dir.path()).unwrap();
        assert!(
            !LapceConfig::load_plugin_color_themes(&[meta.id()], &extra)
                .contains_key("installed test color")
        );
    }
}

#[cfg(test)]
mod endpoint_dropdown_tests {
    use super::*;

    #[test]
    fn ai_endpoints_are_dropdown_selectable() {
        let config = LapceConfig::default();
        // Both kinds offer both presets...
        for kind in ["ai chat", "ai autocomplete"] {
            let info = config.get_dropdown_info(kind, "endpoint").unwrap();
            let got: Vec<&str> =
                info.items.iter().map(|s| s.as_str()).collect();
            assert_eq!(
                got,
                [
                    "https://llm.izdrail.com",
                    "https://ai.izdrail.com",
                ],
                "{kind}"
            );
        }
        // ...but the lanes default differently: chat talks to the
        // gateway (index 0) while ghost text keeps the key-less
        // Ollama (index 1) so a typing pause never needs a key.
        let info = config.get_dropdown_info("ai chat", "endpoint").unwrap();
        assert_eq!(info.active_index, 0);
        let info = config
            .get_dropdown_info("ai autocomplete", "endpoint")
            .unwrap();
        assert_eq!(info.active_index, 1);
        // A custom endpoint stays selectable instead of being dropped.
        let mut config = LapceConfig::default();
        config.ai_chat.endpoint = "https://selfhost.example".into();
        let info = config.get_dropdown_info("ai chat", "endpoint").unwrap();
        assert_eq!(info.active_index, 2);
        assert_eq!(
            info.items.iter().last().map(|s| s.as_str()),
            Some("https://selfhost.example")
        );
        // The key-less Ollama selected -> index 1.
        config.ai_chat.endpoint = "https://ai.izdrail.com".into();
        let info = config.get_dropdown_info("ai chat", "endpoint").unwrap();
        assert_eq!(info.active_index, 1);
        assert_eq!(info.items.len(), 2);
    }
}

#[cfg(test)]
mod real_data_theme_smoke {
    use super::*;
    #[test]
    #[ignore = "explicit real-registry install/load smoke test"]
    fn downloaded_packages_load_in_app_config() {
        let path = PathBuf::from(std::env::var("LAPCE_THEME_TEST_ROOT").unwrap());
        let paths = std::fs::read_dir(path)
            .unwrap()
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                path.join("volt.toml").is_file().then_some(path)
            })
            .collect::<Vec<_>>();
        assert_eq!(paths.len(), 2);
        assert!(!LapceConfig::load_plugin_color_themes(&[], &paths).is_empty());
        assert!(!LapceConfig::load_plugin_icon_themes(&[], &paths).is_empty());
    }
}

#[cfg(test)]
mod vsix_import_smoke {
    use std::str::FromStr;

    use super::*;
    #[test]
    #[ignore = "needs LAPCE_VSX_TEST_ROOT: a vsx/ dir produced by --install-vsix"]
    fn imported_vsix_themes_apply_in_app_config() {
        let root = PathBuf::from(std::env::var("LAPCE_VSX_TEST_ROOT").unwrap());
        let paths = lapce_vsix::install::installed_dirs(&root);
        assert!(!paths.is_empty());
        let mut config = LapceConfig::load(&LapceWorkspace::default(), &[], &paths);
        let workspace = LapceWorkspace::default();
        // Dracula: comment colour is #6272A4, string #F1FA8C
        config.set_color_theme(&workspace, "Dracula Theme");
        let comment = config.style_color("comment").expect("comment");
        assert_eq!(comment, Color::from_str("#6272a4").unwrap());
        // a TextMate scope stack resolves by dotted-prefix matching
        let tm = config
            .style_color(
                "punctuation.definition.string.rust string.quoted.double.rust",
            )
            .expect("tm string");
        assert_eq!(tm, Color::from_str("#f1fa8c").unwrap());
        assert_ne!(config.color.syntax.get("keyword"), None);
        // Material icon theme resolves an icon for a .rs file
        config.set_icon_theme(&workspace, "Material Icon Theme");
        let icon = config
            .icon_theme
            .resolve_path_to_icon(&[std::path::Path::new("main.rs")])
            .expect("icon for .rs");
        assert!(icon.is_file(), "{icon:?}");
    }
}

#[cfg(test)]
mod shared_ai_tests {
    #[test]
    fn unknown_legacy_backend_cannot_activate_gateway() {
        let mut config = super::LapceConfig::default_lapce_config();
        for backend in ["openai", "remote", "", "LOCAL"] {
            config.ai_autocomplete.backend = backend.into();
            config.ai_chat.backend = "ollama".into();
            assert_eq!(config.effective_ai_autocomplete().backend, "local");
            assert_eq!(config.ai_autocomplete.backend, backend);
        }
        config.ai_chat.shared_connection = true;
        assert_eq!(config.effective_ai_autocomplete().backend, "openai");
    }

    #[test]
    fn shared_ai_is_explicit_and_preserves_legacy_values() {
        let mut config = super::LapceConfig::default_lapce_config();
        config.ai_autocomplete.backend = "ollama".into();
        config.ai_autocomplete.endpoint = "http://legacy.test".into();
        assert!(!config.ai_chat.shared_connection);
        assert_eq!(config.effective_ai_autocomplete().endpoint, "http://legacy.test");
        config.ai_chat.shared_connection = true;
        assert_eq!(config.effective_ai_autocomplete().backend, "local");
        config.ai_chat.backend = "ollama".into();
        let effective = config.effective_ai_autocomplete();
        assert_eq!(effective.backend, "openai");
        assert_eq!(effective.endpoint, config.ai_chat.endpoint);
        assert_eq!(effective.remote_model, config.ai_autocomplete.remote_model);
        assert_eq!(config.ai_autocomplete.endpoint, "http://legacy.test");
        config.ai_chat.shared_connection = false;
        assert_eq!(config.effective_ai_autocomplete().endpoint, "http://legacy.test");
    }
}

#[cfg(test)]
mod compact_font_defaults_tests {
    #[test]
    fn compact_font_defaults_keep_size_adjustable() {
        let c = super::LapceConfig::default_lapce_config();
        assert_eq!(c.editor.font_size(), 12);
        assert_eq!(c.ui.font_size(), 12);
        assert_eq!(c.terminal.font_size, 0); // inherit the editor size
    }
}

#[cfg(test)]
mod lexer_setting_tests {
    use super::*;
    #[test]
    fn lexer_dropdown_defaults_and_roundtrips_both_choices() {
        let mut config=LapceConfig::default();
        let initial=config.get_dropdown_info("editor","lexer").unwrap();
        assert_eq!(initial.active_index,0);
        assert_eq!(initial.items.iter().map(String::as_str).collect::<Vec<_>>(),vec!["logos","lexilla"]);
        for (index,value) in ["logos","lexilla"].iter().enumerate() {
            config.editor.lexer=if index==0 {editor::Lexer::Logos}else{editor::Lexer::Lexilla};
            assert_eq!(config.get_dropdown_info("editor","lexer").unwrap().active_index,index);
            let encoded=serde_json::to_string(&config.editor).unwrap();
            let restored:editor::EditorConfig=serde_json::from_str(&encoded).unwrap();assert_eq!(restored.lexer.as_str(),*value);
        }
    }
}

#[cfg(test)]
mod bundled_file_icon_tests {
    use super::*;

    #[test]
    fn bundled_file_mappings_resolve_to_embedded_assets() {
        let mut store = SvgStore::default();
        for mapping in [
            &DEFAULT_ICON_THEME_ICON_CONFIG.filename,
            &DEFAULT_ICON_THEME_ICON_CONFIG.extension,
        ] {
            assert!(!mapping.is_empty());
            for name in mapping.values() {
                assert!(store.get_default_svg(name).contains("<svg"), "{name}");
            }
        }
        for (file, expected) in [
            ("artisan", "terminal.svg"),
            (".env", "settings-gear.svg"),
            ("composer.json", "json.svg"),
            ("view.blade.php", "file-code.svg"),
            ("README.md", "book.svg"),
        ] {
            assert_eq!(
                DEFAULT_ICON_THEME_ICON_CONFIG
                    .resolve_path_to_icon(&[Path::new(file)]),
                Some(PathBuf::from(expected))
            );
        }
        assert!(
            DEFAULT_ICON_THEME_ICON_CONFIG
                .resolve_path_to_icon(&[Path::new("unknown.zzz")])
                .is_none()
        );
        assert!(
            DEFAULT_ICON_THEME_ICON_CONFIG
                .resolve_path_to_icon(&[
                    Path::new("artisan"),
                    Path::new("composer.json")
                ])
                .is_none()
        );
    }
}
