//! Date parsing utilities for absolute and relative extension date strings.

use chrono::{DateTime, Duration, Months, NaiveDate, TimeZone, Utc};
use regex::Regex;
use std::sync::LazyLock;

static RELATIVE_DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(\d+|an?)\s+(second|sec|minute|min|hour|hr|day|week|wk|month|mo|year|yr)s?\s+ago$",
    )
    .expect("valid relative date regex")
});

const DATE_FORMATS: &[&str] = &[
    "%B %e, %Y",
    "%b %e, %Y",
    "%e %B %Y",
    "%e %b %Y",
    "%B %d, %Y",
    "%b %d, %Y",
    "%Y-%m-%d",
    "%m/%d/%Y",
    "%Y/%m/%d",
];

/// Parses an absolute or relative date string into UTC epoch milliseconds.
#[must_use]
pub fn parse_date(raw: &str) -> Option<i64> {
    parse_date_at(raw, Utc::now())
}

/// Deterministic variant of [`parse_date`] relative to `now`.
#[must_use]
pub fn parse_date_at(raw: &str, now: DateTime<Utc>) -> Option<i64> {
    let normalized = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp_millis());
    }

    for fmt in DATE_FORMATS {
        if let Ok(d) = NaiveDate::parse_from_str(trimmed, fmt)
            && let Some(ndt) = d.and_hms_opt(0, 0, 0)
        {
            return Some(Utc.from_utc_datetime(&ndt).timestamp_millis());
        }
    }

    parse_relative_at(trimmed, now)
}

fn parse_relative_at(trimmed: &str, now: DateTime<Utc>) -> Option<i64> {
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "just now" | "now" => return Some(now.timestamp_millis()),
        "today" => {
            let ndt = now.date_naive().and_hms_opt(0, 0, 0)?;
            return Some(Utc.from_utc_datetime(&ndt).timestamp_millis());
        }
        "yesterday" => {
            let day = now.date_naive().pred_opt()?;
            let ndt = day.and_hms_opt(0, 0, 0)?;
            return Some(Utc.from_utc_datetime(&ndt).timestamp_millis());
        }
        _ => {}
    }

    let caps = RELATIVE_DATE_RE.captures(&lower)?;
    let amount: u32 = match &caps[1] {
        "a" | "an" => 1,
        num => num.parse().ok()?,
    };
    let unit = &caps[2];
    let dt = match unit {
        "second" | "sec" => now - Duration::seconds(i64::from(amount)),
        "minute" | "min" => now - Duration::minutes(i64::from(amount)),
        "hour" | "hr" => now - Duration::hours(i64::from(amount)),
        "day" => now - Duration::days(i64::from(amount)),
        "week" | "wk" => now - Duration::weeks(i64::from(amount)),
        "month" | "mo" => now.checked_sub_months(Months::new(amount))?,
        "year" | "yr" => now.checked_sub_months(Months::new(amount.saturating_mul(12)))?,
        _ => return None,
    };
    Some(dt.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 6, 15, 12, 30, 0).unwrap()
    }

    #[test]
    fn parses_rfc3339_and_common_wordpress_dates() {
        assert_eq!(
            parse_date("2026-06-15T12:00:00Z"),
            Some(
                Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0)
                    .unwrap()
                    .timestamp_millis()
            )
        );
        assert_eq!(
            parse_date("June 5, 2026"),
            Some(
                Utc.with_ymd_and_hms(2026, 6, 5, 0, 0, 0)
                    .unwrap()
                    .timestamp_millis()
            )
        );
        assert_eq!(
            parse_date("5 Jan 2026"),
            Some(
                Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0)
                    .unwrap()
                    .timestamp_millis()
            )
        );
        assert_eq!(
            parse_date("2026-01-05"),
            Some(
                Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0)
                    .unwrap()
                    .timestamp_millis()
            )
        );
    }

    #[test]
    fn parses_relative_dates_deterministically() {
        let now = fixed_now();
        assert_eq!(
            parse_date_at("today", now),
            Some(
                Utc.with_ymd_and_hms(2026, 6, 15, 0, 0, 0)
                    .unwrap()
                    .timestamp_millis()
            )
        );
        assert_eq!(
            parse_date_at("yesterday", now),
            Some(
                Utc.with_ymd_and_hms(2026, 6, 14, 0, 0, 0)
                    .unwrap()
                    .timestamp_millis()
            )
        );
        assert_eq!(
            parse_date_at("3 hours ago", now),
            Some((now - Duration::hours(3)).timestamp_millis())
        );
        assert_eq!(
            parse_date_at("2 months ago", now),
            Some(
                Utc.with_ymd_and_hms(2026, 4, 15, 12, 30, 0)
                    .unwrap()
                    .timestamp_millis()
            )
        );
        assert_eq!(
            parse_date_at("an hour ago", now),
            Some((now - Duration::hours(1)).timestamp_millis())
        );
        assert_eq!(parse_date_at("New", now), None);
    }
}
