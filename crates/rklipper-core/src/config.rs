//! TOML configuration loading.
//!
//! The configuration lives at `$XDG_CONFIG_HOME/rklipper/config.toml`
//! (defaulting to `~/.config/rklipper/config.toml`). A missing or invalid
//! file falls back to the built-in defaults.

use std::path::PathBuf;

use crate::actions::ActionRule;
use crate::error::Result;

/// Default number of unpinned entries kept in the history.
pub const DEFAULT_MAX_HISTORY: usize = 1000;

/// Build the config file path inside a base configuration directory.
fn config_path_in(base: &std::path::Path) -> PathBuf {
    base.join("rklipper").join("config.toml")
}

/// User configuration for rklipper.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    /// Maximum number of unpinned entries to keep in the history.
    pub max_history: usize,
    /// Regex action rules evaluated against every copied text.
    pub actions: Vec<ActionRule>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_history: DEFAULT_MAX_HISTORY,
            actions: crate::actions::Actions::default_rules(),
        }
    }
}

impl Config {
    /// Parse a configuration from a TOML string.
    pub fn load_from_str(toml_src: &str) -> Result<Self> {
        toml::from_str(toml_src).map_err(|e| crate::Error::Config(e.to_string()))
    }

    /// The default configuration file location, if a home directory can be
    /// determined from the environment.
    pub fn default_path() -> Option<PathBuf> {
        let base = match std::env::var("XDG_CONFIG_HOME") {
            Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => {
                let home = std::env::var("HOME").ok()?;
                if home.is_empty() {
                    return None;
                }
                PathBuf::from(home).join(".config")
            }
        };
        Some(config_path_in(&base))
    }

    /// Load the configuration from the default location. Any problem
    /// (missing file, unreadable, invalid) yields the built-in defaults.
    pub fn load_default() -> Self {
        Self::load_from_default_path().unwrap_or_default()
    }

    fn load_from_default_path() -> Option<Self> {
        let path = Self::default_path()?;
        let raw = std::fs::read_to_string(path).ok()?;
        Self::load_from_str(&raw).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_toml_yields_defaults() {
        let cfg = Config::load_from_str("").unwrap();
        assert_eq!(cfg, Config::default());
        assert_eq!(cfg.max_history, DEFAULT_MAX_HISTORY);
        assert_eq!(cfg.actions.len(), 3);
    }

    #[test]
    fn max_history_can_be_overridden() {
        let cfg = Config::load_from_str("max_history = 42").unwrap();
        assert_eq!(cfg.max_history, 42);
        assert_eq!(cfg.actions, Config::default().actions);
    }

    #[test]
    fn custom_actions_replace_defaults() {
        let src = r#"
            max_history = 10

            [[actions]]
            description = "Count words"
            pattern = '.+'
            command = 'wc -w <<< %s'
        "#;
        let cfg = Config::load_from_str(src).unwrap();
        assert_eq!(cfg.max_history, 10);
        assert_eq!(cfg.actions.len(), 1);
        assert_eq!(cfg.actions[0].description, "Count words");
        assert_eq!(cfg.actions[0].command, "wc -w <<< %s");
    }

    #[test]
    fn invalid_toml_is_an_error() {
        assert!(Config::load_from_str("max_history = ").is_err());
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let cfg = Config::load_from_str("future_option = true").unwrap();
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn round_trips_through_toml() {
        let cfg = Config::default();
        let serialized = toml::to_string(&cfg).unwrap();
        let parsed = Config::load_from_str(&serialized).unwrap();
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn config_path_joins_base_directory() {
        assert_eq!(
            config_path_in(std::path::Path::new("/home/user/.config")),
            PathBuf::from("/home/user/.config/rklipper/config.toml")
        );
    }
}
