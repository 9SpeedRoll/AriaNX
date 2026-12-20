use serde_json::Value;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub const APP_LOCALES: [(&str, &str); 12] = [
    ("auto", "System"),
    ("en-US", "English"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("pt-BR", "Português (Brasil)"),
    ("ru", "Русский"),
    ("zh-Hans", "简体中文"),
    ("zh-Hant", "繁體中文"),
];

pub fn normalize_app_locale(value: &str) -> &'static str {
    APP_LOCALES
        .iter()
        .find(|(code, _)| *code == value)
        .map_or("auto", |option| option.0)
}

pub fn settings_path_candidates(home: impl AsRef<Path>) -> [PathBuf; 2] {
    ["Artemis-Switch", "Moonlight-Switch"]
        .map(|folder| home.as_ref().join(folder).join("settings.json"))
}

/// Read the preference before opening the UI, falling back to the legacy path
/// only if the newer document is missing or unreadable.
pub fn peek_app_locale(paths: impl IntoIterator<Item = impl AsRef<Path>>) -> &'static str {
    for path in paths {
        let Ok(file) = File::open(path) else {
            continue;
        };
        let mut bytes = Vec::new();
        const MAX_BYTES: usize = 4 * 1024 * 1024;
        if file
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() > MAX_BYTES
        {
            continue;
        }
        if let Ok(doc @ Value::Object(_)) = serde_json::from_slice(&bytes) {
            return normalize_app_locale(
                doc["settings"]["app_locale"].as_str().unwrap_or_default(),
            );
        }
    }
    "auto"
}

fn system_code(tag: &str) -> &'static str {
    let tag = tag
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .replace('_', "-")
        .to_ascii_lowercase();
    let mut parts = tag.split('-');
    match parts.next().unwrap_or_default() {
        "zh" if parts.any(|part| matches!(part, "tw" | "hk" | "mo" | "hant")) => "zh-Hant",
        "zh" => "zh-Hans",
        "pt" => "pt-BR",
        other => match normalize_app_locale(other) {
            "auto" => "en-US",
            code => code,
        },
    }
}

fn source(code: &str) -> &'static str {
    macro_rules! resource {
        ($code:literal) => {
            include_str!(concat!("../../../../resources/i18n/", $code, "/main.json"))
        };
    }
    match code {
        "fr" => resource!("fr"),
        "de" => resource!("de"),
        "es" => resource!("es"),
        "it" => resource!("it"),
        "ja" => resource!("ja"),
        "ko" => resource!("ko"),
        "pt-BR" => resource!("pt-BR"),
        "ru" => resource!("ru"),
        "zh-Hans" => resource!("zh-Hans"),
        "zh-Hant" => resource!("zh-Hant"),
        _ => resource!("en-US"),
    }
}

fn find<'a>(doc: &'a Value, key: &str) -> Option<&'a str> {
    let mut node = doc;
    for segment in key.split('/') {
        node = node.get(segment)?;
    }
    node.as_str().filter(|value| !value.is_empty())
}

/// Only the requested translation and its English fallback are decoded.
pub struct Catalog {
    code: &'static str,
    translation: Option<Value>,
    english: Value,
}

impl Catalog {
    pub fn new(preference: &str, system_locale: &str) -> serde_json::Result<Self> {
        let code = match normalize_app_locale(preference) {
            "auto" => system_code(system_locale),
            chosen => chosen,
        };
        let english = serde_json::from_str(source("en-US"))?;
        let translation = if code == "en-US" {
            None
        } else {
            Some(serde_json::from_str(source(code))?)
        };
        Ok(Self {
            code,
            translation,
            english,
        })
    }
    pub fn code(&self) -> &'static str {
        self.code
    }
    pub(crate) fn translated(&self, path: &str) -> Option<&str> {
        self.translation.as_ref().and_then(|doc| find(doc, path))
    }
    pub fn get<'a>(&'a self, key: &'a str) -> &'a str {
        let path = key.strip_prefix("@i18n/").unwrap_or(key);
        self.translated(path)
            .or_else(|| find(&self.english, path))
            .unwrap_or(key)
    }
    /// Single-byte console text must remain readable without shared fonts.
    pub fn ascii_label<'a>(&'a self, key: &'a str) -> &'a str {
        let label = self.get(key);
        if label.is_ascii() {
            return label;
        }
        find(&self.english, key.strip_prefix("@i18n/").unwrap_or(key)).unwrap_or(key)
    }
    pub fn language_labels(&self) -> [&str; 12] {
        APP_LOCALES.map(|(code, name)| {
            if code == "auto" {
                self.get("settings/language_system")
            } else {
                name
            }
        })
    }
    pub fn builtin_layout_titles(&self) -> [String; 2] {
        [
            "settings/keys_mapping_default",
            "settings/keys_mapping_swap",
        ]
        .map(|key| self.get(key).into())
    }
    /// Resources currently have one placeholder per message.
    pub fn format(&self, key: &str, value: impl std::fmt::Display) -> String {
        let text = self.get(key);
        let value = value.to_string();
        if text.contains("{:X}") {
            return match value.parse::<u32>() {
                Ok(number) => text.replacen("{:X}", &format!("{number:X}"), 1),
                Err(_) => text.into(),
            };
        }
        if text.contains("{0}") {
            text.replacen("{0}", &value, 1)
        } else {
            text.replacen("{}", &value, 1)
        }
    }
}
