//! The interface's languages (requirement 2.6). Each language is one
//! catalog, `locales/<tag>.yml`, whose file name is its BCP 47 tag and whose
//! keys every catalog shares; `%{name}` marks a value filled in, and the key
//! `language.name` is the language's name in itself. Adding a language adds
//! a catalog and nothing else here. Counts take the language's plural forms
//! and numbers its digits and grouping, from CLDR through ICU4X; times use
//! the catalog's own pattern. The language follows the system's, or the
//! user's choice on this device. GPUI Kit's own components follow the same
//! choice, falling back from a region to its language and then to English.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use icu_decimal::DecimalFormatter;
use icu_decimal::input::Decimal;
use icu_locale_core::Locale;
use icu_plurals::{PluralCategory, PluralRules};

/// A language of the interface: one of the catalogs, by its tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Language(&'static str);

/// The catalog every other falls back to.
const FALLBACK: &str = "en";

/// The tags of the catalogs.
fn catalogs() -> &'static [&'static str] {
    static TAGS: OnceLock<Vec<&'static str>> = OnceLock::new();
    TAGS.get_or_init(|| {
        let mut tags: Vec<&'static str> = rust_i18n::available_locales!()
            .into_iter()
            .map(|tag| &*Box::leak(tag.into_owned().into_boxed_str()))
            .collect();
        // The fallback first, then by tag.
        tags.sort_by_key(|tag| (*tag != FALLBACK, *tag));
        tags
    })
}

/// The parts of a language tag that choose a catalog: its language, script,
/// and region, in lower case. `ja_JP.UTF-8@euro` reads as `ja`, `jp`.
fn subtags(tag: &str) -> (String, Option<String>, Option<String>) {
    let tag = tag.split(['.', '@']).next().unwrap_or_default();
    let mut parts = tag.split(['-', '_']).map(str::to_ascii_lowercase);
    let language = parts.next().unwrap_or_default();
    let (mut script, mut region) = (None, None);
    for part in parts {
        match part.len() {
            4 if script.is_none() && region.is_none() => script = Some(part),
            2 | 3 if region.is_none() && part.chars().all(|c| c.is_ascii_alphanumeric()) => {
                region = Some(part)
            }
            _ => {}
        }
    }
    (language, script, region)
}

/// The region a script implies for languages written in more than one, as
/// Chinese is: Traditional with Taiwan, Simplified with mainland China.
fn script_region(language: &str, script: &str) -> Option<&'static str> {
    match (language, script) {
        ("zh", "hant") => Some("tw"),
        ("zh", "hans") => Some("cn"),
        _ => None,
    }
}

impl Language {
    /// The catalog every other falls back to, English.
    const ENGLISH: Self = Self(FALLBACK);

    /// Every language the interface has, English first.
    pub fn all() -> Vec<Self> {
        catalogs().iter().map(|tag| Self(tag)).collect()
    }

    /// The tag of the language's catalog, such as `ja` or `zh-CN`.
    pub fn tag(self) -> &'static str {
        self.0
    }

    /// The catalog that best serves a BCP 47 tag, such as `ja-JP`,
    /// `en_US.UTF-8`, or `zh-Hant-HK`: the same language and region; the
    /// region the script implies; the language alone; or another region of
    /// the language. `None` when no catalog is in that language.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let (language, script, region) = subtags(tag);
        if language.is_empty() {
            return None;
        }
        let same_language: Vec<(&'static str, Option<String>)> = catalogs()
            .iter()
            .filter_map(|catalog| {
                let (catalog_language, _, catalog_region) = subtags(catalog);
                (catalog_language == language).then_some((*catalog, catalog_region))
            })
            .collect();
        let with_region = |wanted: &str| {
            same_language
                .iter()
                .find(|(_, catalog_region)| catalog_region.as_deref() == Some(wanted))
                .map(|(catalog, _)| Self(catalog))
        };
        // Do not cross the Simplified/Traditional Chinese script boundary when
        // an explicit Traditional script or region is requested and no
        // Traditional catalog is present; fall back to English instead.
        let explicit_traditional_zh = language == "zh"
            && (script.as_deref() == Some("hant")
                || matches!(region.as_deref(), Some("tw" | "hk" | "mo")));
        region
            .as_deref()
            .and_then(with_region)
            .or_else(|| {
                script
                    .as_deref()
                    .and_then(|script| script_region(&language, script))
                    .and_then(with_region)
            })
            .or_else(|| {
                same_language
                    .iter()
                    .find(|(_, catalog_region)| catalog_region.is_none())
                    .map(|(catalog, _)| Self(catalog))
            })
            .or_else(|| {
                (!explicit_traditional_zh)
                    .then(|| same_language.first().map(|(catalog, _)| Self(catalog)))
                    .flatten()
            })
    }

    /// The language's name in itself, as the language menu shows it.
    pub fn name(self) -> String {
        rust_i18n::t!("language.name", locale = self.0).into_owned()
    }

    fn locale(self) -> Locale {
        self.0.parse().unwrap_or(Locale::UNKNOWN)
    }
}

