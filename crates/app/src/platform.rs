//! Platform clock, timezone offset, and local file-read seam so `crate::shared`
//! stays independent of `std::fs` and browser `js_sys::Date`.

use std::path::Path;

/// Current wall-clock time in milliseconds since `1970-01-01T00:00:00Z`.
pub(crate) fn now_millis() -> u64 {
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

/// Device local timezone offset from UTC at `milliseconds`, in minutes east of UTC.
pub(crate) fn local_offset_minutes(milliseconds: i64) -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        jiff::Timestamp::from_millisecond(milliseconds)
            .map(|at| i64::from(jiff::tz::TimeZone::system().to_offset(at).seconds()) / 60)
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        // The browser reports minutes west of UTC.
        let at = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(milliseconds as f64));
        -(at.get_timezone_offset() as i64)
    }
}

/// Reads a regular file from the native filesystem, returning `None` on Web or
/// when `path` is unreadable or not a regular file.
pub(crate) fn read_local_file(path: &Path) -> Option<Vec<u8>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        path.is_file().then(|| std::fs::read(path).ok()).flatten()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = path;
        None
    }
}
