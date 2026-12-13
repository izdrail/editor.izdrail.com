use floem::views::editor::text::RenderWhitespace;
use serde::{Deserialize, Serialize};
use structdesc::FieldNames;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all="lowercase")]
pub enum Lexer { #[default] Logos, Lexilla }
impl Lexer { pub fn as_str(self)-> &'static str {match self {Self::Logos=>"logos",Self::Lexilla=>"lexilla"}} }

fn enabled_by_default() -> bool { true }

pub const SCALE_OR_SIZE_LIMIT: f64 = 5.0;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub enum ClickMode {
    #[default]
    #[serde(rename = "single")]
    SingleClick,
    #[serde(rename = "file")]
    DoubleClickFile,
    #[serde(rename = "all")]
    DoubleClickAll,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum WrapStyle {
    /// No wrapping, horizontal scrolling for long code lines
    #[default]
    None,
    /// Wrap at the editor width
    EditorWidth,
    // /// Wrap at the wrap-column
    // WrapColumn,
    /// Wrap at a specific width
    WrapWidth,
}
impl WrapStyle {
    pub fn toggled(self) -> Self {
        if self == Self::None { Self::EditorWidth } else { Self::None }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            WrapStyle::None => "none",
            WrapStyle::EditorWidth => "editor-width",
            // WrapStyle::WrapColumn => "wrap-column",
            WrapStyle::WrapWidth => "wrap-width",
        }
    }

    pub fn try_from_str(s: &str) -> Option<Self> {
        match s {
            "none" => Some(WrapStyle::None),
            "editor-width" => Some(WrapStyle::EditorWidth),
            // "wrap-column" => Some(WrapStyle::WrapColumn),
            "wrap-width" => Some(WrapStyle::WrapWidth),
            _ => None,
        }
    }
}

impl std::fmt::Display for WrapStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())?;

        Ok(())
    }
}

