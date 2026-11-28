use std::collections::{BTreeMap, BTreeSet};

use chordis_bridge_protocol::SOURCE_ID_UNMAPPED;

use crate::config::InputSourceSlot;

/// Raw macOS Text Input Source (TIS) metadata for slot generation and resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosInputSourceProps {
    pub id: String,
    pub localized_name: Option<String>,
    pub is_ascii_capable: bool,
    pub languages: Vec<String>,
}

/// Snapshot of OS-level input source configuration used to auto-generate slot mappings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsInputSourceContext {
    /// All currently enabled & selectable keyboard input sources (`TISCreateInputSourceList`).
    pub enabled_sources: Vec<MacosInputSourceProps>,
    /// Primary ASCII-capable keyboard input source (`TISCopyCurrentASCIICapableKeyboardInputSource`).
    pub default_ascii_source_id: Option<String>,
    /// Representative input source IDs in OS preferred-language order
    /// (`Locale.preferredLanguages` -> `TISCopyInputSourceForLanguage`).
    pub preferred_language_source_ids: Vec<String>,
}

impl OsInputSourceContext {
    /// Build a map of OS `source_id` -> `localized_name` for annotated config rendering and UI.
    pub fn localized_names(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for src in &self.enabled_sources {
            if let Some(name) = &src.localized_name {
                if !name.trim().is_empty() {
                    map.insert(src.id.clone(), name.clone());
                }
            }
        }
        map
    }
}

/// Evaluated OS input source state ready for synchronization and UI display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeSnapshot {
    pub os_source_id: String,
    pub localized_name: Option<String>,
    /// Resolved protocol numeric source ID (`0..=254`, or `SOURCE_ID_UNMAPPED` = `0xFF`).
    pub source_id: u8,
    /// Short display badge for menu bar indicators (e.g. `"A"`, `"あ"`, `"한"`, `"?"`).
    pub badge: String,
}

impl ImeSnapshot {
    pub fn resolve(props: &MacosInputSourceProps, slots: &[InputSourceSlot]) -> Self {
        if let Some(slot) = slots.iter().find(|s| s.matches_os_source(&props.id)) {
            let badge = slot
                .badge
                .as_deref()
                .map(str::trim)
                .filter(|b| !b.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| infer_badge(props));
            Self {
                os_source_id: props.id.clone(),
                localized_name: props.localized_name.clone(),
                source_id: slot.id,
                badge,
            }
        } else {
            Self {
                os_source_id: props.id.clone(),
                localized_name: props.localized_name.clone(),
                source_id: SOURCE_ID_UNMAPPED,
                badge: "?".to_string(),
            }
        }
    }

    pub fn is_mapped(&self) -> bool {
        self.source_id != SOURCE_ID_UNMAPPED
    }
}

/// Deterministically generate `InputSourceSlot` entries from all currently enabled & selectable
/// OS keyboard input sources without dropping or merging any enabled source.
///
/// Ordering (language-agnostic):
/// 1. OS primary ASCII-capable input source (`default_ascii_source_id`, or first ASCII-capable by ID).
/// 2. Representative sources in OS preferred-language order (`preferred_language_source_ids`).
/// 3. All remaining enabled & selectable sources sorted by OS `source_id` ascending.
pub fn generate_slots_from_os(ctx: &OsInputSourceContext) -> Vec<InputSourceSlot> {
    let mut by_id: BTreeMap<&str, &MacosInputSourceProps> = BTreeMap::new();
    for props in &ctx.enabled_sources {
        if !props.id.trim().is_empty() {
            by_id.entry(props.id.as_str()).or_insert(props);
        }
    }

    let mut ordered: Vec<&MacosInputSourceProps> = Vec::with_capacity(by_id.len());
    let mut placed: BTreeSet<&str> = BTreeSet::new();

    // 1. OS default ASCII-capable source (or deterministic ASCII fallback).
    if let Some(default_ascii) = ctx.default_ascii_source_id.as_deref() {
        if let Some(props) = by_id.get(default_ascii) {
            ordered.push(props);
            placed.insert(props.id.as_str());
        }
    }
    if ordered.is_empty() {
        if let Some(props) = by_id.values().find(|p| p.is_ascii_capable) {
            ordered.push(props);
            placed.insert(props.id.as_str());
        }
    }

    // 2. Preferred-language representative sources in OS preference order.
    for pref_id in &ctx.preferred_language_source_ids {
        if let Some(props) = by_id.get(pref_id.as_str()) {
            if placed.insert(props.id.as_str()) {
                ordered.push(props);
            }
        }
    }

    // 3. Every remaining enabled source, sorted deterministically by `source_id`.
    for (id, props) in &by_id {
        if placed.insert(*id) {
            ordered.push(props);
        }
    }

    // Cap at 255 slots (`0..=254`, reserving `0xFF` for `SOURCE_ID_UNMAPPED`).
    ordered
        .into_iter()
        .take(SOURCE_ID_UNMAPPED as usize)
        .enumerate()
        .map(|(idx, props)| InputSourceSlot {
            id: idx as u8,
            source_id: props.id.clone(),
            badge: Some(infer_badge(props)),
            match_ids: Vec::new(),
        })
        .collect()
}