/// Chooses the interface's language: the user's choice, else the system's
/// if the interface has it, else English. Returns the language chosen.
pub fn apply(choice: Option<Language>, system: Option<&str>) -> Language {
    let language = choice
        .or_else(|| system.and_then(Language::from_tag))
        .unwrap_or(Language::ENGLISH);
    rust_i18n::set_locale(language.tag());
    gpui_kit::component::set_locale(language.tag());
    language
}

/// A message in the interface's language.
pub fn tr(key: &str) -> gpui_kit::SharedString {
    rust_i18n::t!(key).into_owned().into()
}

/// Every distinct translation of `key` in interface languages other than the
/// currently active one, so command search matches across languages (for
/// example typing `"daily"` in Japanese or `"デイリー"` in English).
pub fn tr_aliases(key: &str) -> Vec<gpui_kit::SharedString> {
    let current = tr(key);
    let mut aliases: Vec<gpui_kit::SharedString> = Vec::new();
    for language in Language::all() {
        let translated = rust_i18n::t!(key, locale = language.tag()).into_owned();
        if translated != current.as_ref() && !aliases.iter().any(|a| a.as_ref() == translated) {
            aliases.push(translated.into());
        }
    }
    aliases
}

/// A message with values filled in for its `%{name}` marks.
pub fn tr_with(key: &str, values: &[(&str, &str)]) -> gpui_kit::SharedString {
    fill(rust_i18n::t!(key).into_owned(), values).into()
}

fn fill(mut text: String, values: &[(&str, &str)]) -> String {
    for (name, value) in values {
        let mark = format!("%{{{name}}}");
        // A value that is a sentence of its own, such as an error message,
        // keeps one full stop where the message ends a sentence after it.
        for stop in [".", "。"] {
            let ended = value.trim_end_matches(['.', '。']);
            if ended.len() < value.len() {
                text = text.replace(&format!("{mark}{stop}"), &format!("{ended}{stop}"));
            }
        }
        text = text.replace(&mark, value);
    }
    text
}

/// The interface's language now.
pub fn current() -> Language {
    Language::from_tag(&rust_i18n::locale()).unwrap_or(Language::ENGLISH)
}

/// The system's language, as a tag.
#[cfg(not(target_arch = "wasm32"))]
pub fn system_language() -> Option<String> {
    sys_locale::get_locale()
}

/// A message about a number of things: the form of `key` for the count's
/// CLDR plural category (`key.one`, `key.few`, …), or `key.other` when the
/// catalog has no such form, with `%{count}` filled in.
pub fn count(key: &str, count: usize) -> String {
    count_in(current(), key, count)
}

/// [`count`] in a given language.
fn count_in(language: Language, key: &str, count: usize) -> String {
    let category = plural_category(language, count);
    let text = crate::_rust_i18n_try_translate(language.tag(), format!("{key}.{category}"))
        .unwrap_or_else(|| rust_i18n::t!(format!("{key}.other"), locale = language.tag()));
    fill(
        text.into_owned(),
        &[("count", &format_number_in(language, count as u64))],
    )
}