#[derive(FieldNames, Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "kebab-case")]
pub struct EditorConfig {
    #[serde(default)]
    #[field_names(desc = "PHP/Blade lexer: logos or lexilla. Applies on the next edit or file reopen. GRAVITY_LEXER overrides this setting.")]
    pub lexer: Lexer,
    #[field_names(desc = "Set the editor font family")]
    pub font_family: String,
    #[field_names(desc = "Set the editor font size")]
    font_size: usize,
    #[field_names(desc = "Set the font size in the code glance")]
    pub code_glance_font_size: usize,
    #[field_names(
        desc = "Set the editor line height. If less than 5.0, line height will be a multiple of the font size."
    )]
    line_height: f64,
    #[field_names(
        desc = "If enabled, when you input a tab character, it will insert indent that's detected based on your files."
    )]
    pub smart_tab: bool,
    #[field_names(desc = "Set the tab width")]
    pub tab_width: usize,
    #[field_names(desc = "If opened editors are shown in a tab")]
    pub show_tab: bool,
    #[field_names(desc = "If navigation breadcrumbs are shown for the file")]
    pub show_bread_crumbs: bool,
    #[field_names(desc = "If the editor can scroll beyond the last line")]
    pub scroll_beyond_last_line: bool,
    #[field_names(
        desc = "Set the minimum number of visible lines above and below the cursor"
    )]
    pub cursor_surrounding_lines: usize,
    #[field_names(desc = "Wrapping for code file editors (global). Prose, diff views and inputs keep wrapping.")]
    pub wrap_style: WrapStyle,
    // #[field_names(desc = "The number of columns to wrap at")]
    // pub wrap_column: usize,
    #[field_names(desc = "The number of pixels to wrap at")]
    pub wrap_width: usize,
    #[field_names(
        desc = "Show code context like functions and classes at the top of editor when scroll"
    )]
    pub sticky_header: bool,
    #[field_names(desc = "The number of pixels to show completion")]
    pub completion_width: usize,
    #[field_names(
        desc = "If the editor should show the documentation of the current completion item"
    )]
    pub completion_show_documentation: bool,
    #[field_names(
        desc = "Should the completion item use the `detail` field to replace the label `field`?"
    )]
    pub completion_item_show_detail: bool,
    #[field_names(
        desc = "If the editor should show the signature of the function as the parameters are being typed"
    )]
    pub show_signature: bool,
    #[field_names(
        desc = "If the signature view should put the codeblock into a label. This might not work nicely for LSPs which provide invalid code for their labels."
    )]
    pub signature_label_code_block: bool,
    #[field_names(
        desc = "Whether the editor should enable automatic closing of matching pairs"
    )]
    pub auto_closing_matching_pairs: bool,
    #[serde(default = "enabled_by_default")]
    #[field_names(desc = "Smart editing: automatically close brackets (also requires auto-closing-matching-pairs)")]
    pub auto_close_brackets: bool,
    #[serde(default = "enabled_by_default")]
    #[field_names(desc = "Smart editing: automatically close quotes and backticks (also requires auto-closing-matching-pairs)")]
    pub auto_close_quotes: bool,
    #[serde(default = "enabled_by_default")]
    #[field_names(desc = "Smart editing: move over existing closing brackets and quotes (also requires auto-closing-matching-pairs)")]
    pub skip_existing_closing: bool,
    #[serde(default = "enabled_by_default")]
    #[field_names(desc = "Smart editing: expand bracket structures on Enter (also requires smart-indent)")]
    pub smart_enter: bool,
    #[serde(default = "enabled_by_default")]
    #[field_names(desc = "Smart editing: preserve line indentation and indent bracket structures")]
    pub smart_indent: bool,
    #[field_names(
        desc = "Whether the editor should automatically surround selected text when typing quotes or brackets"
    )]
    pub auto_surround: bool,
    #[field_names(
        desc = "Whether typing > after an HTML/Twig/Blade/Vue opening tag inserts the closing tag"
    )]
    pub auto_close_tags: bool,
    #[field_names(
        desc = "How long (in ms) it should take before the hover information appears"
    )]
    pub hover_delay: u64,
    #[field_names(
        desc = "If modal mode should have relative line numbers (though, not in insert mode)"
    )]
    pub modal_mode_relative_line_numbers: bool,
    #[field_names(
        desc = "Whether it should format the document on save (if there is an available formatter)"
    )]
    pub format_on_save: bool,

    #[field_names(
        desc = "Whether newlines should be automatically converted to the current line ending"
    )]
    pub normalize_line_endings: bool,

    #[field_names(desc = "If matching brackets are highlighted")]
    pub highlight_matching_brackets: bool,

    #[field_names(desc = "If scope lines are highlighted")]
    pub highlight_scope_lines: bool,

    #[field_names(desc = "If inlay hints should be displayed")]
    pub enable_inlay_hints: bool,

    #[field_names(
        desc = "Show a colour square before CSS colour literals (#rgb, rgb(), hsl()) in stylesheets, templates and scripts"
    )]
    pub enable_color_swatches: bool,

    #[field_names(
        desc = "Set the inlay hint font family. If empty, it uses the editor font family."
    )]
    pub inlay_hint_font_family: String,
    #[field_names(
        desc = "Set the inlay hint font size. If less than 5 or greater than editor font size, it uses the editor font size."
    )]
    pub inlay_hint_font_size: usize,
    #[field_names(desc = "If diagnostics should be displayed inline")]
    pub enable_error_lens: bool,

    #[field_names(
        desc = "Only render the styling without displaying messages, provided that `Enable ErrorLens` is enabled"
    )]
    pub only_render_error_styling: bool,
    #[field_names(
        desc = "Whether error lens should go to the end of view line, or only to the end of the diagnostic"
    )]
    pub error_lens_end_of_line: bool,
    #[field_names(
        desc = "Whether error lens should extend over multiple lines. If false, it will have newlines stripped."
    )]
    pub error_lens_multiline: bool,
    // TODO: Error lens but put entirely on the next line
    // TODO: error lens with indentation matching.
    #[field_names(
        desc = "Set error lens font family. If empty, it uses the inlay hint font family."
    )]
    pub error_lens_font_family: String,
    #[field_names(
        desc = "Set the error lens font size. If 0 it uses the inlay hint font size."
    )]
    pub error_lens_font_size: usize,
    #[field_names(
        desc = "If the editor should display the completion item as phantom text"
    )]
    pub enable_completion_lens: bool,
    #[field_names(desc = "If the editor should display inline completions")]
    pub enable_inline_completion: bool,
    #[field_names(
        desc = "Set completion lens font family. If empty, it uses the inlay hint font family."
    )]
    pub completion_lens_font_family: String,
    #[field_names(
        desc = "Set the completion lens font size. If 0 it uses the inlay hint font size."
    )]
    pub completion_lens_font_size: usize,
    #[field_names(
        desc = "Set the cursor blink interval (in milliseconds). Set to 0 to completely disable."
    )]
    blink_interval: u64,
    #[field_names(
        desc = "Whether the multiple cursor selection is case sensitive."
    )]
    pub multicursor_case_sensitive: bool,
    #[field_names(
        desc = "Whether the multiple cursor selection only selects whole words."
    )]
    pub multicursor_whole_words: bool,
    #[field_names(
        desc = "How the editor should render whitespace characters.\nOptions: none, all, boundary, trailing."
    )]
    pub render_whitespace: RenderWhitespace,
    #[field_names(desc = "Whether the editor show indent guide.")]
    pub show_indent_guide: bool,
    #[field_names(
        desc = "Set the auto save delay (in milliseconds), Set to 0 to completely disable"
    )]
    pub autosave_interval: u64,
    #[field_names(
        desc = "Whether the document should be formatted when an autosave is triggered (required Format on Save)"
    )]
    pub format_on_autosave: bool,
    #[field_names(
        desc = "If enabled the cursor treats leading soft tabs as if they are hard tabs."
    )]
    pub atomic_soft_tabs: bool,
    #[field_names(
        desc = "Use a double click to interact with the file explorer.\nOptions: single (default), file or all."
    )]
    pub double_click: ClickMode,
    #[field_names(desc = "Move the focus as you type in the global search box")]
    pub move_focus_while_search: bool,
    #[field_names(
        desc = "Set the default number of visible lines above and below the diff block (-1 for infinite)"
    )]
    pub diff_context_lines: i32,
    #[field_names(desc = "Whether the editor colorizes brackets")]
    pub bracket_pair_colorization: bool,
    #[field_names(desc = "Bracket colorization Limit")]
    pub bracket_colorization_limit: u64,
    #[field_names(
        desc = "Glob patterns for excluding files and folders (in file explorer)"
    )]
    pub files_exclude: String,
}

