use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chordis_bridge_protocol::{PROFILE_ID_NONE, SOURCE_ID_UNMAPPED};
use serde::{Deserialize, Serialize};

/// Selector for an optional preferred keyboard profile in `config.toml`.
/// Matches either a numeric `profile-id` (`0..=254`) or a profile `label` string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProfileSelector {
    Id(u8),
    Label(String),
}

/// User configuration loaded from `~/.config/chordis-bridge/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// When true, sync true `source_id` while setting `REQ_FLAG_SUPPRESS_LAYER`
    /// so keyboards stay on their default layout.
    #[serde(default)]
    pub disable_chord_layer: bool,

    /// Optional preferred keyboard profile automatically selected upon connect
    /// when a matching profile exists on the keyboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileSelector>,

    #[serde(default)]
    pub input_sources: InputSourceConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSourceConfig {
    /// Explicit mapping between protocol numeric IDs (`0..=254`) and OS Input Source IDs.
    /// When empty, `chordis-bridge` automatically generates slots in memory from currently
    /// enabled OS keyboard input sources.
    #[serde(default)]
    pub slots: Vec<InputSourceSlot>,
}

/// Mapping of one protocol numeric source ID to one primary OS Input Source ID
/// (and optional additional OS Input Source IDs that should resolve to the same numeric ID).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSourceSlot {
    pub id: u8,
    pub source_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_ids: Vec<String>,
}

impl InputSourceSlot {
    pub fn matches_os_source(&self, os_source_id: &str) -> bool {
        self.source_id == os_source_id || self.match_ids.iter().any(|m| m == os_source_id)
    }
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

