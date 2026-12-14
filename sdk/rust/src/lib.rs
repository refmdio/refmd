//! Writes RefMD plugins in Rust (`docs/plugins.md`).
//!
//! A plugin implements [`Plugin`] and registers it with [`plugin!`], which
//! exports the memory interface of section 2. The manifest is attached with
//! [`manifest!`], the templates and stylesheet of its views with
//! [`templates!`] and [`style!`], and the message catalogs with [`locales!`].
//! Host functions are called through [`call`].
//!
//! The interface uses raw memory addresses, which are what WebAssembly
//! exports exchange. The functions that dereference them are `unsafe` and are
//! only called by the host through the exports.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub mod host;

/// Civil `(year, month, day)` in the proleptic Gregorian calendar from days
/// since `1970-01-01` (Howard Hinnant's algorithm).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

/// Days since `1970-01-01` from civil `(year, month, day)` in the proleptic
/// Gregorian calendar (Howard Hinnant's algorithm).
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let month = i64::from(month);
    let day = i64::from(day);
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// A failure returned to the client or received from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// `denied`, `invalid`, `not_found`, `limit`, or `failed`.
    pub code: String,
    pub message: String,
}

impl Error {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid", message)
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new("failed", message)
    }
}

/// A plugin: handles the requests the client sends.
pub trait Plugin: Default {
    /// Handles one request. `method` is, for example, `render` or
    /// `command.run`.
    fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error>;
}

/// Handles an encoded request with `plugin` and returns the encoded response.
pub fn dispatch(plugin: &mut impl Plugin, request: &[u8]) -> Vec<u8> {
    let response = match serde_json::from_slice::<Value>(request) {
        Ok(request) => {
            let method = request
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let params = request.get("params").cloned().unwrap_or(Value::Null);
            match plugin.handle(&method, params) {
                Ok(result) => json!({ "result": result }),
                Err(error) => json!({ "error": { "code": error.code, "message": error.message } }),
            }
        }
        Err(error) => json!({ "error": { "code": "invalid", "message": error.to_string() } }),
    };
    serde_json::to_vec(&response).expect("JSON")
}

/// Deserializes request parameters.
pub fn params<T: DeserializeOwned>(params: Value) -> Result<T, Error> {
    serde_json::from_value(params).map_err(|error| Error::invalid(error.to_string()))
}

/// Stable view instance key derived from `view.*` request parameters.
pub fn view_key(params: &Value) -> String {
    params["instance"]
        .as_str()
        .or_else(|| params["attachment"].as_str())
        .or_else(|| params["document"].as_str())
        .unwrap_or("default")
        .to_owned()
}

/// Result of splitting optional YAML frontmatter from a Markdown document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrontmatterSplit<'a> {
    /// Leading UTF-8 BOM (`"\u{feff}"`) if present, otherwise `""`.
    pub bom: &'a str,
    /// Detected line ending (`"\r\n"` or `"\n"`).
    pub line_ending: &'a str,
    /// Raw frontmatter contents between opening `---` and closing `---`/`...`,
    /// or `None` when the document has no valid frontmatter block.
    pub frontmatter: Option<&'a str>,
    /// Markdown body following the frontmatter (or the entire content without
    /// BOM when no frontmatter is present).
    pub body: &'a str,
    /// Byte offset of `body` within the original `source` string.
    pub body_offset: usize,
}

/// Splits optional YAML frontmatter from `source`, preserving an optional
/// UTF-8 BOM, line endings, and ignoring indented `---` / `...` lines.
pub fn split_frontmatter(source: &str) -> FrontmatterSplit<'_> {
    let (bom, content, bom_len) = match source.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest, '\u{feff}'.len_utf8()),
        None => ("", source, 0),
    };
    let (line_ending, open_len, rest_after_open) =
        if let Some(rest) = content.strip_prefix("---\r\n") {
            ("\r\n", 5usize, Some(rest))
        } else if let Some(rest) = content.strip_prefix("---\n") {
            ("\n", 4usize, Some(rest))
        } else if content.contains("\r\n") {
            ("\r\n", 0usize, None)
        } else {
            ("\n", 0usize, None)
        };

    if let Some(rest) = rest_after_open {
        let mut offset = 0usize;
        for raw in rest.split_inclusive('\n') {
            let line = raw.strip_suffix('\n').unwrap_or(raw);
            let line = line.strip_suffix('\r').unwrap_or(line);
            if !line.starts_with([' ', '\t']) && matches!(line.trim(), "---" | "...") {
                let fm = &rest[..offset];
                let after = offset + raw.len();
                return FrontmatterSplit {
                    bom,
                    line_ending,
                    frontmatter: Some(fm),
                    body: &rest[after..],
                    body_offset: bom_len + open_len + after,
                };
            }
            offset += raw.len();
        }
    }

    FrontmatterSplit {
        bom,
        line_ending,
        frontmatter: None,
        body: content,
        body_offset: bom_len,
    }
}