impl EditorConfig {
    pub fn pairing_options(&self) -> lapce_core::editor::PairingOptions {
        lapce_core::editor::PairingOptions {
            brackets: self.auto_closing_matching_pairs && self.auto_close_brackets,
            quotes: self.auto_closing_matching_pairs && self.auto_close_quotes,
            skip_closing: self.auto_closing_matching_pairs && self.skip_existing_closing,
            surround: self.auto_surround,
        }
    }

    pub fn font_size(&self) -> usize {
        self.font_size.clamp(6, 32)
    }

    pub(crate) fn configured_line_height(&self) -> f64 {
        self.line_height
    }

    pub fn line_height(&self) -> usize {
        let line_height = if self.line_height < SCALE_OR_SIZE_LIMIT {
            self.line_height * self.font_size as f64
        } else {
            self.line_height
        };

        // Prevent overlapping lines
        (line_height.round() as usize).max(self.font_size)
    }

    pub fn inlay_hint_font_size(&self) -> usize {
        if self.inlay_hint_font_size < 5
            || self.inlay_hint_font_size > self.font_size
        {
            self.font_size()
        } else {
            self.inlay_hint_font_size
        }
    }

    pub fn error_lens_font_size(&self) -> usize {
        if self.error_lens_font_size == 0 {
            self.inlay_hint_font_size()
        } else {
            self.error_lens_font_size
        }
    }

