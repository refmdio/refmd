//! Equivalence Partitioning (EP) and Boundary Value Analysis (BVA) tests for
//! `refmd-model`: ZIP codec boundaries, theme package rules, ID encoding, and
//! calendar/handle helpers.

use refmd_model::theme_package::{
    ThemeEntryPlace, classify_theme_entry, is_theme_font_signature, is_valid_theme_id,
};
use refmd_model::{civil_from_days, decode_id, encode_id, is_federated_handle};
use rstest::rstest;

// ============================================================================
// 1. ZIP Codec BVA (feature = "zip")
// ============================================================================

#[cfg(feature = "zip")]
mod zip_archive {
    use refmd_model::zip::{ZipError, entries_up_to, is_unsafe_path, read, write_entries};
    use rstest::rstest;

    #[rstest]
    #[case::zero_entries(0, 0, true)]
    #[case::one_entry_at_limit(1, 1, true)]
    #[case::three_entries_at_limit(3, 3, true)]
    #[case::four_entries_exceeds_limit_3(4, 3, false)]
    fn zip_entry_count_boundaries(
        #[case] count: usize,
        #[case] max_entries: usize,
        #[case] should_succeed: bool,
    ) {
        let owned: Vec<(String, Vec<u8>)> = (0..count)
            .map(|i| (format!("file_{i}.txt"), format!("payload-{i}").into_bytes()))
            .collect();
        let specs: Vec<(&str, &[u8], bool)> = owned
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_slice(), false))
            .collect();
        let archive = write_entries(&specs).expect("write zip");
        let res = entries_up_to(&archive, max_entries);
        if should_succeed {
            let entries = res.expect("entries within limit");
            assert_eq!(entries.len(), count);
            for (entry, (_, expected)) in entries.iter().zip(owned.iter()) {
                assert_eq!(read(&archive, entry).unwrap(), *expected);
            }
        } else {
            assert_eq!(res.unwrap_err(), ZipError::TooLarge);
        }
    }

    #[rstest]
    #[case::stored_empty("", false)]
    #[case::deflated_empty("", true)]
    #[case::stored_single_byte("x", false)]
    #[case::deflated_single_byte("x", true)]
    #[case::stored_repetitive(&"refmd-".repeat(200), false)]
    #[case::deflated_repetitive(&"refmd-".repeat(200), true)]
    fn zip_stored_and_deflated_round_trip(#[case] payload: &str, #[case] deflated: bool) {
        let archive = write_entries(&[("notes/doc.md", payload.as_bytes(), deflated)]).unwrap();
        let entries = entries_up_to(&archive, 8).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "notes/doc.md");
        assert_eq!(read(&archive, &entries[0]).unwrap(), payload.as_bytes());
    }

    #[rstest]
    #[case::parent_traversal("../secret.txt", true)]
    #[case::nested_traversal("a/../../secret.txt", true)]
    #[case::leading_slash("/etc/passwd", true)]
    #[case::windows_backslash("notes\\doc.md", true)]
    #[case::safe_nested("notes/2026/plan.md", false)]
    #[case::safe_dot_in_name("notes/v1..2.md", false)]
    fn zip_rejects_unsafe_archive_entry_paths(#[case] path: &str, #[case] unsafe_expected: bool) {
        assert_eq!(is_unsafe_path(path), unsafe_expected);
        let archive = write_entries(&[(path, b"body", false)]).unwrap();
        let res = entries_up_to(&archive, 8);
        if unsafe_expected {
            assert_eq!(res.unwrap_err(), ZipError::Entry(path.to_owned()));
        } else {
            assert_eq!(res.unwrap().len(), 1);
        }
    }

    #[test]
    fn zip_rejects_truncated_eocd_and_corrupted_crc() {
        // 21 bytes is 1 byte below minimum 22-byte EOCD.
        assert_eq!(
            entries_up_to(&[0u8; 21], 8).unwrap_err(),
            ZipError::Unreadable
        );

        let mut archive = write_entries(&[("a.txt", b"hello world", false)]).unwrap();
        let entries = entries_up_to(&archive, 8).unwrap();
        // Flip a payload byte so CRC verification fails.
        let local_data_pos = 30 + "a.txt".len();
        archive[local_data_pos] ^= 0xff;
        assert_eq!(
            read(&archive, &entries[0]).unwrap_err(),
            ZipError::Unreadable
        );
    }
}