/// Parses a JSON value from either raw JSON document text or a fenced
/// ```` ```json ```` block inside Markdown.
pub fn parse_fenced_json<T: DeserializeOwned>(text: &str) -> Option<T> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<T>(trimmed) {
        return Some(value);
    }
    let start = trimmed.find("```json")?;
    let after = &trimmed[start + "```json".len()..];
    let end = after.find("```")?;
    serde_json::from_str::<T>(after[..end].trim()).ok()
}

/// Serializes `value` as a pretty-printed Markdown fenced ```` ```json ```` block.
pub fn format_fenced_json<T: Serialize>(value: &T) -> String {
    let body = serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_owned());
    format!("```json\n{body}\n```\n")
}

/// Replaces `document`'s text with `next` if it differs from the current text.
pub fn save_document_if_changed(document: &str, next: &str) -> Result<(), Error> {
    if document.is_empty() {
        return Ok(());
    }
    let current = host::document_get(document)?.text;
    if current == next {
        return Ok(());
    }
    host::document_edit(&host::EditDocument::replace_range(
        document,
        0,
        current.len(),
        next,
    ))
}

#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
#[link(wasm_import_module = "refmd")]
unsafe extern "C" {
    #[link_name = "call"]
    fn host_call(pointer: *const u8, length: usize) -> u64;
}

/// Writes a diagnostic line to Micro-WASI `stderr`, which RefMD clients capture
/// in a bounded in-memory ring buffer and display in the Plugins settings card.
///
/// On `wasm32-wasip1` targets this uses `eprintln!` (`wasi_snapshot_preview1::fd_write(2)`).
pub fn log_stderr(message: &str) {
    eprintln!("{message}");
}

/// Formats and writes a diagnostic log line to Micro-WASI `stderr`.
///
/// Captured automatically by RefMD Desktop & Web clients and shown inside the
/// expanded plugin card in Settings -> Plugins.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {{
        $crate::log_stderr(&format!($($arg)*));
    }};
}

/// Calls a host function, such as `document.get` or `data.set`.
pub fn call<P: Serialize, R: DeserializeOwned>(method: &str, params: &P) -> Result<R, Error> {
    let request = serde_json::to_vec(&json!({ "method": method, "params": params })).expect("JSON");
    let response = host(&request);
    let response: Value =
        serde_json::from_slice(&response).map_err(|error| Error::failed(error.to_string()))?;
    if let Some(result) = response.get("result") {
        return serde_json::from_value(result.clone())
            .map_err(|error| Error::failed(error.to_string()));
    }
    let error = response.get("error").cloned().unwrap_or(Value::Null);
    Err(Error::new(
        error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("failed"),
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    ))
}

