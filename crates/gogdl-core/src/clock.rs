//! Time helpers with no external dependency.
//!
//! GOG publishes RFC 3339 timestamps in cloud save metadata and accepts the
//! same format for achievement unlocks. The conversion is deliberately small
//! and covered by tests so cloud comparisons stay stable.

use std::time::{SystemTime, UNIX_EPOCH};

/// Current time as fractional Unix seconds.
pub fn now_epoch_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

/// Current time as whole Unix seconds.
pub fn now_epoch() -> i64 {
    now_epoch_f64() as i64
}

/// Format Unix seconds as `YYYY-MM-DDTHH:MM:SS+00:00`.
pub fn format_rfc3339(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let seconds = epoch.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

/// Parse an RFC 3339 timestamp into fractional Unix seconds.
///
/// Accepts `Z`, `+HH:MM`, `-HH:MM` and an optional fractional part. GOG
/// sometimes omits seconds; the parser accepts that form too.
pub fn parse_rfc3339(value: &str) -> Option<f64> {
    let value = value.trim();
    if value.len() < 16 {
        return None;
    }
    let (date, rest) = value.split_once('T')?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: i64 = date_parts.next()?.parse().ok()?;
    let day: i64 = date_parts.next()?.parse().ok()?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let (time, offset_seconds) = split_offset(rest)?;
    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let second_part = time_parts.next().unwrap_or("0");
    if time_parts.next().is_some() || hour > 23 || minute > 59 {
        return None;
    }
    let (second_text, fraction_text) = match second_part.split_once('.') {
        Some((second, fraction)) => (second, fraction),
        None => (second_part, ""),
    };
    let second: i64 = if second_text.is_empty() {
        0
    } else {
        second_text.parse().ok()?
    };
    if second > 60 {
        return None;
    }
    let fraction = if fraction_text.is_empty() {
        0.0
    } else {
        if !fraction_text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let digits = fraction_text
            .get(..fraction_text.len().min(9))
            .unwrap_or(fraction_text);
        format!("0.{digits}").parse::<f64>().ok()?
    };

    let days = days_from_civil(year, month, day);
    let local = days * 86_400 + hour * 3600 + minute * 60 + second;
    Some((local - offset_seconds) as f64 + fraction)
}

fn split_offset(rest: &str) -> Option<(&str, i64)> {
    if let Some(time) = rest.strip_suffix('Z') {
        return Some((time, 0));
    }
    let bytes = rest.as_bytes();
    let mut offset_at = None;
    for (index, byte) in bytes.iter().enumerate().skip(8) {
        if *byte == b'+' || *byte == b'-' {
            offset_at = Some(index);
            break;
        }
    }
    let index = offset_at?;
    let (time, offset) = rest.split_at(index);
    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let offset = offset.trim_start_matches(['+', '-']);
    let (hours, minutes) = offset.split_once(':')?;
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = minutes.parse().ok()?;
    Some((time, sign * (hours * 3600 + minutes * 60)))
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Civil date for days since 1970-01-01.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_round_trip() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00+00:00"), Some(0.0));
        assert_eq!(format_rfc3339(1_765_504_800), "2025-12-12T02:00:00+00:00");
        assert_eq!(parse_rfc3339("2025-12-12T02:00:00Z"), Some(1_765_504_800.0));
    }

    #[test]
    fn timestamps_with_offsets_and_fractions() {
        assert_eq!(
            parse_rfc3339("2025-12-12T04:00:00.500+02:00"),
            Some(1_765_504_800.5)
        );
        assert_eq!(
            parse_rfc3339("2025-12-11T21:00:00-05:00"),
            Some(1_765_504_800.0)
        );
    }

    #[test]
    fn invalid_timestamps_are_rejected() {
        assert_eq!(parse_rfc3339(""), None);
        assert_eq!(parse_rfc3339("2025-13-09T10:00:00Z"), None);
        assert_eq!(parse_rfc3339("2025-12-09 10:00:00"), None);
        assert_eq!(parse_rfc3339("2025-12-09T10:00:00+"), None);
    }

    #[test]
    fn civil_days_round_trip() {
        for day in [-1000, -1, 0, 1, 20_000, 100_000] {
            let (year, month, date) = civil_from_days(day);
            assert_eq!(days_from_civil(year, month as i64, date as i64), day);
        }
    }
}
