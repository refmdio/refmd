//! The mapping between document titles and file names (docs/plugins/git.md,
//! "File names").

use std::collections::BTreeSet;

/// The extension of exported documents.
pub const EXTENSION: &str = ".md";

/// The longest file name in bytes that common file systems accept.
const MAX_NAME: usize = 255;

/// Characters that Windows, macOS, or Git reject in names, plus `%`, which
/// starts an escape.
fn needs_escape(character: char) -> bool {
    matches!(
        character,
        '%' | '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
    ) || character.is_control()
}

/// Names that Windows reserves for devices, with or without an extension.
fn is_reserved(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit()
            && upper.as_bytes()[3] != b'0')
}

fn escape_char(out: &mut String, character: char) {
    let mut buffer = [0; 4];
    for byte in character.encode_utf8(&mut buffer).bytes() {
        out.push_str(&format!("%{byte:02X}"));
    }
}

/// Encodes a title as one path component, without an extension. The encoding
/// is reversed by [`decode`], except for titles shortened to fit the length
/// limit.
pub fn encode(title: &str, reserve: usize) -> String {
    let title = if title.trim().is_empty() {
        "Untitled"
    } else {
        title
    };
    let characters: Vec<char> = title.chars().collect();
    let stem_end = characters
        .iter()
        .position(|character| *character == '.')
        .unwrap_or(characters.len());
    let stem: String = characters[..stem_end].iter().collect();
    let reserved = is_reserved(&stem);
    let mut out = String::new();
    for (index, character) in characters.iter().enumerate() {
        let last = index + 1 == characters.len();
        let escape = needs_escape(*character)
            // Hidden files, and the names `.`, `..`, and `.git`.
            || (index == 0 && *character == '.')
            // Windows drops trailing dots and spaces.
            || (last && matches!(character, '.' | ' '))
            || (reserved && index + 1 == stem_end);
        if escape {
            escape_char(&mut out, *character);
        } else {
            out.push(*character);
        }
    }
    shorten(out, title, reserve)
}

/// Shortens an encoded name so that, with `reserve` more bytes, it fits the
/// length limit, ending it with a hash of the full title to keep it unique.
fn shorten(encoded: String, title: &str, reserve: usize) -> String {
    let limit = MAX_NAME.saturating_sub(reserve);
    if encoded.len() <= limit {
        return encoded;
    }
    let suffix = format!("~{:08x}", fnv(title.as_bytes()));
    let mut end = limit - suffix.len();
    while !encoded.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = &encoded[..end];
    // Do not split an escape: drop a `%` among the last two bytes and what
    // follows it.
    let tail = cut.len().saturating_sub(2);
    if let Some(index) = cut.as_bytes()[tail..].iter().position(|byte| *byte == b'%') {
        cut = &cut[..tail + index];
    }
    format!("{cut}{suffix}")
}

fn fnv(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

/// Decodes a path component into a title.
pub fn decode(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 3 <= bytes.len()
            && let Some(byte) = std::str::from_utf8(&bytes[index + 1..index + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The file path of a document at workspace location `location`, the folder
/// titles and the title joined by `/`.
pub fn document_path(location: &str) -> String {
    let parts: Vec<&str> = location.split('/').collect();
    let (title, folders) = parts.split_last().expect("at least one part");
    let mut components: Vec<String> = folders.iter().map(|folder| encode(folder, 0)).collect();
    components.push(format!("{}{EXTENSION}", encode(title, EXTENSION.len())));
    components.join("/")
}

/// Whether a file is a Markdown document, and its title.
pub fn document_title(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    let lower = name.to_ascii_lowercase();
    let stem = if lower.ends_with(".md") {
        &name[..name.len() - 3]
    } else if lower.ends_with(".markdown") {
        &name[..name.len() - 9]
    } else {
        return None;
    };
    Some(decode(stem))
}

/// Paths taken so far, compared without regard to case, because macOS and
/// Windows file systems usually ignore it.
#[derive(Default)]
pub struct Claimed(BTreeSet<String>);

impl Claimed {
    pub fn claim(&mut self, path: &str) -> bool {
        self.0.insert(path.to_lowercase())
    }

    pub fn contains(&self, path: &str) -> bool {
        self.0.contains(&path.to_lowercase())
    }

    /// Claims `path`, or, if it is taken, the first free path with ` (2)`,
    /// ` (3)`, and so on before the extension.
    pub fn claim_free(&mut self, path: &str) -> String {
        if self.claim(path) {
            return path.to_owned();
        }
        let stem = path.strip_suffix(EXTENSION).unwrap_or(path);
        (2..)
            .map(|number| format!("{stem} ({number}){EXTENSION}"))
            .find(|candidate| self.claim(candidate))
            .expect("a free name")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_round_trip_through_file_names() {
        for title in [
            "Meeting notes",
            "会議メモ",
            "a/b: c?",
            "100%",
            "trailing dot.",
            "trailing space ",
            ".hidden",
            ".git",
            "CON",
            "com1.backup",
            "tab\there",
            "<script>",
        ] {
            let encoded = encode(title, 0);
            assert!(
                !encoded.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']),
                "{encoded}"
            );
            assert!(!encoded.ends_with(['.', ' ']), "{encoded}");
            assert!(!encoded.starts_with('.'), "{encoded}");
            assert_eq!(decode(&encoded), title, "{encoded}");
        }
        assert_eq!(encode("CON", 0), "CO%4E");
        assert_eq!(encode("Q&A?", 0), "Q&A%3F");
        assert_eq!(encode("", 0), "Untitled");
        assert_eq!(encode("COM0", 0), "COM0", "only COM1 to COM9 are reserved");
    }

    #[test]
    fn long_titles_are_shortened_uniquely() {
        let long = "長".repeat(200);
        let encoded = encode(&long, EXTENSION.len());
        assert!(encoded.len() + EXTENSION.len() <= 255);
        assert_ne!(encoded, encode(&"長".repeat(201), EXTENSION.len()));
        let escaped = "%".repeat(100);
        let encoded = encode(&escaped, EXTENSION.len());
        assert!(encoded.len() + EXTENSION.len() <= 255);
        assert!(!encoded.contains("%~") && !encoded.contains("%2~"));
    }

    #[test]
    fn locations_map_to_paths_and_back() {
        assert_eq!(document_path("Projects/Q3: plan"), "Projects/Q3%3A plan.md");
        assert_eq!(
            document_title("Projects/Q3%3A plan.md").as_deref(),
            Some("Q3: plan")
        );
        assert_eq!(
            document_title("notes/README.MARKDOWN").as_deref(),
            Some("README")
        );
        assert_eq!(document_title("image.png"), None);
    }

    #[test]
    fn collisions_get_numbered_names_regardless_of_case() {
        let mut claimed = Claimed::default();
        assert_eq!(claimed.claim_free("Notes.md"), "Notes.md");
        assert_eq!(claimed.claim_free("notes.md"), "notes (2).md");
        assert_eq!(claimed.claim_free("NOTES.md"), "NOTES (3).md");
        assert!(claimed.contains("NOTES (2).MD"));
    }
}