/// Infer a compact menu bar indicator badge from macOS TIS metadata.
pub fn infer_badge(props: &MacosInputSourceProps) -> String {
    let id = props.id.as_str();

    // Specific well-known Japanese sub-modes.
    if id.contains("HalfWidthKana") {
        return "ｱ".to_string();
    }
    if id.contains("Katakana") {
        return "ア".to_string();
    }
    if id.contains("FullWidthRoman") {
        return "Ａ".to_string();
    }
    if id.contains("Roman") || id.contains("Alphanumeric") || id.ends_with(".ABC") || id.ends_with(".US") {
        return "A".to_string();
    }

    // Primary language heuristics.
    if has_primary_lang(props, "ja") {
        return "あ".to_string();
    }
    if has_primary_lang(props, "ko") {
        return "한".to_string();
    }
    if id.contains("SCIM") || has_lang_prefix(props, "zh-Hans") || has_lang_prefix(props, "zh_Hans") {
        return "简".to_string();
    }
    if id.contains("TCIM") || has_lang_prefix(props, "zh-Hant") || has_lang_prefix(props, "zh_Hant") {
        return "繁".to_string();
    }
    if has_primary_lang(props, "zh") {
        return "中".to_string();
    }

    // ASCII-capable English layout fallback.
    if props.is_ascii_capable && props.languages.first().is_some_and(|l| l == "en" || l.starts_with("en-") || l.starts_with("en_")) {
        return "A".to_string();
    }

    // Use first primary language tag (2-letter uppercase, e.g. "DE", "FR", "RU").
    if let Some(first_lang) = props.languages.first() {
        let base = first_lang
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .trim();
        if base.len() == 2 && base.bytes().all(|b| b.is_ascii_alphabetic()) {
            return base.to_ascii_uppercase();
        }
    }

    // Fall back to first character of localized name or source ID tail.
    if let Some(name) = props.localized_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return name.chars().take(2).collect();
    }

    id.rsplit('.')
        .next()
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(2).collect())
        .unwrap_or_else(|| "?".to_string())
}

fn has_primary_lang(props: &MacosInputSourceProps, code: &str) -> bool {
    props.languages.first().is_some_and(|lang| {
        lang == code
            || lang.starts_with(&format!("{code}-"))
            || lang.starts_with(&format!("{code}_"))
    })
}