#[cfg(target_arch = "wasm32")]
fn host(request: &[u8]) -> Vec<u8> {
    // SAFETY: the host reads `request` and writes the response into memory it
    // allocates with `refmd_alloc`, whose ownership passes to this function.
    #[allow(unsafe_code)]
    unsafe {
        let packed = host_call(request.as_ptr(), request.len());
        let (pointer, length) = (
            (packed >> 32) as usize as *mut u8,
            (packed & 0xffff_ffff) as usize,
        );
        Vec::from_raw_parts(pointer, length, length)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn host(_request: &[u8]) -> Vec<u8> {
    br#"{"error":{"code":"failed","message":"no host outside WebAssembly"}}"#.to_vec()
}

/// Registers a plugin type and exports the interface of `docs/plugins.md`,
/// section 2.1.
#[macro_export]
macro_rules! plugin {
    ($plugin:ty) => {
        #[allow(unsafe_code)]
        mod __refmd_plugin_exports {
            use std::cell::RefCell;

            thread_local! {
                static PLUGIN: RefCell<$plugin> = RefCell::new(<$plugin as Default>::default());
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn refmd_alloc(size: usize) -> *mut u8 {
                let mut buffer = Vec::<u8>::with_capacity(size);
                let pointer = buffer.as_mut_ptr();
                std::mem::forget(buffer);
                pointer
            }

            /// # Safety
            ///
            /// `pointer` and `size` describe a buffer from `refmd_alloc`.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn refmd_dealloc(pointer: *mut u8, size: usize) {
                // SAFETY: the buffer was allocated by `refmd_alloc` with this
                // capacity.
                drop(unsafe { Vec::from_raw_parts(pointer, 0, size) });
            }

            /// # Safety
            ///
            /// `pointer` and `length` describe a request the host wrote into a
            /// buffer from `refmd_alloc`.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn refmd_handle(pointer: *mut u8, length: usize) -> u64 {
                // SAFETY: the host wrote `length` bytes into this buffer, which
                // it allocated with `refmd_alloc(length)` and passes to us.
                let request = unsafe { Vec::from_raw_parts(pointer, length, length) };
                let mut response =
                    PLUGIN.with(|plugin| $crate::dispatch(&mut *plugin.borrow_mut(), &request));
                response.shrink_to_fit();
                let (pointer, length) = (response.as_mut_ptr(), response.len());
                std::mem::forget(response);
                ((pointer as usize as u64) << 32) | length as u64
            }
        }
    };
}

/// Attaches the manifest, a UTF-8 JSON string literal, to the module.
#[macro_export]
macro_rules! manifest {
    ($json:expr) => {
        const __REFMD_PLUGIN_MANIFEST_TEXT: &str = $json;

        #[unsafe(link_section = "refmd-plugin")]
        #[used]
        static __REFMD_PLUGIN_MANIFEST: [u8; __REFMD_PLUGIN_MANIFEST_TEXT.len()] =
            $crate::bytes(__REFMD_PLUGIN_MANIFEST_TEXT);
    };
}

/// Attaches the stylesheet of the plugin's views, the module's `refmd-style`
/// section (`docs/plugins.md`, section 5.6), as text or a file:
/// `style!(include_str!("style.css"))`.
#[macro_export]
macro_rules! style {
    ($css:expr) => {
        const __REFMD_PLUGIN_STYLE_TEXT: &str = $css;

        #[unsafe(link_section = "refmd-style")]
        #[used]
        static __REFMD_PLUGIN_STYLE: [u8; __REFMD_PLUGIN_STYLE_TEXT.len()] =
            $crate::bytes(__REFMD_PLUGIN_STYLE_TEXT);
    };
}

/// Attaches the templates of the plugin's views, the module's
/// `refmd-templates` section (`docs/plugins.md`, section 5.2), each named and
/// given as text or a file:
///
/// ```ignore
/// templates! {
///     "timeline" => include_str!("templates/timeline.html"),
///     "entry" => include_str!("templates/entry.html"),
/// }
/// ```
#[macro_export]
macro_rules! templates {
    ($($name:literal => $source:expr),* $(,)?) => {
        const __REFMD_PLUGIN_TEMPLATES: &[(&str, &str)] = &[$(($name, $source)),*];

        #[unsafe(link_section = "refmd-templates")]
        #[used]
        static __REFMD_PLUGIN_TEMPLATES_SECTION:
            [u8; $crate::templates_len(__REFMD_PLUGIN_TEMPLATES)] =
            $crate::templates_json(__REFMD_PLUGIN_TEMPLATES);
    };
}

/// Attaches the plugin's message catalogs, the module's `refmd-locales`
/// section (`docs/plugins.md`, section 4), each keyed by BCP 47 language tag
/// and given as a JSON object of `key -> text` (typically loaded with
/// `include_str!("../locales/<tag>.json")`):
///
/// ```ignore
/// locales! {
///     "en" => include_str!("../locales/en.json"),
///     "ja" => include_str!("../locales/ja.json"),
/// }
/// ```
///
/// Also generates a `locale` module with `locale::t(lang, key)` and
/// `locale::t_with(lang, key, &[("var", value)])` so plugin Rust code can look
/// up the exact same catalogs without hardcoding per-language branches.
#[macro_export]
macro_rules! locales {
    ($($lang:literal => $json:expr),* $(,)?) => {
        const __REFMD_PLUGIN_LOCALES: &[(&str, &str)] = &[$(($lang, $json)),*];

        #[unsafe(link_section = "refmd-locales")]
        #[used]
        static __REFMD_PLUGIN_LOCALES_SECTION:
            [u8; $crate::locales_len(__REFMD_PLUGIN_LOCALES)] =
            $crate::locales_json(__REFMD_PLUGIN_LOCALES);

        #[allow(dead_code)]
        pub(crate) mod locale {
            static CATALOG: ::std::sync::OnceLock<$crate::Catalog> = ::std::sync::OnceLock::new();

            fn catalog() -> &'static $crate::Catalog {
                CATALOG.get_or_init(|| $crate::Catalog::from_entries(super::__REFMD_PLUGIN_LOCALES))
            }

            pub fn t(language: &str, key: &str) -> String {
                catalog().t(language, key)
            }

            pub fn t_with(language: &str, key: &str, vars: &[(&str, &str)]) -> String {
                catalog().t_with(language, key, vars)
            }

            pub fn t_count(language: &str, key: &str, count: usize) -> String {
                catalog().t_count(language, key, count)
            }

            pub fn t_count_with(
                language: &str,
                key: &str,
                count: usize,
                vars: &[(&str, &str)],
            ) -> String {
                catalog().t_count_with(language, key, count, vars)
            }
        }
    };
}

