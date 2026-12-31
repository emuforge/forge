//! **16-language internationalization** for [`crate::ingame`].
//!
//! Embeds the compact in-game subset (`common`, `core_setting`, `game_menu`) synced from
//! `emuforge/frontend/assets/i18n/*.json` across all 16 supported locales:
//! `en`, `es`, `pt`, `fr`, `de`, `it`, `nl`, `pl`, `ru`, `tr`, `vi`, `da`, `ja`, `zh-CN`,
//! `zh-TW`, `ko`.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use serde_json::Value;

/// Every UI language supported by the emuforge mini-frontend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Locale {
    /// English (source language and fallback).
    #[default]
    En = 0,
    /// Spanish.
    Es = 1,
    /// Portuguese.
    Pt = 2,
    /// French.
    Fr = 3,
    /// German.
    De = 4,
    /// Italian.
    It = 5,
    /// Dutch.
    Nl = 6,
    /// Polish.
    Pl = 7,
    /// Russian.
    Ru = 8,
    /// Turkish.
    Tr = 9,
    /// Vietnamese.
    Vi = 10,
    /// Danish.
    Da = 11,
    /// Japanese.
    Ja = 12,
    /// Chinese, Simplified.
    ZhCn = 13,
    /// Chinese, Traditional.
    ZhTw = 14,
    /// Korean.
    Ko = 15,
}

impl Locale {
    /// Number of supported locales.
    pub const COUNT: usize = 16;

    /// All supported locales in display order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::En,
        Self::Es,
        Self::Pt,
        Self::Fr,
        Self::De,
        Self::It,
        Self::Nl,
        Self::Pl,
        Self::Ru,
        Self::Tr,
        Self::Vi,
        Self::Da,
        Self::Ja,
        Self::ZhCn,
        Self::ZhTw,
        Self::Ko,
    ];

    /// Canonical BCP-47 tag.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Es => "es",
            Self::Pt => "pt",
            Self::Fr => "fr",
            Self::De => "de",
            Self::It => "it",
            Self::Nl => "nl",
            Self::Pl => "pl",
            Self::Ru => "ru",
            Self::Tr => "tr",
            Self::Vi => "vi",
            Self::Da => "da",
            Self::Ja => "ja",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::Ko => "ko",
        }
    }

    /// Native display name of the language (shown in the Language selector).
    #[must_use]
    pub const fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Es => "Español",
            Self::Pt => "Português",
            Self::Fr => "Français",
            Self::De => "Deutsch",
            Self::It => "Italiano",
            Self::Nl => "Nederlands",
            Self::Pl => "Polski",
            Self::Ru => "Русский",
            Self::Tr => "Türkçe",
            Self::Vi => "Tiếng Việt",
            Self::Da => "Dansk",
            Self::Ja => "日本語",
            Self::ZhCn => "简体中文",
            Self::ZhTw => "繁體中文",
            Self::Ko => "한국어",
        }
    }

    /// Parses a BCP-47 tag or OS locale string into a supported [`Locale`].
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let clean = trimmed.split(['.', '@']).next().unwrap_or(trimmed).replace('_', "-");
        let lower = clean.to_ascii_lowercase();
        let mut parts = lower.split('-');
        let lang = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        Some(match lang {
            "en" => Self::En,
            "es" => Self::Es,
            "pt" => Self::Pt,
            "fr" => Self::Fr,
            "de" => Self::De,
            "it" => Self::It,
            "nl" => Self::Nl,
            "pl" => Self::Pl,
            "ru" => Self::Ru,
            "tr" => Self::Tr,
            "vi" => Self::Vi,
            "da" => Self::Da,
            "ja" | "jp" => Self::Ja,
            "ko" | "kr" => Self::Ko,
            "zh" => {
                if rest.iter().any(|p| matches!(*p, "tw" | "hk" | "mo" | "hant")) {
                    Self::ZhTw
                } else {
                    Self::ZhCn
                }
            }
            _ => return None,
        })
    }

    /// Resolves a prioritized list of locale hints, falling back to [`Locale::En`].
    #[must_use]
    pub fn resolve<S: AsRef<str>>(hints: &[S]) -> Self {
        for hint in hints {
            if let Some(loc) = Self::parse(hint.as_ref()) {
                return loc;
            }
        }
        Self::En
    }

    fn from_u8(v: u8) -> Self {
        Self::ALL.get(usize::from(v)).copied().unwrap_or(Self::En)
    }

    const fn raw_json(self) -> &'static str {
        match self {
            Self::En => include_str!("../../assets/i18n/en.json"),
            Self::Es => include_str!("../../assets/i18n/es.json"),
            Self::Pt => include_str!("../../assets/i18n/pt.json"),
            Self::Fr => include_str!("../../assets/i18n/fr.json"),
            Self::De => include_str!("../../assets/i18n/de.json"),
            Self::It => include_str!("../../assets/i18n/it.json"),
            Self::Nl => include_str!("../../assets/i18n/nl.json"),
            Self::Pl => include_str!("../../assets/i18n/pl.json"),
            Self::Ru => include_str!("../../assets/i18n/ru.json"),
            Self::Tr => include_str!("../../assets/i18n/tr.json"),
            Self::Vi => include_str!("../../assets/i18n/vi.json"),
            Self::Da => include_str!("../../assets/i18n/da.json"),
            Self::Ja => include_str!("../../assets/i18n/ja.json"),
            Self::ZhCn => include_str!("../../assets/i18n/zh-CN.json"),
            Self::ZhTw => include_str!("../../assets/i18n/zh-TW.json"),
            Self::Ko => include_str!("../../assets/i18n/ko.json"),
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Locale::En as u8);
static GENERATION: AtomicU64 = AtomicU64::new(1);