    /// Validate preferred profile selector, slot IDs, and OS source ID uniqueness.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(sel) = &self.profile {
            match sel {
                ProfileSelector::Id(id) if *id == PROFILE_ID_NONE => {
                    return Err(format!(
                        "profile: id {PROFILE_ID_NONE} (0xFF) is reserved for reset/none"
                    ));
                }
                ProfileSelector::Label(label) if label.trim().is_empty() => {
                    return Err("profile: label must not be empty".to_string());
                }
                _ => {}
            }
        }
        let mut seen_ids = BTreeSet::new();
        let mut seen_sources = BTreeSet::new();

        for slot in &self.input_sources.slots {
            if slot.id == SOURCE_ID_UNMAPPED {
                return Err(format!(
                    "input_sources.slots: id {SOURCE_ID_UNMAPPED} (0xFF) is reserved for unmapped sources"
                ));
            }
            if !seen_ids.insert(slot.id) {
                return Err(format!("input_sources.slots: duplicate slot id {}", slot.id));
            }
            if slot.source_id.trim().is_empty() {
                return Err(format!(
                    "input_sources.slots: slot id {} has an empty source_id",
                    slot.id
                ));
            }
            if !seen_sources.insert(slot.source_id.as_str()) {
                return Err(format!(
                    "input_sources.slots: duplicate OS source_id {:?}",
                    slot.source_id
                ));
            }
            for extra in &slot.match_ids {
                if extra.trim().is_empty() {
                    return Err(format!(
                        "input_sources.slots: slot id {} contains an empty entry in match_ids",
                        slot.id
                    ));
                }
                if !seen_sources.insert(extra.as_str()) {
                    return Err(format!(
                        "input_sources.slots: duplicate OS source_id {:?}",
                        extra
                    ));
                }
            }
        }
        Ok(())
    }

    /// Parse and validate configuration from TOML text.
    pub fn from_toml_str(content: &str) -> Result<Self, String> {
        let cfg: Self =
            toml::from_str(content).map_err(|err| format!("invalid TOML syntax: {err}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Load configuration from `path`. Missing files yield `Config::default()`.
    pub fn load_or_default(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(content) => Self::from_toml_str(&content)
                .map_err(|err| format!("failed to parse {}: {err}", path.display())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(format!("failed to read {}: {err}", path.display())),
        }
    }

    /// Whether explicit slots are configured in this config.
    pub fn has_explicit_slots(&self) -> bool {
        !self.input_sources.slots.is_empty()
    }

    /// Render this configuration as human-friendly commented TOML.
    /// `localized_names` maps OS `source_id` -> display name (appended as inline comments).
    pub fn render_toml(&self, localized_names: &BTreeMap<String, String>) -> String {
        let mut out = String::new();
        out.push_str("# chordis-bridge configuration\n");
        out.push_str("#\n");
        out.push_str("# Set `disable_chord_layer = true` to start with Chord Input layer suppressed\n");
        out.push_str("# (default layout mode while keeping host source ID sync running).\n");
        out.push_str("# Toggling \"Disable Chord Input Layer\" in the menu bar overrides this for the\n");
        out.push_str("# current session only without modifying this file.\n");
        out.push_str(&format!("disable_chord_layer = {}\n", self.disable_chord_layer));

        out.push_str("\n# Optional: preferred keyboard profile automatically selected on connect.\n");
        out.push_str("# Specify either a numeric profile-id (e.g. `profile = 0`) or a DT label\n");
        out.push_str("# (e.g. `profile = \"Mac Naginata\"`). Omit to keep the keyboard's active profile.\n");
        match &self.profile {
            Some(ProfileSelector::Id(id)) => {
                out.push_str(&format!("profile = {id}\n"));
            }
            Some(ProfileSelector::Label(label)) => {
                out.push_str(&format!(
                    "profile = {}\n",
                    toml::Value::String(label.clone())
                ));
            }
            None => {
                out.push_str("# profile = \"Mac Naginata\"\n");
            }
        }

        out.push_str("\n# Mapping between numeric protocol source IDs (0..=254) and OS Input Source IDs.\n");
        out.push_str("# Reorder `id` values below to match your keyboard keymap/firmware.\n");
        out.push_str("# Regenerate from currently enabled macOS input sources with:\n");
        out.push_str("#   chordis-bridge --generate-config\n");

        if self.input_sources.slots.is_empty() {
            out.push_str("#\n");
            out.push_str("# [[input_sources.slots]]\n");
            out.push_str("# id = 0\n");
            out.push_str("# badge = \"A\"\n");
            out.push_str("# source_id = \"com.apple.keylayout.ABC\"\n");
            out.push_str("#\n");
            out.push_str("# [[input_sources.slots]]\n");
            out.push_str("# id = 1\n");
            out.push_str("# badge = \"あ\"\n");
            out.push_str("# source_id = \"com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese\"\n");
        } else {
            for slot in &self.input_sources.slots {
                out.push_str("\n[[input_sources.slots]]\n");
                out.push_str(&format!("id = {}\n", slot.id));
                if let Some(badge) = &slot.badge {
                    out.push_str(&format!(
                        "badge = {}\n",
                        toml::Value::String(badge.clone())
                    ));
                }
                let escaped_source = toml::Value::String(slot.source_id.clone());
                if let Some(name) = localized_names
                    .get(&slot.source_id)
                    .filter(|n| !n.trim().is_empty())
                {
                    let sanitized = name.replace(['\r', '\n'], " ");
                    out.push_str(&format!("source_id = {escaped_source} # {sanitized}\n"));
                } else {
                    out.push_str(&format!("source_id = {escaped_source}\n"));
                }
                if !slot.match_ids.is_empty() {
                    let vals = slot
                        .match_ids
                        .iter()
                        .map(|m| toml::Value::String(m.clone()).to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    out.push_str(&format!("match_ids = [{vals}]\n"));
                }
            }
        }

        out
    }

    /// Write rendered TOML to `path`, creating parent directories as needed.
    pub fn write_rendered(
        &self,
        path: &Path,
        localized_names: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
        }
        let content = self.render_toml(localized_names);
        fs::write(path, content)
            .map_err(|err| format!("failed to write {}: {err}", path.display()))
    }

    /// Ensure a config file exists at `path`. Does not overwrite existing files.
    pub fn ensure_exists_with_slots(
        path: &Path,
        initial_slots: &[InputSourceSlot],
        localized_names: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        if path.exists() {
            return Ok(());
        }
        let cfg = Self {
            disable_chord_layer: false,
            profile: None,
            input_sources: InputSourceConfig {
                slots: initial_slots.to_vec(),
            },
        };
        cfg.write_rendered(path, localized_names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_multi_source_slots_toml() {
        let raw = r#"
disable_chord_layer = false

[[input_sources.slots]]
id = 0
badge = "A"
source_id = "com.apple.keylayout.ABC"

[[input_sources.slots]]
id = 1
badge = "あ"
source_id = "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese"
match_ids = ["com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana"]

[[input_sources.slots]]
id = 2
badge = "한"
source_id = "com.apple.inputmethod.Korean.2SetKorean"
"#;
        let cfg = Config::from_toml_str(raw).expect("valid config");
        assert_eq!(cfg.input_sources.slots.len(), 3);
        assert_eq!(cfg.input_sources.slots[0].id, 0);
        assert_eq!(cfg.input_sources.slots[1].badge.as_deref(), Some("あ"));
        assert!(cfg.input_sources.slots[1]
            .matches_os_source("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana"));
        assert_eq!(cfg.input_sources.slots[2].id, 2);
    }

    #[test]
    fn validate_rejects_reserved_and_duplicate_entries() {
        let reserved = r#"
[[input_sources.slots]]
id = 255
source_id = "com.apple.keylayout.ABC"
"#;
        assert!(Config::from_toml_str(reserved).is_err());

        let dup_id = r#"
[[input_sources.slots]]
id = 0
source_id = "com.apple.keylayout.ABC"

[[input_sources.slots]]
id = 0
source_id = "com.apple.keylayout.US"
"#;
        assert!(Config::from_toml_str(dup_id).is_err());

        let dup_source = r#"
[[input_sources.slots]]
id = 0
source_id = "com.apple.keylayout.ABC"

[[input_sources.slots]]
id = 1
source_id = "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese"
match_ids = ["com.apple.keylayout.ABC"]
"#;
        assert!(Config::from_toml_str(dup_source).is_err());

        assert!(Config::from_toml_str("profile = 255\n").is_err());
        assert!(Config::from_toml_str("profile = \"   \"\n").is_err());

        let by_id = Config::from_toml_str("profile = 2\n").expect("numeric profile");
        assert_eq!(by_id.profile, Some(ProfileSelector::Id(2)));
        let by_label =
            Config::from_toml_str("profile = \"Mac Naginata\"\n").expect("label profile");
        assert_eq!(
            by_label.profile,
            Some(ProfileSelector::Label("Mac Naginata".to_string()))
        );
    }

    #[test]
    fn render_and_reload_round_trip() {
        let tmp = std::env::temp_dir().join(format!(
            "chordis-bridge-cfg-v2-test-{}.toml",
            std::process::id()
        ));
        let cfg = Config {
            disable_chord_layer: true,
            profile: Some(ProfileSelector::Label("Mac Naginata".to_string())),
            input_sources: InputSourceConfig {
                slots: vec![
                    InputSourceSlot {
                        id: 0,
                        source_id: "com.apple.keylayout.ABC".to_string(),
                        badge: Some("A".to_string()),
                        match_ids: Vec::new(),
                    },
                    InputSourceSlot {
                        id: 1,
                        source_id: "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese"
                            .to_string(),
                        badge: Some("あ".to_string()),
                        match_ids: Vec::new(),
                    },
                    InputSourceSlot {
                        id: 2,
                        source_id: "com.apple.inputmethod.Korean.2SetKorean".to_string(),
                        badge: Some("한".to_string()),
                        match_ids: Vec::new(),
                    },
                ],
            },
        };
        let mut names = BTreeMap::new();
        names.insert("com.apple.keylayout.ABC".to_string(), "ABC".to_string());
        names.insert(
            "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".to_string(),
            "ひらがな".to_string(),
        );

        cfg.write_rendered(&tmp, &names).expect("write succeeds");
        let text = fs::read_to_string(&tmp).expect("read rendered");
        assert!(text.contains("# ひらがな"));

        let loaded = Config::load_or_default(&tmp).expect("reload succeeds");
        let _ = fs::remove_file(&tmp);

        assert_eq!(loaded, cfg);
    }
}