    pub fn completion_lens_font_size(&self) -> usize {
        if self.completion_lens_font_size == 0 {
            self.inlay_hint_font_size()
        } else {
            self.completion_lens_font_size
        }
    }

    /// Returns the tab width if atomic soft tabs are enabled.
    pub fn atomic_soft_tab_width(&self) -> Option<usize> {
        if self.atomic_soft_tabs {
            Some(self.tab_width)
        } else {
            None
        }
    }

    pub fn blink_interval(&self) -> u64 {
        if self.blink_interval == 0 {
            return 0;
        }
        self.blink_interval.max(200)
    }
}

#[cfg(test)]
mod smart_pairing_settings_tests {
    use super::*;
    fn defaults() -> EditorConfig {
        let value: toml::Value = toml::from_str(include_str!("../../../defaults/settings.toml")).unwrap();
        value.get("editor").unwrap().clone().try_into().unwrap()
    }
    #[test]
    fn long_code_lines_default_to_horizontal_scroll_and_wrap_toggle_roundtrips() {
        assert_eq!(WrapStyle::default(), WrapStyle::None);
        assert_eq!(defaults().wrap_style, WrapStyle::None);
        assert_eq!(WrapStyle::None.toggled(), WrapStyle::EditorWidth);
        assert_eq!(WrapStyle::EditorWidth.toggled(), WrapStyle::None);
        assert_eq!(WrapStyle::WrapWidth.toggled(), WrapStyle::None);
        let mut config = defaults();
        config.wrap_style = config.wrap_style.toggled();
        let restored: EditorConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.wrap_style, WrapStyle::EditorWidth);
        let merged = config::Config::builder()
            .add_source(config::File::from_str(include_str!("../../../defaults/settings.toml"), config::FileFormat::Toml))
            .add_source(config::File::from_str("[editor]\nwrap-style = 'editor-width'", config::FileFormat::Toml))
            .build().unwrap();
        let existing: EditorConfig = merged.get("editor").unwrap();
        assert_eq!(existing.wrap_style, WrapStyle::EditorWidth);
        assert_eq!(existing.wrap_style.toggled().as_str(), "none");
    }
    #[test]
    fn smart_pairing_settings_roundtrip_and_master_switch() {
        let mut config = defaults();
        assert!(config.pairing_options().brackets && config.pairing_options().quotes && config.pairing_options().skip_closing);
        config.auto_close_quotes = false;
        config.skip_existing_closing = false;
        let restored: EditorConfig = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert!(restored.pairing_options().brackets);
        assert!(!restored.pairing_options().quotes && !restored.pairing_options().skip_closing);
        config.auto_closing_matching_pairs = false;
        assert!(!config.pairing_options().brackets && !config.pairing_options().quotes && !config.pairing_options().skip_closing);
        assert!(config.pairing_options().surround);
    }
    #[test]
    fn smart_pairing_settings_old_config_retains_enabled_defaults() {
        let mut value = toml::Value::try_from(defaults()).unwrap();
        for name in ["auto-close-brackets", "auto-close-quotes", "skip-existing-closing", "smart-enter", "smart-indent"] {
            value.as_table_mut().unwrap().remove(name);
        }
        let restored: EditorConfig = value.try_into().unwrap();
        assert!(restored.auto_close_brackets && restored.auto_close_quotes && restored.skip_existing_closing && restored.smart_enter && restored.smart_indent);
    }
}
