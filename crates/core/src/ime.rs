use crate::config::Config;

/// Raw macOS Text Input Source (TIS) metadata for classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosInputSourceProps {
    pub id: String,
    pub localized_name: Option<String>,
    pub is_ascii_capable: bool,
    pub languages: Vec<String>,
}

/// Evaluated OS IME state ready for synchronization and UI display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeSnapshot {
    pub id: String,
    pub localized_name: Option<String>,
    pub chord_on: bool,
}

impl ImeSnapshot {
    pub fn from_macos(props: &MacosInputSourceProps, config: &Config) -> Self {
        Self {
            id: props.id.clone(),
            localized_name: props.localized_name.clone(),
            chord_on: evaluate_macos_input_source(props, config),
        }
    }
}

const EXCLUDED_ID_TOKENS: &[&str] = &[
    "FullWidthRoman",
    "Roman",
    "Alphanumeric",
    "Direct",
    "KanaTyping",
];

/// Classify whether Chord Input layer should be ON (`true`) or OFF (`false`)
/// according to `docs/host-ime-sync-spec.md` §3.5:
///
/// 1. Explicit per-ID override in `config` takes highest precedence.
/// 2. IDs containing `FullWidthRoman`, `Roman`, `Alphanumeric`, `Direct`, or
///    `KanaTyping` (JIS kana layout) are OFF (`false`).
/// 3. `kTISPropertyInputSourceIsASCIICapable == true` is OFF (`false`).
/// 4. Otherwise, sources whose `kTISPropertyInputSourceLanguages` includes `"ja"`
///    (e.g. Hiragana, Katakana, Half-width Katakana) are ON (`true`).
/// 5. Everything else is OFF (`false`).
pub fn evaluate_macos_input_source(props: &MacosInputSourceProps, config: &Config) -> bool {
    // Rule 1: Explicit user override.
    if let Some(overridden) = config.override_for(&props.id) {
        return overridden;
    }

    // Rule 2: Exclude full-width Roman, Roman/alphanumeric, direct input, and JIS kana.
    if EXCLUDED_ID_TOKENS
        .iter()
        .any(|token| props.id.contains(token))
    {
        return false;
    }

    // Rule 3: ASCII-capable layouts are OFF.
    if props.is_ascii_capable {
        return false;
    }

    // Rule 4: Non-ASCII Japanese input sources (Hiragana / Katakana / HalfWidthKana) are ON.
    if props
        .languages
        .iter()
        .any(|lang| lang == "ja" || lang.starts_with("ja-") || lang.starts_with("ja_"))
    {
        return true;
    }

    // Rule 5: Default OFF.
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(id: &str, ascii: bool, langs: &[&str]) -> MacosInputSourceProps {
        MacosInputSourceProps {
            id: id.to_string(),
            localized_name: None,
            is_ascii_capable: ascii,
            languages: langs.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn apple_standard_japanese_modes() {
        let cfg = Config::default();

        // Hiragana / Katakana / Half-width Katakana -> ON
        assert!(evaluate_macos_input_source(
            &props("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese", false, &["ja"]),
            &cfg
        ));
        assert!(evaluate_macos_input_source(
            &props(
                "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana",
                false,
                &["ja"]
            ),
            &cfg
        ));
        assert!(evaluate_macos_input_source(
            &props(
                "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.HalfWidthKana",
                false,
                &["ja"]
            ),
            &cfg
        ));

        // Full-width Roman / Roman / ABC / JIS KanaTyping -> OFF
        assert!(!evaluate_macos_input_source(
            &props(
                "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.FullWidthRoman",
                false,
                &["ja"]
            ),
            &cfg
        ));
        assert!(!evaluate_macos_input_source(
            &props("com.apple.inputmethod.Kotoeri.RomajiTyping.Roman", true, &["en"]),
            &cfg
        ));
        assert!(!evaluate_macos_input_source(
            &props("com.apple.keylayout.ABC", true, &["en"]),
            &cfg
        ));
        assert!(!evaluate_macos_input_source(
            &props("com.apple.inputmethod.Kotoeri.KanaTyping.Japanese", false, &["ja"]),
            &cfg
        ));
    }

    #[test]
    fn third_party_imes_and_overrides() {
        let mut cfg = Config::default();

        // Google Japanese Input defaults
        assert!(evaluate_macos_input_source(
            &props("com.google.inputmethod.Japanese.base", false, &["ja"]),
            &cfg
        ));
        assert!(!evaluate_macos_input_source(
            &props("com.google.inputmethod.Japanese.Roman", false, &["ja"]),
            &cfg
        ));

        // Explicit override beats both inclusion and exclusion rules.
        cfg.input_sources
            .overrides
            .insert("com.apple.keylayout.ABC".to_string(), true);
        cfg.input_sources.overrides.insert(
            "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".to_string(),
            false,
        );

        assert!(evaluate_macos_input_source(
            &props("com.apple.keylayout.ABC", true, &["en"]),
            &cfg
        ));
        assert!(!evaluate_macos_input_source(
            &props("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese", false, &["ja"]),
            &cfg
        ));
    }
}
