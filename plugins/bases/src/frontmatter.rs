//! Safe, minimal YAML frontmatter property updater for Bases inline editing,
//! Kanban moves, and new-note creation. Preserves existing frontmatter order,
//! comments, line endings, optional UTF-8 BOM, and the full Markdown body.

fn is_valid_key(key: &str) -> bool {
    !key.is_empty() && !key.contains([':', '\n', '\r'])
}

fn is_reserved_yaml_scalar(s: &str) -> bool {
    // Keep lowercase `true` and `false` as native YAML booleans; quote other
    // YAML 1.1/1.2 reserved scalars so they survive round-trips as strings.
    if matches!(s, "true" | "false") {
        return false;
    }
    matches!(
        s.to_ascii_lowercase().as_str(),
        "true"
            | "false"
            | "null"
            | "~"
            | "yes"
            | "no"
            | "on"
            | "off"
            | "nan"
            | ".nan"
            | "inf"
            | "+inf"
            | "-inf"
            | ".inf"
            | "+.inf"
            | "-.inf"
    )
}

/// Formats a scalar value for a single-line YAML property.
fn yaml_scalar(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if matches!(trimmed, "true" | "false") || trimmed.parse::<f64>().is_ok_and(f64::is_finite) {
        return trimmed.to_owned();
    }
    let needs_quotes = is_reserved_yaml_scalar(trimmed)
        || trimmed.contains([':', '#', '\n', '\r', '\t', ',', '[', ']', '{', '}'])
        || trimmed.starts_with(['-', '?', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`']);
    if needs_quotes {
        let escaped = trimmed
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t");
        format!("\"{escaped}\"")
    } else {
        trimmed.to_owned()
    }
}

/// Sets (or removes when `value` is empty) `key` in the YAML frontmatter of
/// `markdown`, returning the updated document text.
pub fn set_property(markdown: &str, key: &str, value: &str) -> String {
    let key = key.trim();
    if !is_valid_key(key) {
        return markdown.to_owned();
    }
    let trimmed_val = value.trim();
    let new_line = if trimmed_val.is_empty() {
        None
    } else {
        Some(format!("{key}: {}", yaml_scalar(trimmed_val)))
    };

    let (bom, content) = match markdown.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", markdown),
    };

    let (line_end, rest_after_open) = if let Some(rest) = content.strip_prefix("---\r\n") {
        ("\r\n", Some(rest))
    } else if let Some(rest) = content.strip_prefix("---\n") {
        ("\n", Some(rest))
    } else if content.contains("\r\n") {
        ("\r\n", None)
    } else {
        ("\n", None)
    };

    if let Some(rest) = rest_after_open {
        let mut fm_lines: Vec<String> = Vec::new();
        let mut body_start = None;
        let mut offset = 0usize;
        for raw in rest.split_inclusive('\n') {
            let line = raw.strip_suffix('\n').unwrap_or(raw);
            let line = line.strip_suffix('\r').unwrap_or(line);
            if !line.starts_with([' ', '\t']) && matches!(line.trim(), "---" | "...") {
                body_start = Some(offset + raw.len());
                break;
            }
            fm_lines.push(line.to_owned());
            offset += raw.len();
        }
        if let Some(body_offset) = body_start {
            let mut found = false;
            let mut updated_lines: Vec<String> = Vec::with_capacity(fm_lines.len() + 1);
            let mut skipping_nested = false;
            for line in fm_lines {
                if skipping_nested {
                    if line.starts_with([' ', '\t'])
                        || line.starts_with("- ")
                        || line == "-"
                        || line.trim().is_empty()
                    {
                        continue;
                    }
                    skipping_nested = false;
                }
                if !line.starts_with([' ', '\t'])
                    && let Some((k, _)) = line.split_once(':')
                    && k.trim() == key
                {
                    skipping_nested = true;
                    if !found {
                        found = true;
                        if let Some(ref replacement) = new_line {
                            updated_lines.push(replacement.clone());
                        }
                    }
                    continue;
                }
                updated_lines.push(line);
            }
            if !found && let Some(ref replacement) = new_line {
                updated_lines.push(replacement.clone());
            }
            let body = &rest[body_offset..];
            if updated_lines.is_empty() {
                return format!("{bom}{}", body.trim_start_matches(['\r', '\n']));
            }
            let mut out = String::with_capacity(markdown.len() + 64);
            out.push_str(bom);
            out.push_str("---");
            out.push_str(line_end);
            for line in updated_lines {
                out.push_str(&line);
                out.push_str(line_end);
            }
            out.push_str("---");
            out.push_str(line_end);
            out.push_str(body);
            return out;
        }
    }

    let Some(line) = new_line else {
        return markdown.to_owned();
    };
    if content.is_empty() {
        format!("{bom}---{line_end}{line}{line_end}---{line_end}")
    } else {
        format!("{bom}---{line_end}{line}{line_end}---{line_end}{line_end}{content}")
    }
}

/// Builds initial Markdown with YAML frontmatter for a note created from a Base.
pub fn build_new_document(title: &str, props: &[(String, String)], tag: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    if !tag.trim().is_empty() {
        lines.push(format!("tags: [{}]", yaml_scalar(tag.trim())));
    }
    for (k, v) in props {
        let key = k.trim();
        if is_valid_key(key) && !v.trim().is_empty() {
            lines.push(format!("{key}: {}", yaml_scalar(v)));
        }
    }
    let mut out = String::new();
    if !lines.is_empty() {
        out.push_str("---\n");
        for l in lines {
            out.push_str(&l);
            out.push('\n');
        }
        out.push_str("---\n\n");
    }
    if !title.trim().is_empty() {
        out.push_str("# ");
        out.push_str(title.trim());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_inserts_and_removes_frontmatter_properties() {
        let doc = "---\nstatus: Todo\npriority: 2\n---\n\n# Body\n";
        let updated = set_property(doc, "status", "In Progress");
        assert_eq!(
            updated,
            "---\nstatus: In Progress\npriority: 2\n---\n\n# Body\n"
        );

        let inserted = set_property(&updated, "owner", "Alice: Lead");
        assert!(inserted.contains("owner: \"Alice: Lead\""));
        assert!(inserted.ends_with("\n# Body\n"));

        let removed = set_property(&inserted, "priority", "");
        assert!(!removed.contains("priority:"));
        assert!(removed.contains("status: In Progress"));
    }

    #[test]
    fn prepends_frontmatter_when_absent_and_preserves_crlf() {
        let doc = "# Hello\nWorld";
        let updated = set_property(doc, "status", "Done");
        assert_eq!(updated, "---\nstatus: Done\n---\n\n# Hello\nWorld");

        let crlf_doc = "# Hello\r\nWorld\r\n";
        let crlf_updated = set_property(crlf_doc, "status", "Done");
        assert_eq!(
            crlf_updated,
            "---\r\nstatus: Done\r\n---\r\n\r\n# Hello\r\nWorld\r\n"
        );
    }

    #[test]
    fn handles_utf8_bom_and_invalid_keys() {
        let doc = "\u{feff}---\nstatus: Todo\n---\n\nBody\n";
        let updated = set_property(doc, "status", "Done");
        assert_eq!(updated, "\u{feff}---\nstatus: Done\n---\n\nBody\n");

        assert_eq!(set_property(doc, "bad:key", "x"), doc);
        assert_eq!(set_property(doc, "bad\nkey", "x"), doc);
        assert_eq!(set_property(doc, "bad\rkey", "x"), doc);
    }

    #[test]
    fn skips_unindented_sequences_deduplicates_keys_and_ignores_indented_fences() {
        let doc = "---\nnotes: |\n  ---\n  keep me\nitems:\n- one\n- two\nstatus: Old\nstatus: Dup\n---\n\n# Body\n";
        let updated = set_property(doc, "items", "replaced");
        assert!(updated.contains("  ---\n  keep me\n"));
        assert!(!updated.contains("- one"));
        assert!(!updated.contains("- two"));
        assert!(updated.contains("items: replaced\n"));

        let deduped = set_property(&updated, "status", "New");
        assert_eq!(deduped.matches("status:").count(), 1);
        assert!(deduped.contains("status: New\n"));
    }

    #[test]
    fn quotes_reserved_yaml_scalars_non_finite_numbers_flow_chars_and_newlines() {
        assert_eq!(yaml_scalar("true"), "true");
        assert_eq!(yaml_scalar("false"), "false");
        assert_eq!(yaml_scalar("42.5"), "42.5");
        assert_eq!(yaml_scalar("NaN"), "\"NaN\"");
        assert_eq!(yaml_scalar("inf"), "\"inf\"");
        assert_eq!(yaml_scalar("-inf"), "\"-inf\"");
        assert_eq!(yaml_scalar("null"), "\"null\"");
        assert_eq!(yaml_scalar("~"), "\"~\"");
        assert_eq!(yaml_scalar("yes"), "\"yes\"");
        assert_eq!(yaml_scalar("no"), "\"no\"");
        assert_eq!(yaml_scalar("on"), "\"on\"");
        assert_eq!(yaml_scalar("off"), "\"off\"");
        assert_eq!(yaml_scalar("True"), "\"True\"");
        assert_eq!(yaml_scalar("a, b"), "\"a, b\"");
        assert_eq!(yaml_scalar("foo [bar]"), "\"foo [bar]\"");
        assert_eq!(yaml_scalar("line1\nline2\r\n"), "\"line1\\nline2\"");
    }
}
