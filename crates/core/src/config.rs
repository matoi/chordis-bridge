use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// User configuration loaded from `~/.config/chordis-bridge/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// When true, never activate the keyboard's Chord Input layer (always send `IME 0`),
    /// allowing normal default-layer Romaji input while keeping host sync running.
    #[serde(default)]
    pub disable_chord_layer: bool,

    #[serde(default)]
    pub input_sources: InputSourceConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSourceConfig {
    /// Explicit per-Input-Source-ID overrides (`true` = Chord Input ON, `false` = OFF).
    #[serde(default)]
    pub overrides: BTreeMap<String, bool>,
}

impl Config {
    /// Resolve the default configuration file path:
    /// `$XDG_CONFIG_HOME/chordis-bridge/config.toml` or `$HOME/.config/chordis-bridge/config.toml`.
    pub fn default_path() -> Option<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg).join("chordis-bridge").join("config.toml"));
            }
        }
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("chordis-bridge")
                .join("config.toml")
        })
    }

    /// Load configuration from `path`. Missing files yield `Config::default()`.
    pub fn load_or_default(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(content) => toml::from_str(&content)
                .map_err(|err| format!("failed to parse {}: {err}", path.display())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("failed to read {}: {err}", path.display())),
        }
    }

    /// Ensure a template config file exists at `path` (does not overwrite existing files).
    pub fn ensure_template_exists(path: &Path) -> io::Result<()> {
        if path.exists() {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, Self::default_template_toml())
    }

    /// Persist this configuration to `path`, creating parent directories as needed.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|err| format!("failed to serialize config: {err}"))?;
        let content = format!(
            "# chordis-bridge configuration\n\
             # `disable_chord_layer` is updated automatically when toggled from the menu bar.\n\n\
             {body}"
        );
        fs::write(path, content)
            .map_err(|err| format!("failed to write {}: {err}", path.display()))
    }

    /// Look up an explicit override for the given Input Source ID.
    pub fn override_for(&self, input_source_id: &str) -> Option<bool> {
        self.input_sources.overrides.get(input_source_id).copied()
    }

    pub fn default_template_toml() -> &'static str {
        r#"# chordis-bridge configuration
#
# Set `disable_chord_layer = true` to start with Chord Input layer suppressed
# (always sends OFF so you can type in the default QWERTY/Romaji layout).
# You can also toggle this anytime from the menu bar checkbox.
disable_chord_layer = false

# Use the menu bar item "Copy Current Input Source ID" to inspect the exact
# macOS Input Source ID for third-party IMEs (Google Japanese Input, azooKey,
# Kawasemi, ATOK, etc.) and override whether Chord Input layer should be ON
# (true) or OFF (false).

[input_sources.overrides]
# "com.google.inputmethod.Japanese.base" = true
# "com.google.inputmethod.Japanese.Roman" = false
# "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese" = true
"#
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_overrides_toml() {
        let raw = r#"
[input_sources.overrides]
"com.example.CustomKana" = true
"com.example.CustomAscii" = false
"#;
        let cfg: Config = toml::from_str(raw).expect("valid config");
        assert_eq!(cfg.override_for("com.example.CustomKana"), Some(true));
        assert_eq!(cfg.override_for("com.example.CustomAscii"), Some(false));
        assert_eq!(cfg.override_for("com.example.Unknown"), None);
    }

    #[test]
    fn template_toml_parses_cleanly() {
        let cfg: Config = toml::from_str(Config::default_template_toml()).expect("valid template");
        assert!(cfg.input_sources.overrides.is_empty());
        assert!(!cfg.disable_chord_layer);
    }

    #[test]
    fn save_and_reload_round_trip() {
        let tmp = std::env::temp_dir().join(format!(
            "chordis-bridge-cfg-test-{}.toml",
            std::process::id()
        ));
        let mut cfg = Config {
            disable_chord_layer: true,
            ..Config::default()
        };
        cfg.input_sources
            .overrides
            .insert("com.google.inputmethod.Japanese.base".to_string(), true);

        cfg.save(&tmp).expect("save succeeds");
        let loaded = Config::load_or_default(&tmp).expect("reload succeeds");
        let _ = fs::remove_file(&tmp);

        assert_eq!(loaded, cfg);
    }
}
