//! Meta's time strings ("2026-10-21T18:11:04-0300"), shown and picked in this
//! computer's time zone.

use chrono::{DateTime, FixedOffset, Local, NaiveDate, TimeZone};

/// A time as Meta writes it; RFC 3339 ("…-03:00") is accepted too.
pub fn parse(s: &str) -> Option<DateTime<FixedOffset>> {
    let s = s.trim();
    DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%z").or_else(|_| DateTime::parse_from_rfc3339(s)).ok()
}

/// The same instant in this computer's time zone.
pub fn local(s: &str) -> Option<DateTime<Local>> {
    parse(s).map(|t| t.with_timezone(&Local))
}

/// How Meta takes it, with the offset of `t`: "2026-11-20T09:00:00-0300".
pub fn to_meta<Tz: TimeZone>(t: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    t.format("%Y-%m-%dT%H:%M:%S%z").to_string()
}

/// A date and time on this computer's clock. A time skipped by a daylight-saving change
/// moves to the first one that exists after it; a repeated one takes the first.
pub fn at(date: NaiveDate, hour: u32, minute: u32) -> Option<DateTime<Local>> {
    at_in(&Local, date, hour, minute)
}

fn at_in<Tz: TimeZone>(tz: &Tz, date: NaiveDate, hour: u32, minute: u32) -> Option<DateTime<Tz>> {
    let naive = date.and_hms_opt(hour, minute, 0)?;
    (0..=3).find_map(|h| tz.from_local_datetime(&(naive + chrono::Duration::hours(h))).earliest())
}

/// "Thu 15 May 2025, 09:16" on this computer's clock; the text itself when unreadable.
pub fn long_text(s: &str) -> String {
    text_in(&Local, s, "%a %-d %b %Y, %H:%M")
}

/// "2025-05-15 09:16" on this computer's clock (tables: sorts as text, fits a column).
pub fn short_text(s: &str) -> String {
    text_in(&Local, s, "%Y-%m-%d %H:%M")
}

fn text_in<Tz: TimeZone>(tz: &Tz, s: &str, fmt: &str) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match parse(s) {
        Some(t) => t.with_timezone(tz).format(fmt).to_string(),
        None => s.to_string(),
    }
}

/// "UTC−03:00", "UTC+01:00".
pub fn offset_text(o: FixedOffset) -> String {
    let secs = o.local_minus_utc();
    let sign = if secs < 0 { '−' } else { '+' };
    let m = secs.unsigned_abs() / 60;
    format!("UTC{sign}{:02}:{:02}", m / 60, m % 60)
}

/// This computer's offset from UTC at the instant `t` (it changes with daylight saving).
pub fn local_offset_at(t: &DateTime<FixedOffset>) -> FixedOffset {
    *t.with_timezone(&Local).offset()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brt() -> FixedOffset {
        FixedOffset::west_opt(3 * 3600).unwrap()
    }

    #[test]
    fn reads_both_formats_and_writes_metas() {
        let a = parse("2025-05-15T09:16:50-0300").unwrap();
        let b = parse("2025-05-15T12:16:50+00:00").unwrap();
        assert_eq!(a, b, "same instant");
        assert_eq!(to_meta(&a), "2025-05-15T09:16:50-0300");
        assert_eq!(to_meta(&b), "2025-05-15T12:16:50+0000");
        assert!(parse("").is_none() && parse("tomorrow").is_none());
    }

    #[test]
    fn shown_on_the_clock_of_the_zone() {
        let madrid = FixedOffset::east_opt(3600).unwrap();
        assert_eq!(text_in(&brt(), "2025-05-15T09:16:50-0300", "%Y-%m-%d %H:%M"), "2025-05-15 09:16");
        assert_eq!(text_in(&madrid, "2025-05-15T09:16:50-0300", "%Y-%m-%d %H:%M"), "2025-05-15 13:16");
        assert_eq!(text_in(&brt(), "2025-05-15T09:16:50-0300", "%a %-d %b %Y, %H:%M"), "Thu 15 May 2025, 09:16");
        assert_eq!(text_in(&brt(), "not a time", "%H:%M"), "not a time", "unreadable text is shown as it is");
        assert_eq!(offset_text(brt()), "UTC−03:00");
        assert_eq!(offset_text(madrid), "UTC+01:00");
    }

    #[test]
    fn picks_a_local_time() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        let t = at_in(&brt(), d, 9, 30).unwrap();
        assert_eq!(to_meta(&t), "2026-11-20T09:30:00-0300");
        assert!(at_in(&brt(), d, 24, 0).is_none(), "hour out of range");
    }
}
