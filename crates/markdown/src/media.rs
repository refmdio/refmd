//! The files attached to documents, by their names: the media type a file's
//! contents are shown as, and the extensions of text files with the
//! language their contents are highlighted as.

/// Extensions of text files, with the language their preview highlights.
pub const TEXT_FILES: &[(&str, &str)] = &[
    ("txt", ""),
    ("text", ""),
    ("log", ""),
    ("md", "markdown"),
    ("markdown", "markdown"),
    ("csv", ""),
    ("tsv", ""),
    ("json", "json"),
    ("jsonl", "json"),
    ("xml", "xml"),
    ("yaml", "yaml"),
    ("yml", "yaml"),
    ("toml", "toml"),
    ("ini", ""),
    ("conf", ""),
    ("cfg", ""),
    ("env", ""),
    ("diff", "diff"),
    ("patch", "diff"),
    ("rs", "rust"),
    ("py", "python"),
    ("js", "javascript"),
    ("mjs", "javascript"),
    ("cjs", "javascript"),
    ("jsx", "javascript"),
    ("ts", "typescript"),
    ("tsx", "tsx"),
    ("go", "go"),
    ("java", "java"),
    ("kt", "kotlin"),
    ("swift", "swift"),
    ("c", "c"),
    ("h", "c"),
    ("cc", "cpp"),
    ("cpp", "cpp"),
    ("hpp", "cpp"),
    ("cs", "csharp"),
    ("rb", "ruby"),
    ("php", "php"),
    ("ex", "elixir"),
    ("exs", "elixir"),
    ("erl", "erlang"),
    ("hs", "haskell"),
    ("lua", "lua"),
    ("sql", "sql"),
    ("sh", "bash"),
    ("bash", "bash"),
    ("zsh", "bash"),
    ("fish", ""),
    ("ps1", ""),
    ("html", "html"),
    ("htm", "html"),
    ("css", "css"),
    ("scss", "scss"),
    ("vue", ""),
    ("svelte", ""),
    ("graphql", "graphql"),
    ("proto", ""),
];

/// A file name's extension, in lowercase.
pub fn extension(name: &str) -> Option<String> {
    let (_, extension) = name.rsplit_once('.')?;
    (!extension.is_empty()).then(|| extension.to_ascii_lowercase())
}

/// The media type a browser shows a file's contents as, from its name.
pub fn media_type(name: &str) -> &'static str {
    match extension(name).as_deref() {
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("m4a" | "aac") => "audio/mp4",
        Some("flac") => "audio/flac",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        // Shown as text, so that no markup or script in a file runs.
        Some(extension) if TEXT_FILES.iter().any(|(known, _)| *known == extension) => {
            "text/plain; charset=utf-8"
        }
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::media_type;

    #[test]
    fn files_are_typed_by_their_extensions() {
        assert_eq!(media_type("Report.PDF"), "application/pdf");
        assert_eq!(media_type("photo.jpeg"), "image/jpeg");
        assert_eq!(media_type("notes.md"), "text/plain; charset=utf-8");
        assert_eq!(media_type("archive"), "application/octet-stream");
    }
}
