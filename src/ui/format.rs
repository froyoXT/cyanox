//! Relative timestamps without a date crate. Calendar dates are UTC.

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const DAY_CUTOFF: i64 = 14 * DAY;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Format `unix_secs` relative to `now`.
///
/// Buckets: `"now"`, `"12m"`, `"5h"`, `"6d"`, `"Mar 12"` (same UTC year, after 14 days),
/// otherwise the four-digit UTC year. Future times within a minute are `"now"`.
pub fn relative_time(unix_secs: i64, now: i64) -> String {
    let delta = now.saturating_sub(unix_secs);
    if (-MINUTE..MINUTE).contains(&delta) {
        return "now".to_string();
    }
    if (0..HOUR).contains(&delta) {
        return format!("{}m", (delta / MINUTE).max(1));
    }
    if (0..DAY).contains(&delta) {
        return format!("{}h", (delta / HOUR).max(1));
    }
    if (0..DAY_CUTOFF).contains(&delta) {
        return format!("{}d", (delta / DAY).max(1));
    }

    let (year, month, day) = civil_date(unix_secs);
    let (now_year, _, _) = civil_date(now);
    if year == now_year {
        let name = MONTHS
            .get(month.saturating_sub(1) as usize)
            .copied()
            .unwrap_or("Jan");
        format!("{name} {day}")
    } else {
        format!("{year}")
    }
}

/// Howard Hinnant's `civil_from_days`, shifted so day 0 is 1970-01-01 UTC.
fn civil_date(unix_secs: i64) -> (i32, u32, u32) {
    let days = unix_secs.div_euclid(DAY);
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    let year = i32::try_from(year).unwrap_or(if year < 0 { i32::MIN } else { i32::MAX });
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_match_gitlens_labels() {
        let now = 1_797_379_200;
        assert_eq!(relative_time(now - 30, now), "now");
        assert_eq!(relative_time(now - 12 * MINUTE, now), "12m");
        assert_eq!(relative_time(now - 5 * HOUR, now), "5h");
        assert_eq!(relative_time(now - 6 * DAY, now), "6d");
        assert_eq!(relative_time(1_773_273_600, now), "Mar 12");
        assert_eq!(relative_time(1_710_201_600, now), "2024");
    }

    #[test]
    fn unix_epoch_is_jan_1_1970() {
        assert_eq!(civil_date(0), (1970, 1, 1));
        assert_eq!(civil_date(1_710_201_600), (2024, 3, 12));
    }
}