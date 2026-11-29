//! Debug settings use the existing settings persistence and DAP session path.
use serde::{Deserialize, Serialize};
use structdesc::FieldNames;
#[derive(FieldNames, Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct DebugConfig {
    #[field_names(desc = "Rust editor log level: error, warn, info, debug or trace. Applies immediately. Trace may include private paths and debug values.")]
    pub editor_log_level: String,
    #[field_names(desc = "Optional absolute directory for this editor process only: logs, always-written panic reports and freeze diagnostics. Reports may contain private paths and panic values. Empty uses default. Requires restart. Separate proxy/remote logs keep their default location.")]
    pub editor_log_directory: String,
    #[field_names(desc = "Enable debugging. Existing sessions are not stopped when disabled.")]
    pub enabled: bool,
    #[field_names(desc = "Enable PHP/Xdebug through the managed PHP debug adapter.")]
    pub xdebug_enabled: bool,
    #[field_names(desc = "Address the PHP debug adapter listens on. Must match xdebug.client_host; loopback is safest.")]
    pub xdebug_host: String,
    #[field_names(desc = "PHP debug adapter listen port. Must match xdebug.client_port (1-65535).")]
    pub xdebug_port: i64,
    #[field_names(desc = "Pause PHP scripts on entry.")]
    pub stop_on_entry: bool,
    #[field_names(desc = "Send source breakpoints to new debug sessions.")]
    pub breakpoints_enabled: bool,
    #[field_names(desc = "Show the Debug panel when starting a session.")]
    pub console_visible: bool,
    #[field_names(desc = "Comma-separated exception filter IDs supported by the adapter. Empty uses adapter defaults.")]
    pub exception_filters: String,
    #[field_names(desc = "JSON object mapping server paths to local paths, for example {\"/var/www\":\"/home/me/app\"}. Empty object uses workspace detection.")]
    pub path_mappings: String,
    #[field_names(desc = "Optional absolute PHP debug adapter executable. Empty uses the managed Node.js adapter. No shell arguments.")]
    pub adapter_command: String,
    #[field_names(desc = "Allow downloading the pinned PHP debug adapter on first use.")]
    pub auto_install_adapter: bool,
    #[field_names(desc = "Enable PHP debug adapter protocol logging for new sessions. May include source paths and values.")]
    pub log_protocol: bool,
    #[field_names(desc = "Stepping granularity: statement, line or instruction (adapter support required).")]
    pub step_granularity: String,
}
impl Default for DebugConfig {
    fn default() -> Self {
        let options = lapce_rpc::debug::DebugOptions::default();
        Self {
            editor_log_level: "debug".into(),
            editor_log_directory: String::new(),
            enabled: options.enabled,
            xdebug_enabled: options.xdebug_enabled,
            xdebug_host: options.xdebug_host,
            xdebug_port: options.xdebug_port,
            stop_on_entry: options.stop_on_entry,
            breakpoints_enabled: options.breakpoints_enabled,
            console_visible: options.console_visible,
            exception_filters: options.exception_filters,
            path_mappings: options.path_mappings,
            adapter_command: options.adapter_command,
            auto_install_adapter: options.auto_install_adapter,
            log_protocol: options.log_protocol,
            step_granularity: options.step_granularity,
        }
    }
}
impl DebugConfig {
    pub fn options(&self) -> lapce_rpc::debug::DebugOptions {
        serde_json::from_value(serde_json::to_value(self).unwrap()).unwrap()
    }
    // Settings rows display this specific error before update_file. Other
    // persistence callers only receive None and must not report I/O-only causes.
    pub fn validate_setting(key: &str, value: &toml_edit::Value) -> Result<(), String> {
        let mut data = serde_json::to_value(Self::default()).unwrap();
        if data.get(key).is_none() { return Err(format!("Unknown Debug setting: {key}")); }
        data[key] = match value {
            toml_edit::Value::String(v) => serde_json::Value::String(v.value().clone()),
            toml_edit::Value::Integer(v) => serde_json::json!(v.value()),
            toml_edit::Value::Boolean(v) => serde_json::json!(v.value()),
            _ => return Err("Unsupported Debug setting value".into()),
        };
        if !matches!(data["editor-log-level"].as_str(), Some("error" | "warn" | "info" | "debug" | "trace")) {
            return Err("Editor log level must be error, warn, info, debug or trace".into());
        }
        let directory = data["editor-log-directory"].as_str().unwrap_or_default();
        if !directory.is_empty() && !std::path::Path::new(directory).is_absolute() {
            return Err("Editor log directory must be an absolute path (restart required)".into());
        }
        let options: lapce_rpc::debug::DebugOptions = serde_json::from_value(data).map_err(|e| e.to_string())?;
        options.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn debug_settings_persist_as_toml_and_validate_before_save() {
        let settings = DebugConfig::default();
        let empty: DebugConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.options(), settings.options());
        let empty_toml: DebugConfig = toml::from_str("").unwrap();
        assert_eq!(empty_toml.options(), settings.options());
        #[derive(serde::Deserialize)]
        struct Table { debug: DebugConfig }
        let partial: Table = toml::from_str("[debug]\nxdebug-port = 9017\n").unwrap();
        assert_eq!(partial.debug.xdebug_port, 9017);
        assert_eq!(partial.debug.xdebug_host, settings.xdebug_host);
        let text = toml::to_string(&settings).unwrap();
        let loaded: DebugConfig = toml::from_str(&text).unwrap();
        assert_eq!(loaded.options(), settings.options());
        assert!(DebugConfig::validate_setting("xdebug-port", &toml_edit::Value::from(0_i64)).is_err());
        assert!(DebugConfig::validate_setting("xdebug-port", &toml_edit::Value::from(9005_i64)).is_ok());
        assert!(DebugConfig::validate_setting("path-mappings", &toml_edit::Value::from("[]")).is_err());
        assert!(DebugConfig::validate_setting("unknown", &toml_edit::Value::from(true)).is_err());
        assert!(DebugConfig::validate_setting("editor-log-level", &toml_edit::Value::from("trace")).is_ok());
        assert!(DebugConfig::validate_setting("editor-log-level", &toml_edit::Value::from("verbose")).is_err());
        assert!(DebugConfig::validate_setting("editor-log-directory", &toml_edit::Value::from("relative/path")).is_err());
    }
}
