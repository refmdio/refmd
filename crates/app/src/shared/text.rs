//! Text helpers of the editor and lists, independent of the engine.

pub use refmd_web_api::splice;

/// Where a byte offset in `old` lands in `new`, when `new` differs from
/// `old` by one replaced span. Text inserted exactly at the offset stays
/// after it.
pub fn map_offset(old: &str, new: &str, offset: usize) -> usize {
    let Some((start, removed, inserted)) = splice(old, new) else {
        return offset.min(new.len());
    };
    let mapped = if offset <= start {
        offset
    } else if offset >= start + removed {
        offset - removed + inserted.len()
    } else {
        start + inserted.len()
    };
    let mut mapped = mapped.min(new.len());
    while !new.is_char_boundary(mapped) {
        mapped -= 1;
    }
    mapped
}

/// The zero-based line and character of a byte offset.
pub fn line_and_column(text: &str, offset: usize) -> (u32, u32) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let line = before.matches('\n').count();
    let column = before.rsplit('\n').next().unwrap_or("").chars().count();
    (line as u32, column as u32)
}

/// The start of an identifier, as an account or device without a name is
/// told apart: its first three bytes in uppercase hexadecimal, such as
/// `D8624E`, the same everywhere the interface shows one.
pub fn short_id(id: &[u8]) -> String {
    id.iter()
        .take(3)
        .map(|byte| format!("{byte:02X}"))
        .collect()
}

/// The time now, in milliseconds since 1970-01-01T00:00:00Z.
pub fn now_millis() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as u64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis() as u64)
    }
}

/// The title to show for a document or folder.
pub fn display_title(title: &str) -> String {
    if title.trim().is_empty() {
        crate::i18n::tr("common.untitled").to_string()
    } else {
        title.to_owned()
    }
}

/// A time in UTC, as `YYYY-MM-DD HH:MM UTC`.
pub fn format_time(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    let days = (seconds / 86_400) as i64;
    let (hour, minute) = ((seconds % 86_400) / 3600, (seconds % 3600) / 60);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    crate::i18n::format_datetime(year, month as u32, day as u32, hour as u32, minute as u32)
}

#[cfg(test)]
mod tests {
    use super::{display_title, format_time, line_and_column, map_offset};

    #[test]
    fn keeps_the_caret_in_the_text_around_it() {
        assert_eq!(map_offset("hello", "XXhello", 3), 5);
        assert_eq!(map_offset("hello", "helloXX", 3), 3);
        assert_eq!(map_offset("abcdef", "aXf", 3), 2);
        assert_eq!(map_offset("日本", "日本語", 6), 6);
        assert_eq!(map_offset("abc", "abc", 9), 3);
        assert_eq!(line_and_column("ab\nc日d", 7), (1, 2));
        assert_eq!(line_and_column("日", 1), (0, 0));
    }

    #[test]
    fn titles_and_times() {
        assert_eq!(display_title("  "), "Untitled");
        assert_eq!(display_title("Plan"), "Plan");
        assert_eq!(format_time(0), "1970-01-01 00:00 UTC");
        assert_eq!(
            format_time(1_796_428_800_000 + 3_660_000),
            "2026-12-05 01:01 UTC"
        );
    }
}