thread_local! {
    /// The plural rules and number formats of the languages in use.
    static RULES: RefCell<HashMap<&'static str, Option<PluralRules>>> = RefCell::default();
    static NUMBERS: RefCell<HashMap<&'static str, Option<DecimalFormatter>>> = RefCell::default();
}

/// The CLDR plural category of a count in a BCP 47 language tag (used by
/// plugin templates alongside the host's own catalogs).
pub(crate) fn plural_category_for_tag(tag: &str, count: usize) -> &'static str {
    let locale: Locale = tag.parse().unwrap_or_else(|_| "en".parse().unwrap());
    match PluralRules::try_new_cardinal(locale.into())
        .ok()
        .map(|rules| rules.category_for(count))
    {
        Some(PluralCategory::Zero) => "zero",
        Some(PluralCategory::One) => "one",
        Some(PluralCategory::Two) => "two",
        Some(PluralCategory::Few) => "few",
        Some(PluralCategory::Many) => "many",
        Some(PluralCategory::Other) | None => "other",
    }
}

/// The CLDR plural category of a count in a language.
fn plural_category(language: Language, count: usize) -> &'static str {
    RULES.with_borrow_mut(|rules| {
        let rules = rules
            .entry(language.tag())
            .or_insert_with(|| PluralRules::try_new_cardinal(language.locale().into()).ok());
        match rules.as_ref().map(|rules| rules.category_for(count)) {
            Some(PluralCategory::Zero) => "zero",
            Some(PluralCategory::One) => "one",
            Some(PluralCategory::Two) => "two",
            Some(PluralCategory::Few) => "few",
            Some(PluralCategory::Many) => "many",
            Some(PluralCategory::Other) | None => "other",
        }
    })
}

/// A whole number with the language's digits and grouping.
fn format_number_in(language: Language, number: u64) -> String {
    NUMBERS.with_borrow_mut(|numbers| {
        let formatter = numbers.entry(language.tag()).or_insert_with(|| {
            DecimalFormatter::try_new(language.locale().into(), Default::default()).ok()
        });
        match formatter {
            Some(formatter) => formatter.format(&Decimal::from(number)).to_string(),
            None => number.to_string(),
        }
    })
}

/// The values a catalog's `format.datetime` pattern may use.
#[cfg(test)]
pub const DATETIME_VALUES: [&str; 7] = ["year", "month", "day", "month2", "day2", "hour", "minute"];

