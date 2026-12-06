//! The local date and time an entry is written at, from the host's clock and
//! time zone offset, and the calendar arithmetic the timeline needs.

/// A local date and time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Local {
    /// Days since 1970-01-01.
    pub days: i64,
    pub hour: u32,
    pub minute: u32,
}

impl Local {
    /// The local time of `milliseconds` since 1970 at `offset` minutes east
    /// of UTC.
    pub fn at(milliseconds: i64, offset: i64) -> Self {
        let minutes = milliseconds.div_euclid(60_000) + offset;
        let days = minutes.div_euclid(24 * 60);
        let minute_of_day = minutes.rem_euclid(24 * 60);
        Self {
            days,
            hour: (minute_of_day / 60) as u32,
            minute: (minute_of_day % 60) as u32,
        }
    }

    pub fn date(&self) -> String {
        date(self.days)
    }

    pub fn time(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }
}

/// `YYYY-MM-DD` of a day since 1970-01-01 (Howard Hinnant's algorithm).
pub fn date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The day since 1970-01-01 of `YYYY-MM-DD`.
pub fn days(date: &str) -> Option<i64> {
    let year: i64 = date.get(0..4)?.parse().ok()?;
    let month: i64 = date.get(5..7)?.parse().ok()?;
    let day: i64 = date.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// The day of the week of a day since 1970-01-01: 0 for Sunday.
pub fn weekday(days: i64) -> usize {
    // 1970-01-01 was a Thursday.
    (days + 4).rem_euclid(7) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_times_and_dates() {
        // 2026-12-06T22:30:00Z is 07:30 the next day in Tokyo.
        let now = days("2026-12-06").unwrap() * 86_400_000 + (22 * 60 + 30) * 60_000;
        let tokyo = Local::at(now, 9 * 60);
        assert_eq!(
            (tokyo.date(), tokyo.time()),
            ("2026-12-07".into(), "07:30".into())
        );
        let new_york = Local::at(now, -5 * 60);
        assert_eq!(
            (new_york.date(), new_york.time()),
            ("2026-12-06".into(), "17:30".into())
        );
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(days("2024-02-29").map(date), Some("2024-02-29".into()));
        assert_eq!(weekday(days("2026-12-07").unwrap()), 1);
        assert_eq!(days("2026-13-01"), None);
    }
}