struct Tables {
    by_locale: [HashMap<String, &'static str>; Locale::COUNT],
}

static TABLES: OnceLock<Tables> = OnceLock::new();

fn flatten(prefix: &str, value: &Value, out: &mut HashMap<String, &'static str>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let next = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&next, v, out);
            }
        }
        Value::String(s) => {
            let leaked: &'static str = Box::leak(s.clone().into_boxed_str());
            out.insert(prefix.to_owned(), leaked);
        }
        _ => {}
    }
}

fn tables() -> &'static Tables {
    TABLES.get_or_init(|| {
        let mut by_locale: [HashMap<String, &'static str>; Locale::COUNT] =
            std::array::from_fn(|_| HashMap::new());
        for loc in Locale::ALL {
            if let Ok(val) = serde_json::from_str::<Value>(loc.raw_json()) {
                flatten("", &val, &mut by_locale[loc as usize]);
            }
        }
        Tables { by_locale }
    })
}

/// Returns the active [`Locale`].
#[must_use]
pub fn current() -> Locale {
    Locale::from_u8(CURRENT.load(Ordering::Relaxed))
}

/// Monotonic generation counter bumped whenever the active locale changes.
#[must_use]
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Sets the active [`Locale`].
pub fn set_locale(locale: Locale) {
    let prev = CURRENT.swap(locale as u8, Ordering::Relaxed);
    if prev != locale as u8 {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Detects the OS locale once on native targets and activates it.
pub fn init_system_locale() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let hints = crate::locale::system_locales();
        set_locale(Locale::resolve(&hints));
    });
}

/// Looks up a dotted translation key for the active locale, falling back to English, then `key`.
#[must_use]
pub fn t(key: &'static str) -> &'static str {
    let all = tables();
    let idx = current() as usize;
    all.by_locale[idx]
        .get(key)
        .copied()
        .or_else(|| all.by_locale[Locale::En as usize].get(key).copied())
        .unwrap_or(key)
}

/// Looks up a dynamic translation key for the active locale, returning `fallback` if absent.
#[must_use]
pub fn t_or<'a>(key: &str, fallback: &'a str) -> &'a str {
    let all = tables();
    let idx = current() as usize;
    all.by_locale[idx]
        .get(key)
        .copied()
        .or_else(|| all.by_locale[Locale::En as usize].get(key).copied())
        .unwrap_or(fallback)
}

/// Looks up a translation key and replaces `{name}` placeholders.
#[must_use]
pub fn tf(key: &'static str, args: &[(&str, &str)]) -> String {
    let mut s = t(key).to_owned();
    for &(name, value) in args {
        let needle = format!("{{{name}}}");
        if s.contains(&needle) {
            s = s.replace(&needle, value);
        }
    }
    s
}