// ============================================================================
// 2. Theme Package Rules BVA
// ============================================================================

#[rstest]
#[case::manifest("theme.json", Some(ThemeEntryPlace::Manifest))]
#[case::style("style.css", Some(ThemeEntryPlace::Style))]
#[case::fonts_dir("fonts/", Some(ThemeEntryPlace::Directory))]
#[case::images_dir("images/", Some(ThemeEntryPlace::Directory))]
#[case::valid_ttf("fonts/Inter-Regular.ttf", Some(ThemeEntryPlace::Font("Inter-Regular.ttf".into())))]
#[case::valid_otf("fonts/Mono.OTF", Some(ThemeEntryPlace::Font("Mono.OTF".into())))]
#[case::disallowed_woff2("fonts/Inter.woff2", None)]
#[case::valid_webp("images/bg.webp", Some(ThemeEntryPlace::Image("bg.webp".into())))]
#[case::disallowed_svg("images/icon.svg", None)]
#[case::dotfile_rejected("fonts/.hidden.ttf", None)]
#[case::traversal_rejected("fonts/../evil.ttf", None)]
#[case::name_len_128_valid(&format!("fonts/{}.ttf", "a".repeat(124)), Some(ThemeEntryPlace::Font(format!("{}.ttf", "a".repeat(124)))))]
#[case::name_len_129_rejected(&format!("fonts/{}.ttf", "a".repeat(125)), None)]
fn classify_theme_entry_validates_paths_extensions_and_name_length(
    #[case] path: &str,
    #[case] expected: Option<ThemeEntryPlace>,
) {
    assert_eq!(classify_theme_entry(path), expected);
}

#[rstest]
#[case::ttf_magic(&[0x00, 0x01, 0x00, 0x00, 0x00], true)]
#[case::otf_magic(b"OTTO\x00", true)]
#[case::apple_true(b"true\x00", true)]
#[case::ttc_collection(b"ttcf\x00", true)]
#[case::too_short_3_bytes(b"OTT", false)]
#[case::png_magic(&[0x89, b'P', b'N', b'G'], false)]
fn theme_font_signature_accepts_only_opentype_and_truetype_headers(
    #[case] data: &[u8],
    #[case] expected: bool,
) {
    assert_eq!(is_theme_font_signature(data), expected);
}

#[rstest]
#[case::single_label("refmd", false)]
#[case::two_labels("io.refmd", true)]
#[case::exact_255_bytes(&format!("{}.{}", "a".repeat(127), "b".repeat(127)), true)]
#[case::over_256_bytes(&format!("{}.{}", "a".repeat(128), "b".repeat(127)), false)]
#[case::uppercase_rejected("io.RefMD", false)]
#[case::empty_segment("io..refmd", false)]
fn theme_id_requires_reverse_dns_labels_within_length_limit(
    #[case] id: &str,
    #[case] expected: bool,
) {
    assert_eq!(is_valid_theme_id(id), expected);
}

// ============================================================================
// 3. ID Encoding, Handle Parity, & Civil Calendar BVA
// ============================================================================

#[test]
fn id_encoding_round_trip_and_length_boundaries() {
    let id = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 255];
    let encoded = encode_id(&id);
    assert_eq!(encoded.len(), 22);
    assert_eq!(decode_id(&encoded), Some(id));
    assert_eq!(decode_id(&encoded[..21]), None);
    assert_eq!(decode_id(&format!("{encoded}A")), None);
    assert_eq!(decode_id(""), None);
}

#[rstest]
#[case::epoch(0, (1970, 1, 1))]
#[case::day_before_epoch(-1, (1969, 12, 31))]
#[case::leap_2000_feb_29(11016, (2000, 2, 29))]
#[case::non_leap_1900_mar_1(-25508, (1900, 3, 1))]
#[case::leap_2024_feb_29(19782, (2024, 2, 29))]
fn civil_from_days_handles_epoch_and_leap_year_boundaries(
    #[case] days: i64,
    #[case] expected: (i64, u32, u32),
) {
    assert_eq!(civil_from_days(days), expected);
}

#[rstest]
#[case::valid_handle("@alice:example.com", true)]
#[case::short_localpart("@ab:example.com", false)]
#[case::missing_at("alice:example.com", false)]
fn is_federated_handle_validates_prefix_and_localpart_length(
    #[case] handle: &str,
    #[case] expected: bool,
) {
    assert_eq!(is_federated_handle(handle), expected);
}