fn has_lang_prefix(props: &MacosInputSourceProps, prefix: &str) -> bool {
    props.languages.iter().any(|lang| lang.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(id: &str, name: &str, ascii: bool, langs: &[&str]) -> MacosInputSourceProps {
        MacosInputSourceProps {
            id: id.to_string(),
            localized_name: Some(name.to_string()),
            is_ascii_capable: ascii,
            languages: langs.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn generates_all_enabled_sources_without_dropping_submodes() {
        let ctx = OsInputSourceContext {
            enabled_sources: vec![
                props(
                    "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana",
                    "カタカナ",
                    false,
                    &["ja"],
                ),
                props(
                    "com.apple.inputmethod.Korean.2SetKorean",
                    "2-Set Korean",
                    false,
                    &["ko"],
                ),
                props(
                    "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese",
                    "ひらがな",
                    false,
                    &["ja"],
                ),
                props(
                    "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.FullWidthRoman",
                    "全角英数",
                    false,
                    &["ja"],
                ),
                props("com.apple.keylayout.ABC", "ABC", true, &["en", "de", "fr"]),
            ],
            default_ascii_source_id: Some("com.apple.keylayout.ABC".to_string()),
            preferred_language_source_ids: vec![
                "com.apple.keylayout.ABC".to_string(),
                "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".to_string(),
            ],
        };

        let slots = generate_slots_from_os(&ctx);
        assert_eq!(slots.len(), 5);

        // 0: default ASCII
        assert_eq!(slots[0].id, 0);
        assert_eq!(slots[0].source_id, "com.apple.keylayout.ABC");
        assert_eq!(slots[0].badge.as_deref(), Some("A"));

        // 1: next preferred language representative (Japanese Hiragana)
        assert_eq!(slots[1].id, 1);
        assert_eq!(
            slots[1].source_id,
            "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese"
        );
        assert_eq!(slots[1].badge.as_deref(), Some("あ"));

        // 2..=4: remaining enabled sources sorted by source_id ascending, none dropped!
        assert_eq!(slots[2].id, 2);
        assert_eq!(
            slots[2].source_id,
            "com.apple.inputmethod.Korean.2SetKorean"
        );
        assert_eq!(slots[2].badge.as_deref(), Some("한"));

        assert_eq!(slots[3].id, 3);
        assert_eq!(
            slots[3].source_id,
            "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.FullWidthRoman"
        );
        assert_eq!(slots[3].badge.as_deref(), Some("Ａ"));

        assert_eq!(slots[4].id, 4);
        assert_eq!(
            slots[4].source_id,
            "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana"
        );
        assert_eq!(slots[4].badge.as_deref(), Some("ア"));
    }

    #[test]
    fn ordering_adapts_to_non_japanese_os_language_preferences() {
        let ctx = OsInputSourceContext {
            enabled_sources: vec![
                props("com.apple.keylayout.German", "German", true, &["de"]),
                props("com.apple.inputmethod.SCIM.ITABC", "Pinyin - Simplified", false, &["zh-Hans"]),
                props("com.apple.keylayout.ABC", "ABC", true, &["en"]),
            ],
            default_ascii_source_id: Some("com.apple.keylayout.German".to_string()),
            preferred_language_source_ids: vec![
                "com.apple.keylayout.German".to_string(),
                "com.apple.inputmethod.SCIM.ITABC".to_string(),
                "com.apple.keylayout.ABC".to_string(),
            ],
        };

        let slots = generate_slots_from_os(&ctx);
        assert_eq!(slots[0].source_id, "com.apple.keylayout.German");
        assert_eq!(slots[0].badge.as_deref(), Some("DE"));
        assert_eq!(slots[1].source_id, "com.apple.inputmethod.SCIM.ITABC");
        assert_eq!(slots[1].badge.as_deref(), Some("简"));
        assert_eq!(slots[2].source_id, "com.apple.keylayout.ABC");
        assert_eq!(slots[2].badge.as_deref(), Some("A"));
    }

    #[test]
    fn resolve_maps_known_match_ids_and_unmapped() {
        let slots = vec![
            InputSourceSlot {
                id: 0,
                source_id: "com.apple.keylayout.ABC".to_string(),
                badge: Some("EN".to_string()),
                match_ids: Vec::new(),
            },
            InputSourceSlot {
                id: 1,
                source_id: "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".to_string(),
                badge: Some("あ".to_string()),
                match_ids: vec![
                    "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana".to_string(),
                ],
            },
        ];

        let s0 = ImeSnapshot::resolve(
            &props("com.apple.keylayout.ABC", "ABC", true, &["en"]),
            &slots,
        );
        assert_eq!(s0.source_id, 0);
        assert_eq!(s0.badge, "EN");

        let s1 = ImeSnapshot::resolve(
            &props(
                "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese.Katakana",
                "カタカナ",
                false,
                &["ja"],
            ),
            &slots,
        );
        assert_eq!(s1.source_id, 1);
        assert_eq!(s1.badge, "あ");

        let unmapped = ImeSnapshot::resolve(
            &props("com.apple.inputmethod.Korean.2SetKorean", "2-Set Korean", false, &["ko"]),
            &slots,
        );
        assert_eq!(unmapped.source_id, SOURCE_ID_UNMAPPED);
        assert!(!unmapped.is_mapped());
        assert_eq!(unmapped.badge, "?");
    }
}
