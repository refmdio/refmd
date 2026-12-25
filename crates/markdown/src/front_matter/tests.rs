use super::{Property, Value, end, mask, parse};

fn property(key: &str, value: Value) -> Property {
    Property {
        key: key.into(),
        value,
    }
}

#[test]
fn reads_the_values_front_matter_holds() {
    let front = "title: \"Q3 plan\"\ntags: [work, 'idea']\naliases:\n  - Plan\n  - Q3 # the quarter\ndraft: true\nsummary: >\n  Two\n  lines\nempty:\nnotes: a # comment\n# a comment\nnot a property\n";
    assert_eq!(
        parse(front),
        vec![
            property("title", Value::Text("Q3 plan".into())),
            property("tags", Value::List(vec!["work".into(), "idea".into()])),
            property("aliases", Value::List(vec!["Plan".into(), "Q3".into()])),
            property("draft", Value::Flag(true)),
            property("summary", Value::Text("Two lines".into())),
            property("empty", Value::Empty),
            property("notes", Value::Text("a".into())),
            property("", Value::Text("not a property".into())),
        ]
    );
    // A URL's colon is part of its value; a key needs a space after it.
    assert_eq!(
        parse("source: https://example.com/a#b\n"),
        vec![property(
            "source",
            Value::Text("https://example.com/a#b".into())
        )]
    );
}

#[test]
fn masks_front_matter_byte_for_byte() {
    let text = "---\nタイトル: 計画\n---\n# Heading\n";
    let masked = mask(text);
    assert_eq!(masked.len(), text.len());
    assert_eq!(end(text), Some(text.find("# Heading").unwrap()));
    assert!(masked.ends_with("# Heading\n"));
    assert!(masked[..end(text).unwrap()].trim().is_empty());
    assert_eq!(mask("# No front matter"), "# No front matter");
}

#[test]
fn surgical_properties_model_preserves_formatting_and_types() {
    use std::collections::BTreeMap;

    use super::{
        ModelResult, PropertyType, PropertyValue, add, apply_edit, coerce, is_date, is_datetime,
        parse_model, remove, rename, retype_value, set_value,
    };

    // Calendar validation including leap years.
    assert!(is_date("2024-02-29"));
    assert!(!is_date("2023-02-29"));
    assert!(!is_date("2024-13-01"));
    assert!(is_datetime("2024-02-29T23:59"));
    assert!(is_datetime("2024-02-29T23:59:59"));
    assert!(!is_datetime("2024-02-29T25:00"));

    // Byte-exact preservation of comments, blank gaps, and untouched entries.
    let doc = "---\n# keep this comment\ntitle: \"Hello\"\n\ntags:\n  - rust\n  - notes\ndone: false\ncount: 42\ndue: 2026-04-15\nnested:\n  a: 1\n---\n# Body\n";
    let overrides = BTreeMap::new();
    let ModelResult::Valid(block) = parse_model(doc, &overrides) else {
        panic!("expected valid frontmatter");
    };
    assert_eq!(block.entries.len(), 6);
    assert_eq!(block.entries[0].prop_type, PropertyType::Text);
    assert_eq!(block.entries[1].prop_type, PropertyType::Tags);
    assert_eq!(block.entries[2].prop_type, PropertyType::Checkbox);
    assert_eq!(block.entries[3].prop_type, PropertyType::Number);
    assert_eq!(block.entries[4].prop_type, PropertyType::Date);
    assert!(!block.entries[5].editable); // nested map stays read-only

    // Surgical checkbox toggle touches ONLY `done: false\n`.
    let edit = set_value(
        doc,
        "done",
        PropertyType::Checkbox,
        &PropertyValue::Bool(true),
        &overrides,
    )
    .unwrap();
    let updated = apply_edit(doc, &edit);
    assert!(updated.contains("# keep this comment\ntitle: \"Hello\"\n\ntags:\n  - rust\n  - notes\ndone: true\ncount: 42\n"));
    assert!(updated.contains("nested:\n  a: 1\n---\n# Body\n"));

    // Read-only entry refuses set_value, but still allows rename and remove.
    assert!(
        set_value(
            doc,
            "nested",
            PropertyType::Text,
            &PropertyValue::Text("x".into()),
            &overrides
        )
        .is_none()
    );
    let renamed = apply_edit(doc, &rename(doc, "nested", "meta").unwrap());
    assert!(renamed.contains("meta:\n  a: 1\n"));

    // String quoting round-trips values that look like bool/number/colon.
    let edit_true_str = set_value(
        doc,
        "title",
        PropertyType::Text,
        &PropertyValue::Text("true".into()),
        &overrides,
    )
    .unwrap();
    let with_quoted = apply_edit(doc, &edit_true_str);
    assert!(with_quoted.contains("title: \"true\"\n"));

    // Adding a property to a note without frontmatter creates a clean block.
    let plain = "# Hello\n";
    let added = apply_edit(
        plain,
        &add(plain, "tags", PropertyType::Tags, &PropertyValue::Empty).unwrap(),
    );
    assert_eq!(added, "---\ntags:\n---\n# Hello\n");

    // Removing the only property removes the empty frontmatter block.
    let removed = apply_edit(&added, &remove(&added, "tags").unwrap());
    assert_eq!(removed, plain);

    // Invalid YAML (unclosed or tab-indented) returns Invalid and refuses all edits.
    assert!(matches!(
        parse_model("---\ntitle: hi\n", &overrides),
        ModelResult::Invalid(_)
    ));
    assert!(matches!(
        parse_model("---\n\tbad: 1\n---\n", &overrides),
        ModelResult::Invalid(_)
    ));
    assert!(
        add(
            "---\nunclosed: 1\n",
            "x",
            PropertyType::Text,
            &PropertyValue::Empty
        )
        .is_none()
    );

    // Coerce & retype.
    assert_eq!(
        coerce(PropertyType::Number, "3.5"),
        Some(PropertyValue::Number(3.5))
    );
    assert_eq!(coerce(PropertyType::Number, "abc"), None);
    assert_eq!(
        retype_value(&PropertyValue::Text("42".into()), PropertyType::Number),
        Some(PropertyValue::Number(42.0))
    );
}