/// Runtime view of a plugin's message catalogs for looking up localized strings
/// from Rust code (`language` -> base language -> `"en"` -> `key`).
pub struct Catalog {
    messages: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
}

impl Catalog {
    /// Parses `(language_tag, json_object)` entries into a catalog.
    pub fn from_entries(entries: &[(&str, &str)]) -> Self {
        let mut messages = std::collections::BTreeMap::new();
        for &(lang, raw) in entries {
            if let Ok(map) = serde_json::from_str::<std::collections::BTreeMap<String, String>>(raw)
            {
                messages.insert(lang.to_owned(), map);
            }
        }
        Self { messages }
    }

    /// Looks up `key` in `language`, falling back to its base language,
    /// English, and finally `key` itself.
    pub fn t(&self, language: &str, key: &str) -> String {
        let base = language.split(['-', '_']).next().unwrap_or(language);
        [language, base, "en"]
            .iter()
            .find_map(|tag| self.messages.get(*tag).and_then(|texts| texts.get(key)))
            .cloned()
            .unwrap_or_else(|| key.to_owned())
    }

    /// Looks up `key` and replaces every `%{name}` placeholder with its value.
    pub fn t_with(&self, language: &str, key: &str, vars: &[(&str, &str)]) -> String {
        let mut text = self.t(language, key);
        for &(name, value) in vars {
            text = text.replace(&format!("%{{{name}}}"), value);
        }
        text
    }

    /// Looks up a pluralized message (`<key>.zero` / `<key>.one` / `<key>.other`
    /// falling back to `<key>`) and fills `%{count}`.
    pub fn t_count(&self, language: &str, key: &str, count: usize) -> String {
        self.t_count_with(language, key, count, &[])
    }

    /// Like [`Self::t_count`], also filling extra `%{name}` placeholders.
    pub fn t_count_with(
        &self,
        language: &str,
        key: &str,
        count: usize,
        vars: &[(&str, &str)],
    ) -> String {
        let base = language.split(['-', '_']).next().unwrap_or(language);
        let candidates: &[&str] = match count {
            0 => &["zero", "other"],
            1 => &["one", "other"],
            _ => &["other"],
        };
        let resolved = [language, base, "en"]
            .iter()
            .find_map(|tag| {
                let texts = self.messages.get(*tag)?;
                candidates
                    .iter()
                    .find_map(|suffix| texts.get(&format!("{key}.{suffix}")))
                    .or_else(|| texts.get(key))
            })
            .cloned()
            .unwrap_or_else(|| key.to_owned());
        let count_str = count.to_string();
        let mut text = resolved.replace("%{count}", &count_str);
        for &(name, value) in vars {
            text = text.replace(&format!("%{{{name}}}"), value);
        }
        text
    }
}

