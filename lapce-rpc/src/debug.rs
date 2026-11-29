//! Persisted debug controls shared by the settings UI and the DAP worker.
use std::collections::HashMap;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct DebugOptions {
    pub enabled: bool,
    pub xdebug_enabled: bool,
    pub xdebug_host: String,
    pub xdebug_port: i64,
    pub stop_on_entry: bool,
    pub breakpoints_enabled: bool,
    pub console_visible: bool,
    pub exception_filters: String,
    pub path_mappings: String,
    pub adapter_command: String,
    pub auto_install_adapter: bool,
    pub log_protocol: bool,
    pub step_granularity: String,
}
impl Default for DebugOptions {
    fn default() -> Self {
        Self {
            enabled: true, xdebug_enabled: true,
            xdebug_host: "127.0.0.1".into(), xdebug_port: 9003,
            stop_on_entry: false, breakpoints_enabled: true, console_visible: true,
            exception_filters: String::new(), path_mappings: "{}".into(),
            adapter_command: String::new(), auto_install_adapter: true,
            log_protocol: false, step_granularity: "statement".into(),
        }
    }
}
impl DebugOptions {
    pub fn mappings(&self) -> Result<HashMap<String, String>, String> {
        let map: HashMap<String, String> = serde_json::from_str(&self.path_mappings)
            .map_err(|_| "Path mappings must be a JSON object of server paths to local paths".to_string())?;
        if map.iter().any(|(k,v)| k.trim().is_empty() || v.trim().is_empty()) {
            return Err("Path mappings cannot contain empty paths".into());
        }
        Ok(map)
    }
    pub fn filters(&self) -> Vec<String> {
        self.exception_filters.split(',').map(str::trim)
            .filter(|s| !s.is_empty()).map(str::to_string).collect()
    }
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=65535).contains(&self.xdebug_port) {
            return Err("Xdebug port must be between 1 and 65535".into());
        }
        let host = self.xdebug_host.trim();
        if host.is_empty() || host.contains(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\')) {
            return Err("Xdebug host must be an IP address or hostname, without a scheme or path".into());
        }
        if host.contains(':') && host.parse::<std::net::IpAddr>().is_err() {
            return Err("Xdebug host must not include a port or URL scheme".into());
        }
        if !matches!(self.step_granularity.as_str(), "statement" | "line" | "instruction") {
            return Err("Step granularity must be statement, line or instruction".into());
        }
        self.mappings()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persisted_options_roundtrip_and_reject_invalid_fields() {
        let mut settings = DebugOptions::default();
        assert!(settings.validate().is_ok());
        settings.xdebug_port = 65536;
        assert!(settings.validate().is_err());
        settings.xdebug_port = 9004;
        settings.xdebug_host = "::1".into();
        settings.path_mappings = r#"{"/var/www":"/home/me/app"}"#.into();
        assert_eq!(settings.mappings().unwrap()["/var/www"], "/home/me/app");
        assert!(settings.validate().is_ok());
        let json = serde_json::to_string(&settings).unwrap();
        assert_eq!(serde_json::from_str::<DebugOptions>(&json).unwrap(), settings);
        settings.xdebug_host = "https://localhost:9003".into();
        assert!(settings.validate().is_err());
        settings.xdebug_host = "localhost".into();
        settings.path_mappings = r#"{"a":false}"#.into();
        assert!(settings.validate().is_err());
    }
}
