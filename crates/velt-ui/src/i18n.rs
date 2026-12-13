//! Runtime UI language switch. English is the default; Chinese comes from an
//! embedded translation table keyed by the authored Chinese literals.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    En = 0,
    Zh = 1,
}

impl Language {
    pub const fn from_u8(v: u8) -> Self {
        if v == 1 { Self::Zh } else { Self::En }
    }
}

static LANGUAGE: AtomicU8 = AtomicU8::new(Language::En as u8);

pub fn language() -> Language {
    Language::from_u8(LANGUAGE.load(Ordering::Relaxed))
}

pub fn set_language(language: Language) {
    LANGUAGE.store(language as u8, Ordering::Relaxed);
}

fn table() -> &'static HashMap<&'static str, &'static str> {
    static TABLE: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = HashMap::new();
        for line in include_str!("i18n_en.tsv").lines() {
            let Some((zh, en)) = line.split_once('\t') else {
                continue;
            };
            if !zh.is_empty() && !en.is_empty() {
                map.insert(zh, en);
            }
        }
        map
    })
}

/// Translates an authored UI literal. Unknown text (process names, errors)
/// passes through unchanged.
pub fn tr(text: &str) -> &str {
    if language() == Language::En {
        table().get(text).copied().unwrap_or(text)
    } else {
        text
    }
}