/// The bytes of a text, as a custom section holds them.
#[doc(hidden)]
pub const fn bytes<const N: usize>(text: &str) -> [u8; N] {
    let bytes = text.as_bytes();
    let mut out = [0u8; N];
    let mut index = 0;
    while index < bytes.len() {
        out[index] = bytes[index];
        index += 1;
    }
    out
}

/// How many bytes a JSON string of `text` takes, quotes included.
const fn json_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut length = 2;
    let mut index = 0;
    while index < bytes.len() {
        length += match bytes[index] {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' => 2,
            0..0x20 => 6,
            _ => 1,
        };
        index += 1;
    }
    length
}

/// Writes a JSON string of `text` into `out` at `at`, and returns where it
/// ends.
const fn write_json(text: &str, out: &mut [u8], mut at: usize) -> usize {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = text.as_bytes();
    out[at] = b'"';
    at += 1;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let escape = match byte {
            b'"' => b'"',
            b'\\' => b'\\',
            b'\n' => b'n',
            b'\r' => b'r',
            b'\t' => b't',
            _ => 0,
        };
        if escape != 0 {
            out[at] = b'\\';
            out[at + 1] = escape;
            at += 2;
        } else if byte < 0x20 {
            out[at] = b'\\';
            out[at + 1] = b'u';
            out[at + 2] = b'0';
            out[at + 3] = b'0';
            out[at + 4] = HEX[(byte >> 4) as usize];
            out[at + 5] = HEX[(byte & 0xf) as usize];
            at += 6;
        } else {
            out[at] = byte;
            at += 1;
        }
        index += 1;
    }
    out[at] = b'"';
    at + 1
}

/// How many bytes the JSON object of templates takes.
#[doc(hidden)]
pub const fn templates_len(templates: &[(&str, &str)]) -> usize {
    let mut length = 2;
    let mut index = 0;
    while index < templates.len() {
        length += json_len(templates[index].0) + 1 + json_len(templates[index].1);
        if index > 0 {
            length += 1;
        }
        index += 1;
    }
    length
}

/// The JSON object of templates, their names and sources.
#[doc(hidden)]
pub const fn templates_json<const N: usize>(templates: &[(&str, &str)]) -> [u8; N] {
    let mut out = [0u8; N];
    out[0] = b'{';
    let mut at = 1;
    let mut index = 0;
    while index < templates.len() {
        if index > 0 {
            out[at] = b',';
            at += 1;
        }
        at = write_json(templates[index].0, &mut out, at);
        out[at] = b':';
        at = write_json(templates[index].1, &mut out, at + 1);
        index += 1;
    }
    out[at] = b'}';
    out
}

/// How many bytes the JSON object of locale catalogs takes (`{"en":{...},"ja":{...}}`).
#[doc(hidden)]
pub const fn locales_len(locales: &[(&str, &str)]) -> usize {
    let mut length = 2;
    let mut index = 0;
    while index < locales.len() {
        length += json_len(locales[index].0) + 1 + locales[index].1.len();
        if index > 0 {
            length += 1;
        }
        index += 1;
    }
    length
}

