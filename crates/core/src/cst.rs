//! The project's reporting calendar is China Standard Time (UTC+8, no DST):
//! daily buckets, the daily report and the history page's months all use it.

use jiff::civil::Date;

pub const OFFSET_S: i64 = 8 * 3600;
pub const DAY_S: i64 = 86_400;

/// Unix seconds at which the CST day containing `ts` starts.
pub fn day_start(ts: i64) -> i64 {
    (ts + OFFSET_S).div_euclid(DAY_S) * DAY_S - OFFSET_S
}

/// The CST calendar date containing `ts`.
pub fn date(ts: i64) -> Date {
    let days = (ts + OFFSET_S).div_euclid(DAY_S);
    Date::new(1970, 1, 1).expect("valid epoch").checked_add(jiff::Span::new().days(days)).expect("date in range")
}

/// Unix seconds at which CST `date` starts.
pub fn date_start(date: Date) -> i64 {
    let epoch = Date::new(1970, 1, 1).expect("valid epoch");
    let days = (date - epoch).get_days() as i64;
    days * DAY_S - OFFSET_S
}

/// `YYYY-MM-DD` of the CST day containing `ts`.
pub fn day_label(ts: i64) -> String {
    date(ts).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cst_boundaries() {
        let start = date_start(Date::new(2026, 12, 6).unwrap());
        // 2026-12-06 00:00 CST is 2026-12-05 16:00 UTC.
        assert_eq!(start, 1_796_486_400);
        assert_eq!(day_start(start), start);
        assert_eq!(day_start(start + DAY_S - 1), start);
        assert_eq!(day_start(start - 1), start - DAY_S);
        assert_eq!(day_label(start), "2026-12-06");
        assert_eq!(day_label(start - 1), "2026-12-05");
    }
}
