//! English and Simplified Chinese UI strings. Missing keys fall back to English.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::LazyLock;

/// (code, autonym, embedded TOML). The order is the order of the Language menu.
pub const LOCALES: &[(&str, &str, &str)] = &[
    ("en", "English", include_str!("../locales/en.toml")),
    ("zh", "简体中文", include_str!("../locales/zh.toml")),
];

static ENGLISH: LazyLock<HashMap<String, String>> = LazyLock::new(|| parse(LOCALES[0]));
static CHINESE: LazyLock<HashMap<String, String>> = LazyLock::new(|| parse(LOCALES[1]));

thread_local! {
    static USE_CHINESE: Cell<bool> = const { Cell::new(false) };
}

fn flatten(key: String, v: toml::Value, out: &mut HashMap<String, String>) {
    match v {
        toml::Value::Table(t) => {
            for (k, v) in t {
                flatten(format!("{key}.{k}"), v, out);
            }
        }
        toml::Value::String(s) => {
            out.insert(key, s);
        }
        other => {
            out.insert(key, other.to_string());
        }
    }
}

fn parse_document(text: &str) -> Result<HashMap<String, String>, toml::de::Error> {
    let mut out = HashMap::new();
    for (key, value) in toml::from_str::<toml::Table>(text)? {
        flatten(key, value, &mut out);
    }
    Ok(out)
}

fn parse((code, _, text): (&str, &str, &str)) -> HashMap<String, String> {
    parse_document(text).unwrap_or_else(|e| {
        crate::log!("locale {code}: parse error: {e}");
        HashMap::new()
    })
}

/// Unrecognized values display English without changing the saved setting.
pub fn language_index(code: &str) -> usize {
    LOCALES.iter().position(|&(id, _, _)| id == code).unwrap_or(0)
}

pub fn set_language(code: &str) {
    USE_CHINESE.set(language_index(code) == 1);
}

pub fn current_language() -> &'static str {
    LOCALES[usize::from(USE_CHINESE.get())].0
}

pub fn t(key: &str) -> String {
    if USE_CHINESE.get() && let Some(s) = CHINESE.get(key) {
        return s.clone();
    }
    ENGLISH.get(key).cloned().unwrap_or_else(|| key.to_owned())
}

/// `t(key)` with `{name}` placeholders replaced.
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    let mut s = t(key);
    for (name, value) in args {
        s = s.replace(&format!("{{{name}}}"), value);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_english_and_simplified_chinese_are_selectable() {
        assert_eq!(LOCALES.iter().map(|locale| locale.0).collect::<Vec<_>>(), ["en", "zh"]);
        set_language("zh");
        assert_eq!(t("menu.settings"), "设置");
        set_language("en");
        assert_eq!(t("menu.settings"), "Settings");
        assert_eq!(t("unknown.key"), "unknown.key");
    }

    /// Every locale's hot-spot tooltip keeps both guidance-range placeholders, which the
    /// code fills in the selected unit (they are differences, not readings).
    #[test]
    fn hotspot_tip_carries_both_placeholders_in_every_locale() {
        for (code, _, text) in LOCALES {
            let tip = text
                .lines()
                .find(|l| l.trim_start().starts_with("hotspot_tip"))
                .unwrap_or_else(|| panic!("{code} has no hotspot_tip"));
            assert!(tip.contains("{gap}") && tip.contains("{big}"), "{code}");
        }
    }

    /// Every embedded locale parses and carries exactly the English key set with the same
    /// placeholders.
    #[test]
    fn locales_are_complete() {
        let en = &*ENGLISH;
        assert!(!en.is_empty());
        for (code, _, text) in LOCALES {
            let table = parse_document(text).unwrap_or_else(|e| panic!("{code}: {e}"));
            for (key, value) in en {
                let other = table.get(key).unwrap_or_else(|| panic!("{code}: missing {key}"));
                for ph in value.split('{').skip(1).filter_map(|s| s.split('}').next()) {
                    assert!(other.contains(&format!("{{{ph}}}")), "{code}: {key} lacks {{{ph}}}");
                }
            }
            for key in table.keys() {
                assert!(en.contains_key(key), "{code}: extra key {key}");
            }
        }
    }
}