/// The JSON object of locale catalogs, each language mapped to its raw JSON object.
#[doc(hidden)]
pub const fn locales_json<const N: usize>(locales: &[(&str, &str)]) -> [u8; N] {
    let mut out = [0u8; N];
    out[0] = b'{';
    let mut at = 1;
    let mut index = 0;
    while index < locales.len() {
        if index > 0 {
            out[at] = b',';
            at += 1;
        }
        at = write_json(locales[index].0, &mut out, at);
        out[at] = b':';
        at += 1;
        let raw = locales[index].1.as_bytes();
        let mut pos = 0;
        while pos < raw.len() {
            out[at] = raw[pos];
            at += 1;
            pos += 1;
        }
        index += 1;
    }
    out[at] = b'}';
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Echo {
        calls: u32,
    }

    impl Plugin for Echo {
        fn handle(&mut self, method: &str, params: Value) -> Result<Value, Error> {
            self.calls += 1;
            match method {
                "echo" => Ok(json!({ "params": params, "calls": self.calls })),
                _ => Err(Error::new("not_found", method)),
            }
        }
    }

    #[test]
    fn requests_are_dispatched_to_the_plugin() {
        let mut plugin = Echo::default();
        let response = dispatch(&mut plugin, br#"{"method":"echo","params":{"x":1}}"#);
        assert_eq!(
            serde_json::from_slice::<Value>(&response).unwrap(),
            json!({ "result": { "params": { "x": 1 }, "calls": 1 } })
        );
        let response = dispatch(&mut plugin, br#"{"method":"other"}"#);
        assert_eq!(
            serde_json::from_slice::<Value>(&response).unwrap()["error"]["code"],
            "not_found"
        );
        let response = dispatch(&mut plugin, b"not json");
        assert_eq!(
            serde_json::from_slice::<Value>(&response).unwrap()["error"]["code"],
            "invalid"
        );
    }

    #[test]
    fn templates_are_a_json_object_of_names_and_sources() {
        const TEMPLATES: &[(&str, &str)] = &[
            (
                "timeline",
                "<ul id=\"entries\">\n\t{% for e in entries %}\\ \u{1}</ul>",
            ),
            ("entry", "<li>日本</li>"),
        ];
        const BYTES: [u8; templates_len(TEMPLATES)] = templates_json(TEMPLATES);
        let parsed: std::collections::BTreeMap<String, String> =
            serde_json::from_slice(&BYTES).unwrap();
        assert_eq!(parsed["timeline"], TEMPLATES[0].1);
        assert_eq!(parsed["entry"], TEMPLATES[1].1);
        const NONE: [u8; templates_len(&[])] = templates_json(&[]);
        assert_eq!(&NONE, b"{}");
    }

    #[test]
    fn locales_section_and_catalog_lookup_work() {
        const LOCALES: &[(&str, &str)] = &[
            ("en", r#"{"hello":"Hello %{name}","only_en":"Fallback"}"#),
            ("ja", r#"{"hello":"こんにちは %{name}"}"#),
        ];
        const BYTES: [u8; locales_len(LOCALES)] = locales_json(LOCALES);
        let parsed: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> =
            serde_json::from_slice(&BYTES).unwrap();
        assert_eq!(parsed["en"]["hello"], "Hello %{name}");
        assert_eq!(parsed["ja"]["hello"], "こんにちは %{name}");

        let catalog = Catalog::from_entries(LOCALES);
        assert_eq!(
            catalog.t_with("ja-JP", "hello", &[("name", "RefMD")]),
            "こんにちは RefMD"
        );
        assert_eq!(catalog.t("ja", "only_en"), "Fallback");
        assert_eq!(catalog.t("fr", "missing"), "missing");

        const PLURALS: &[(&str, &str)] = &[
            (
                "en",
                r#"{"n.one":"%{count} file in %{dir}","n.other":"%{count} files in %{dir}"}"#,
            ),
            ("ja", r#"{"n.other":"%{dir} に %{count} 件のファイル"}"#),
        ];
        let pcat = Catalog::from_entries(PLURALS);
        assert_eq!(
            pcat.t_count_with("en", "n", 1, &[("dir", "docs")]),
            "1 file in docs"
        );
        assert_eq!(
            pcat.t_count_with("en", "n", 3, &[("dir", "docs")]),
            "3 files in docs"
        );
        assert_eq!(
            pcat.t_count_with("ja", "n", 1, &[("dir", "docs")]),
            "docs に 1 件のファイル"
        );
    }

    #[test]
    fn split_frontmatter_handles_bom_crlf_and_indented_fences() {
        let doc = "\u{feff}---\r\ntitle: Hello\r\n  ---\r\n---\r\nBody\r\n";
        let split = split_frontmatter(doc);
        assert_eq!(split.bom, "\u{feff}");
        assert_eq!(split.line_ending, "\r\n");
        assert_eq!(split.frontmatter, Some("title: Hello\r\n  ---\r\n"));
        assert_eq!(split.body, "Body\r\n");
        assert_eq!(&doc[split.body_offset..], "Body\r\n");

        let plain = "# Heading\nText";
        let split = split_frontmatter(plain);
        assert_eq!(split.frontmatter, None);
        assert_eq!(split.body, plain);
        assert_eq!(split.body_offset, 0);
    }
}
