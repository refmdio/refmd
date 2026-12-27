//! Equivalence Partitioning (EP) and Boundary Value Analysis (BVA) tests for
//! `refmd-markdown`: calendar date/datetime validation and frontmatter fence
//! splitting/masking.

use refmd_markdown::front_matter::{self, is_date, is_datetime};
use rstest::rstest;

// ============================================================================
// 1. Calendar Date & Datetime BVA
// ============================================================================

#[rstest]
#[case::century_non_leap_1900("1900-02-29", false)]
#[case::century_non_leap_1900_feb_28("1900-02-28", true)]
#[case::quadricentennial_leap_2000("2000-02-29", true)]
#[case::ordinary_leap_2024("2024-02-29", true)]
#[case::non_leap_2025("2025-02-29", false)]
#[case::april_30_valid("2026-04-30", true)]
#[case::april_31_invalid("2026-04-31", false)]
#[case::june_30_valid("2026-06-30", true)]
#[case::june_31_invalid("2026-06-31", false)]
#[case::december_31_valid("2026-12-31", true)]
#[case::december_32_invalid("2026-12-32", false)]
#[case::month_00_invalid("2026-00-15", false)]
#[case::month_13_invalid("2026-13-01", false)]
#[case::day_00_invalid("2026-01-00", false)]
#[case::day_32_invalid("2026-01-32", false)]
#[case::year_0000_proleptic_iso8601("0000-01-01", true)]
#[case::year_0000_leap_feb_29("0000-02-29", true)]
#[case::year_0001_valid("0001-01-01", true)]
#[case::year_9999_valid("9999-12-31", true)]
#[case::short_month("2026-4-30", false)]
#[case::trailing_chars("2026-04-30 ", false)]
fn is_date_validates_iso8601_calendar_ranges_and_leap_years(
    #[case] input: &str,
    #[case] expected: bool,
) {
    assert_eq!(is_date(input), expected, "input={input:?}");
}

#[rstest]
#[case::min_time("2026-04-30T00:00", true)]
#[case::max_time_hm("2026-04-30T23:59", true)]
#[case::max_time_hms("2026-04-30T23:59:59", true)]
#[case::hour_24_invalid("2026-04-30T24:00", false)]
#[case::minute_60_invalid("2026-04-30T12:60", false)]
#[case::second_60_invalid("2026-04-30T12:00:60", false)]
#[case::leap_year_datetime_valid("2000-02-29T12:30:45", true)]
#[case::non_leap_datetime_invalid("1900-02-29T12:30:45", false)]
#[case::space_separator_invalid("2026-04-30 12:00", false)]
fn is_datetime_validates_iso8601_time_components_and_separator(
    #[case] input: &str,
    #[case] expected: bool,
) {
    assert_eq!(is_datetime(input), expected, "input={input:?}");
}

// ============================================================================
// 2. Frontmatter Fence BVA
// ============================================================================

#[rstest]
#[case::lf_standard("---\ntitle: Hello\n---\nBody\n", Some("title: Hello\n"), "Body\n")]
#[case::crlf_standard(
    "---\r\ntitle: Hello\r\n---\r\nBody\r\n",
    Some("title: Hello\r\n"),
    "Body\r\n"
)]
#[case::dot_closing_fence("---\ntitle: Hello\n...\nBody\n", Some("title: Hello\n"), "Body\n")]
#[case::empty_frontmatter_lf("---\n---\nBody", Some(""), "Body")]
#[case::empty_frontmatter_crlf("---\r\n---\r\nBody", Some(""), "Body")]
#[case::closing_fence_at_eof_no_newline("---\ntitle: A\n---", Some("title: A\n"), "")]
#[case::unclosed_fence("---\ntitle: Hello\nBody", None, "---\ntitle: Hello\nBody")]
#[case::bom_prefix_not_root_fence(
    "\u{feff}---\ntitle: BOM\n---\nBody",
    None,
    "\u{feff}---\ntitle: BOM\n---\nBody"
)]
#[case::leading_blank_line_horizontal_rule(
    "\n---\ntitle: HR\n---\nBody",
    None,
    "\n---\ntitle: HR\n---\nBody"
)]
#[case::body_horizontal_rule_preserved("Intro\n\n---\n\nOutro\n", None, "Intro\n\n---\n\nOutro\n")]
fn front_matter_split_and_mask_preserve_offsets_across_fence_forms(
    #[case] input: &str,
    #[case] expected_front: Option<&str>,
    #[case] expected_body: &str,
) {
    let (front, body) = front_matter::split(input);
    assert_eq!(front, expected_front, "input={input:?}");
    assert_eq!(body, expected_body, "input={input:?}");

    // `mask` must preserve exact byte length and line count for offset stability.
    let masked = front_matter::mask(input);
    assert_eq!(masked.len(), input.len());
    assert_eq!(
        masked.bytes().filter(|&b| b == b'\n').count(),
        input.bytes().filter(|&b| b == b'\n').count()
    );
    assert!(masked.ends_with(expected_body));
}
