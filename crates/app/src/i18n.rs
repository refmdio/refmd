//! The interface's languages (requirement 2.6): English and Japanese.
//! Messages live in `locales/app.yml`, keyed by stable identifiers, each with
//! an English and a Japanese text; `%{name}` marks a value filled in. The
//! language follows the system's, or the user's choice on this device. GPUI
//! Kit's own components follow the same choice.

use std::borrow::Cow;

pub use rust_i18n::t;

/// A language of the interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    English,
    Japanese,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::English, Self::Japanese];

    /// The language tag of the catalog.
    pub fn tag(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Japanese => "ja",
        }
    }

    /// The language of a tag such as `ja-JP` or `en_US.UTF-8`, if it is one
    /// of the interface's.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let primary = tag
            .split(['-', '_', '.', '@'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match primary.as_str() {
            "ja" => Some(Self::Japanese),
            "en" => Some(Self::English),
            _ => None,
        }
    }

    /// The language's own name, as the language menu shows it.
    pub fn name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Japanese => "日本語",
        }
    }
}

/// Chooses the interface's language: the user's choice, else the system's
/// if the interface has it, else English. Returns the language chosen.
pub fn apply(choice: Option<Language>, system: Option<&str>) -> Language {
    let language = choice
        .or_else(|| system.and_then(Language::from_tag))
        .unwrap_or(Language::English);
    rust_i18n::set_locale(language.tag());
    language
}

/// A message in the interface's language.
pub fn tr(key: &str) -> gpui_kit::SharedString {
    rust_i18n::t!(key).into_owned().into()
}

/// A message with values filled in for its `%{name}` marks.
pub fn tr_with(key: &str, values: &[(&str, &str)]) -> gpui_kit::SharedString {
    let mut text = rust_i18n::t!(key).into_owned();
    for (name, value) in values {
        text = text.replace(&format!("%{{{name}}}"), value);
    }
    text.into()
}

/// The interface's language now.
pub fn current() -> Language {
    Language::from_tag(&rust_i18n::locale()).unwrap_or(Language::English)
}

/// The system's language, as a tag.
#[cfg(not(target_arch = "wasm32"))]
pub fn system_language() -> Option<String> {
    sys_locale::get_locale()
}

/// A message about a number of things: the key's `one` text for one in
/// languages that distinguish it, its `other` text otherwise, with
/// `%{count}` filled in.
pub fn count(key: &str, count: usize) -> String {
    count_in(current(), key, count)
}

/// [`count`] in a given language.
pub fn count_in(language: Language, key: &str, count: usize) -> String {
    // Japanese does not inflect for number.
    let form = if count == 1 && language == Language::English {
        "one"
    } else {
        "other"
    };
    let text: Cow<'_, str> = rust_i18n::t!(format!("{key}.{form}"), locale = language.tag());
    text.replace("%{count}", &format_number_in(language, count as u64))
}

/// A whole number with the language's digit grouping.
pub fn format_number_in(_language: Language, number: u64) -> String {
    // English and Japanese both group digits by three with commas.
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Language, count_in, format_number_in};

    #[test]
    fn reads_language_tags() {
        assert_eq!(Language::from_tag("ja-JP"), Some(Language::Japanese));
        assert_eq!(Language::from_tag("ja_JP.UTF-8"), Some(Language::Japanese));
        assert_eq!(Language::from_tag("en-GB"), Some(Language::English));
        assert_eq!(Language::from_tag("fr-FR"), None);
    }

    #[test]
    fn counts_and_numbers() {
        assert_eq!(
            count_in(Language::English, "count.documents", 1),
            "1 document"
        );
        assert_eq!(
            count_in(Language::English, "count.documents", 1200),
            "1,200 documents"
        );
        assert_eq!(
            count_in(Language::Japanese, "count.documents", 3),
            "3 件の文書"
        );
        assert_eq!(format_number_in(Language::Japanese, 1_234_567), "1,234,567");
    }

    /// Every message has an English and a Japanese text, and both name the
    /// same values.
    #[test]
    fn every_message_is_in_both_languages() {
        let catalog = include_str!("../locales/app.yml");
        let mut key: Option<&str> = None;
        let mut texts: Vec<(&str, &str)> = Vec::new();
        let mut checked = 0;
        let mut check = |key: Option<&str>, texts: &mut Vec<(&str, &str)>| {
            let Some(key) = key else {
                return;
            };
            let english = texts.iter().find(|(tag, _)| *tag == "en");
            let japanese = texts.iter().find(|(tag, _)| *tag == "ja");
            let (Some((_, english)), Some((_, japanese))) = (english, japanese) else {
                panic!("{key} needs both an en and a ja text");
            };
            let values = |text: &str| {
                let mut names: Vec<String> = text
                    .split("%{")
                    .skip(1)
                    .filter_map(|rest| rest.split_once('}').map(|(name, _)| name.to_owned()))
                    .collect();
                names.sort();
                names
            };
            assert_eq!(values(english), values(japanese), "{key}");
            texts.clear();
            checked += 1;
        };
        for line in catalog.lines() {
            if line.starts_with('_') || line.trim().is_empty() || line.trim_start().starts_with('#')
            {
                continue;
            }
            if !line.starts_with(' ') {
                check(key.take(), &mut texts);
                key = Some(line.trim_end_matches(':'));
            } else if let Some((tag, text)) = line.trim().split_once(": ") {
                texts.push((tag, text));
            }
        }
        check(key.take(), &mut texts);
        assert!(checked > 10);
    }
}