/// A time in UTC, written with the language's pattern, `format.datetime`.
pub fn format_datetime(year: i64, month: u32, day: u32, hour: u32, minute: u32) -> String {
    tr_with(
        "format.datetime",
        &[
            ("year", &year.to_string()),
            ("month", &month.to_string()),
            ("day", &day.to_string()),
            ("month2", &format!("{month:02}")),
            ("day2", &format!("{day:02}")),
            ("hour", &format!("{hour:02}")),
            ("minute", &format!("{minute:02}")),
        ],
    )
    .to_string()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{Language, catalogs, count_in, format_number_in, plural_category};

    fn language(tag: &str) -> Language {
        Language::from_tag(tag).unwrap_or_else(|| panic!("no catalog for {tag}"))
    }

    #[test]
    fn reads_language_tags() {
        assert_eq!(language("ja-JP").tag(), "ja");
        assert_eq!(language("ja_JP.UTF-8").tag(), "ja");
        assert_eq!(language("en-GB").tag(), "en");
        assert_eq!(language("EN").tag(), "en");
        assert_eq!(language("de-DE").tag(), "de");
        assert_eq!(language("fr-FR").tag(), "fr");
        assert_eq!(language("ko-KR").tag(), "ko");
        assert_eq!(language("zh").tag(), "zh-CN");
        assert_eq!(language("zh-CN").tag(), "zh-CN");
        assert_eq!(language("zh-Hans").tag(), "zh-CN");
        assert_eq!(language("zh-SG").tag(), "zh-CN");
        assert_eq!(Language::from_tag("zh-TW"), None);
        assert_eq!(Language::from_tag("zh-Hant"), None);
        assert_eq!(Language::from_tag("zh-Hant-HK"), None);
        assert_eq!(Language::from_tag("xx-XX"), None);
        assert_eq!(Language::from_tag(""), None);
        assert_eq!(Language::all()[0], Language::ENGLISH);
        assert_eq!(language("ja").name(), "日本語");
        assert_eq!(language("de").name(), "Deutsch");
        assert_eq!(language("fr").name(), "Français");
        assert_eq!(language("ko").name(), "한국어");
        assert_eq!(language("zh-CN").name(), "简体中文");
        assert_eq!(Language::ENGLISH.name(), "English");
    }

    #[test]
    fn inserted_sentences_keep_one_full_stop() {
        let text = |template: &str, value: &str| super::fill(template.into(), &[("error", value)]);
        assert_eq!(
            text(
                "Couldn't invite: %{error}.",
                "Try again when you're online."
            ),
            "Couldn't invite: Try again when you're online."
        );
        assert_eq!(text("Failed: %{error}.", "no route"), "Failed: no route.");
        assert_eq!(
            text("失敗しました: %{error}。", "接続が必要です。"),
            "失敗しました: 接続が必要です。"
        );
        assert_eq!(text("%{error} (code 2)", "Bad."), "Bad. (code 2)");
    }

    #[test]
    fn counts_and_numbers_follow_cldr() {
        let (english, japanese) = (language("en"), language("ja"));
        assert_eq!(count_in(english, "count.documents", 1), "1 document");
        assert_eq!(
            count_in(english, "count.documents", 1200),
            "1,200 documents"
        );
        assert_eq!(count_in(japanese, "count.documents", 1), "1 件の文書");
        assert_eq!(format_number_in(japanese, 1_234_567), "1,234,567");
        // Categories come from CLDR, beyond English and Japanese.
        let polish = Language("pl");
        assert_eq!(plural_category(polish, 1), "one");
        assert_eq!(plural_category(polish, 3), "few");
        assert_eq!(plural_category(polish, 5), "many");
        assert_eq!(format_number_in(Language("de"), 1_234_567), "1.234.567");
    }

    /// The keys of a catalog, and the values each names.
    fn read(tag: &str) -> BTreeMap<String, BTreeSet<String>> {
        let path = format!("{}/locales/{tag}.yml", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap();
        text.lines()
            .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
            .map(|line| {
                let (key, value) = line
                    .split_once(": ")
                    .unwrap_or_else(|| panic!("{path}: {line:?} is not `key: \"text\"`"));
                let names = value
                    .split("%{")
                    .skip(1)
                    .filter_map(|rest| rest.split_once('}').map(|(name, _)| name.to_owned()))
                    .collect();
                (key.to_owned(), names)
            })
            .collect()
    }

    /// English labels, such as buttons, menu items, titles, and options,
    /// use sentence case: after the first word, only names keep a capital,
    /// such as the product's and its plugins', acronyms, and key names.
    #[test]
    fn english_labels_use_sentence_case() {
        const NAMES: &[&str] = &[
            "RefMD", "Markdown", "Git", "GitHub", "Mermaid", "LaTeX", "KaTeX", "I", "I've", "URL",
            "MCP", "ID", "CSV", "JSON", "TXT", "HTTPS", "OpenID", "Esc", "Enter", "Tab", "Ctrl",
            "Cmd", "Shift", "Alt", "English", "Japanese", "Noto", "Sans", "CJK", "JP", "UTC",
            "Plugins", "OpenType", "TrueType", "Neovim", "Lua", "GitHub", "GitLab", "Ed25519",
            "OpenSSH",
        ];
        let path = format!("{}/locales/en.yml", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap();
        let mut offenders = Vec::new();
        for line in text.lines().filter(|line| !line.starts_with('#')) {
            let Some((key, value)) = line.split_once(": ") else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            // Sentences may name a command as it is labelled; labels are
            // short and end without a full stop.
            let sentences = [". ", "? ", "! "].iter().any(|end| value.contains(end));
            if sentences
                || value.ends_with('.')
                || value.ends_with(".\n")
                || value.split(' ').count() < 2
            {
                continue;
            }
            let capitalized = value.split(' ').skip(1).any(|word| {
                let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
                let mut chars = word.chars();
                chars.next().is_some_and(char::is_uppercase)
                    && chars.next().is_some_and(char::is_lowercase)
                    && !NAMES.contains(&word)
                    && !word.starts_with("%{")
            });
            if capitalized {
                offenders.push(format!("{key}: {value}"));
            }
        }
        assert!(
            offenders.is_empty(),
            "title case in en.yml:\n{}",
            offenders.join("\n")
        );
    }

    /// Every catalog has every key of the English one, with the same values
    /// named, and no others; counts have at least their `other` form.
    #[test]
    fn every_catalog_has_every_message() {
        let english = read("en");
        assert!(english.len() > 100);
        for tag in catalogs() {
            let catalog = read(tag);
            for (key, names) in &english {
                let plural = key.rsplit_once('.').is_some_and(|(_, form)| {
                    matches!(form, "zero" | "one" | "two" | "few" | "many")
                });
                match catalog.get(key) {
                    // A date's pattern orders and pads its values as the
                    // language writes dates.
                    Some(found) if key == "format.datetime" => assert!(
                        found
                            .iter()
                            .all(|name| super::DATETIME_VALUES.contains(&name.as_str())),
                        "{tag}: {key} uses {found:?}"
                    ),
                    Some(found) => assert_eq!(found, names, "{tag}: {key}"),
                    None => assert!(plural, "{tag} lacks {key}"),
                }
            }
            for key in catalog.keys() {
                let base = key.rsplit_once('.').map(|(base, _)| base).unwrap_or(key);
                assert!(
                    english.contains_key(key) || english.contains_key(&format!("{base}.other")),
                    "{tag} has {key}, which en.yml lacks"
                );
            }
        }
    }

    /// Every static `tr("...")`, `tr_with("...")`, `tr_aliases("...")`, and
    /// `count("...")` key in `crates/app/src` exists in `en.yml` (and therefore
    /// in every catalog checked by [`every_catalog_has_every_message`]).
    #[test]
    fn every_used_app_key_exists_in_english_catalog() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                    out.push(path);
                }
            }
        }

        let english = read("en");
        let src_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        walk(&src_dir, &mut files);
        let mut missing = Vec::new();

        for file in files {
            if file.file_name().and_then(|n| n.to_str()) == Some("i18n.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            for (needle, is_count) in [
                ("tr(", false),
                ("tr_with(", false),
                ("tr_aliases(", false),
                ("count(", true),
            ] {
                let mut offset = 0;
                while let Some(pos) = text[offset..].find(needle) {
                    let start = offset + pos;
                    offset = start + needle.len();
                    let prev = text[..start].chars().next_back();
                    if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
                        continue;
                    }
                    let rest = text[offset..].trim_start();
                    let Some(after_quote) = rest.strip_prefix('"') else {
                        continue;
                    };
                    let Some(end_quote) = after_quote.find('"') else {
                        continue;
                    };
                    let key = &after_quote[..end_quote];
                    if key.is_empty()
                        || !key.contains('.')
                        || key.starts_with('.')
                        || key.ends_with('.')
                        || key.contains("..")
                        || !key.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.'
                        })
                    {
                        continue;
                    }
                    let found = if is_count {
                        english.contains_key(&format!("{key}.other"))
                    } else {
                        english.contains_key(key)
                    };
                    if !found {
                        let line = text[..start].bytes().filter(|b| *b == b'\n').count() + 1;
                        missing.push(format!("{}:{line}: {needle}\"{key}\")", file.display()));
                    }
                }
            }
        }

        assert!(
            missing.is_empty(),
            "missing i18n keys in en.yml:\n{}",
            missing.join("\n")
        );
    }
}