#[test]
fn unterminated_quoted_keys_and_flow_lists_never_panic() {
    use std::collections::BTreeMap;

    use super::{
        ModelResult, PropertyType, PropertyValue, add, apply_edit, coerce, emit_key, emit_str,
        parse_model, remove, rename, retype_value, set_value,
    };

    let overrides = BTreeMap::new();

    // Exact shrunk proptest input: doc = "", key = "\"", new_key = "", raw_val = "\\"
    let (doc, key, new_key, raw_val) = ("", "\"", "", "\\");
    let _ = emit_key(key);
    let _ = emit_str(raw_val);
    let value = coerce(PropertyType::Text, raw_val)
        .unwrap_or_else(|| PropertyValue::Text(raw_val.to_owned()));
    let _ = retype_value(&value, PropertyType::Text);
    assert!(set_value(doc, key, PropertyType::Text, &value, &overrides).is_none());
    assert!(rename(doc, key, new_key).is_none());
    assert!(remove(doc, key).is_none());
    if let Some(te) = add(doc, key, PropertyType::Text, &value) {
        let added = apply_edit(doc, &te);
        assert!(matches!(
            parse_model(&added, &overrides),
            ModelResult::Valid(_)
        ));
    }
    let structured = format!("---\n{key}: {raw_val}\n---\n{doc}");
    assert!(matches!(
        parse_model(&structured, &overrides),
        ModelResult::Invalid(_)
    ));
    assert!(rename(&structured, key, new_key).is_none());
    assert!(remove(&structured, key).is_none());

    // Unterminated quoted keys with trailing backslash, backslash before multi-byte
    // UTF-8, and trailing escaped single quotes (`''`).
    for bad_line in [
        "\"\\",
        "\": \\",
        "\"key\\",
        "\"\\あ",
        "\"\\あ: 1",
        "\": \\あ",
        "'",
        "''",
        "'key''",
        "'key'': 1",
        "'あ''",
    ] {
        let fm = format!("---\n{bad_line}\n---\n");
        assert!(
            matches!(parse_model(&fm, &overrides), ModelResult::Invalid(_)),
            "expected Invalid for unterminated key line {bad_line:?}"
        );
    }

    // Unterminated flow-list items with escapes and multi-byte UTF-8 stay read-only without panicking.
    for bad_list in ["[\"\\", "[\"\\]", "[\"\\あ]", "['a'']"] {
        let fm = format!("---\ntags: {bad_list}\n---\n");
        let ModelResult::Valid(block) = parse_model(&fm, &overrides) else {
            panic!("expected valid block with read-only entry for {bad_list:?}");
        };
        assert!(!block.entries[0].editable);
    }
}
