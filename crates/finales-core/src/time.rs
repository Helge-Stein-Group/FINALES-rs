//! UTC timestamps and ISO 8601 durations.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// Microseconds since 1970-01-01T00:00:00Z.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub i64);

const MICROS: i64 = 1_000_000;
const DAY: i64 = 86_400;

// Civil-date conversions after Howard Hinnant's public-domain algorithms.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

impl Timestamp {
    pub fn now() -> Timestamp {
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        Timestamp(since.as_micros() as i64)
    }

    pub fn from_secs(secs: i64) -> Timestamp {
        Timestamp(secs * MICROS)
    }

    pub fn secs(&self) -> i64 {
        self.0.div_euclid(MICROS)
    }

    pub fn plus_secs(&self, secs: i64) -> Timestamp {
        Timestamp(self.0 + secs * MICROS)
    }

    fn parts(&self) -> (i64, u32, u32, i64, i64, i64, i64) {
        let secs = self.secs();
        let micros = self.0.rem_euclid(MICROS);
        let (year, month, day) = civil_from_days(secs.div_euclid(DAY));
        let tod = secs.rem_euclid(DAY);
        (year, month, day, tod / 3600, tod % 3600 / 60, tod % 60, micros)
    }

    /// `2026-11-28T05:16:09.123456+00:00`. The numeric offset (rather than
    /// `Z`) keeps the value parseable by `datetime.fromisoformat` on the
    /// Python versions FINALES2 tenants run on.
    pub fn to_rfc3339(&self) -> String {
        let (y, mo, d, h, mi, s, us) = self.parts();
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{us:06}+00:00")
    }

    pub fn date_string(&self) -> String {
        let (y, mo, d, ..) = self.parts();
        format!("{y:04}-{mo:02}-{d:02}")
    }

    /// Parses an ISO 8601 / RFC 3339 date or date-time. A missing offset is
    /// read as UTC, and a space is accepted in place of `T`.
    pub fn parse(text: &str) -> Option<Timestamp> {
        let text = text.trim();
        let bytes = text.as_bytes();
        let digits = |range: std::ops::Range<usize>| -> Option<i64> {
            let part = text.get(range)?;
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            part.parse().ok()
        };
        if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let (year, month, day) = (digits(0..4)?, digits(5..7)? as u32, digits(8..10)? as u32);
        if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
            return None;
        }
        let mut secs = days_from_civil(year, month, day) * DAY;
        let mut micros = 0i64;
        if bytes.len() > 10 {
            if !matches!(bytes[10], b'T' | b't' | b' ') || bytes.len() < 16 || bytes[13] != b':' {
                return None;
            }
            let (hour, minute) = (digits(11..13)?, digits(14..16)?);
            let mut pos = 16;
            let mut second = 0;
            if bytes.get(pos) == Some(&b':') {
                second = digits(pos + 1..pos + 3)?;
                pos += 3;
                if bytes.get(pos) == Some(&b'.') || bytes.get(pos) == Some(&b',') {
                    let start = pos + 1;
                    let mut end = start;
                    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                        end += 1;
                    }
                    if end == start {
                        return None;
                    }
                    let frac = &text[start..end.min(start + 6)];
                    micros = frac.parse::<i64>().ok()? * 10i64.pow(6 - frac.len() as u32);
                    pos = end;
                }
            }
            if hour > 23 || minute > 59 || second > 60 {
                return None;
            }
            secs += hour * 3600 + minute * 60 + second;
            match &text[pos..] {
                "" | "Z" | "z" => {}
                zone => {
                    let sign = match zone.as_bytes()[0] {
                        b'+' => 1,
                        b'-' => -1,
                        _ => return None,
                    };
                    let rest = zone[1..].replace(':', "");
                    if !(rest.len() == 2 || rest.len() == 4) || !rest.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    let oh: i64 = rest[..2].parse().ok()?;
                    let om: i64 = if rest.len() == 4 { rest[2..].parse().ok()? } else { 0 };
                    secs -= sign * (oh * 3600 + om * 60);
                }
            }
        }
        Some(Timestamp(secs * MICROS + micros))
    }

    /// Adds a duration, applying its month part on the calendar (the 31st
    /// plus one month lands on the last day of the next month).
    pub fn plus(&self, duration: &Duration) -> Timestamp {
        let mut value = *self;
        if duration.months != 0 {
            let (year, month, day, ..) = value.parts();
            let total = year * 12 + (month as i64 - 1) + duration.months;
            let (ny, nm) = (total.div_euclid(12), total.rem_euclid(12) as u32 + 1);
            let nd = day.min(days_in_month(ny, nm));
            let time_of_day = value.0.rem_euclid(DAY * MICROS);
            value = Timestamp(days_from_civil(ny, nm, nd) * DAY * MICROS + time_of_day);
        }
        Timestamp(value.0 + duration.days * DAY * MICROS + duration.micros)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rfc3339())
    }
}

/// An ISO 8601 duration such as `PT30M` or `P1M2DT12H`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Duration {
    pub months: i64,
    pub days: i64,
    pub micros: i64,
}

impl Duration {
    pub fn parse(text: &str) -> Option<Duration> {
        let rest = text.trim().strip_prefix('P').or_else(|| text.trim().strip_prefix('p'))?;
        if rest.is_empty() {
            return None;
        }
        let (date_part, time_part) = match rest.split_once(['T', 't']) {
            Some((d, t)) if !t.is_empty() => (d, t),
            Some(_) => return None,
            None => (rest, ""),
        };
        let mut out = Duration::default();
        let mut number = String::new();
        let mut last_rank = 0;
        for c in date_part.chars() {
            if c.is_ascii_digit() {
                number.push(c);
                continue;
            }
            let n: i64 = number.parse().ok()?;
            number.clear();
            let rank = match c.to_ascii_uppercase() {
                'Y' => {
                    out.months += n * 12;
                    1
                }
                'M' => {
                    out.months += n;
                    2
                }
                'W' => {
                    out.days += n * 7;
                    3
                }
                'D' => {
                    out.days += n;
                    4
                }
                _ => return None,
            };
            if rank <= last_rank {
                return None;
            }
            last_rank = rank;
        }
        if !number.is_empty() {
            return None;
        }
        last_rank = 0;
        for c in time_part.chars() {
            if c.is_ascii_digit() || c == '.' {
                number.push(c);
                continue;
            }
            let rank = match c.to_ascii_uppercase() {
                'H' => {
                    out.micros += number.parse::<i64>().ok()? * 3600 * MICROS;
                    1
                }
                'M' => {
                    out.micros += number.parse::<i64>().ok()? * 60 * MICROS;
                    2
                }
                'S' => {
                    out.micros += (number.parse::<f64>().ok()? * MICROS as f64).round() as i64;
                    3
                }
                _ => return None,
            };
            number.clear();
            if rank <= last_rank {
                return None;
            }
            last_rank = rank;
        }
        if !number.is_empty() {
            return None;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_round_trip() {
        let t = Timestamp(1_795_756_569_123_456);
        let text = t.to_rfc3339();
        assert_eq!(text, "2026-11-27T05:16:09.123456+00:00");
        assert_eq!(Timestamp::parse(&text), Some(t));
        assert_eq!(Timestamp(0).to_rfc3339(), "1970-01-01T00:00:00.000000+00:00");
        assert_eq!(Timestamp(-1).to_rfc3339(), "1969-12-31T23:59:59.999999+00:00");
        assert_eq!(t.date_string(), "2026-11-27");
    }

    #[test]
    fn parses_common_variants() {
        let base = Timestamp::parse("2024-02-29T12:00:00Z").unwrap();
        assert_eq!(Timestamp::parse("2024-02-29T13:00:00+01:00"), Some(base));
        assert_eq!(Timestamp::parse("2024-02-29T07:30:00-0430"), Some(base));
        assert_eq!(Timestamp::parse("2024-02-29 12:00"), Some(base));
        assert_eq!(Timestamp::parse("2024-02-29T12:00:00.5Z"), Some(Timestamp(base.0 + 500_000)));
        assert_eq!(Timestamp::parse("2024-02-29").map(|t| t.secs()), Some(base.secs() - 12 * 3600));
        for bad in ["", "2024-13-01", "2023-02-29", "2024-02-29T25:00", "2024-02-29T12:00:00+1", "yesterday"] {
            assert_eq!(Timestamp::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn durations() {
        assert_eq!(Duration::parse("PT30S"), Some(Duration { months: 0, days: 0, micros: 30_000_000 }));
        assert_eq!(Duration::parse("P1Y2M3W4DT5H6M7.5S").unwrap().months, 14);
        assert_eq!(Duration::parse("P1Y2M3W4DT5H6M7.5S").unwrap().days, 25);
        assert_eq!(Duration::parse("PT1.5S").unwrap().micros, 1_500_000);
        for bad in ["", "P", "PT", "1D", "P1S", "PT1D", "P1D2Y", "P1.5D", "PT5"] {
            assert_eq!(Duration::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn calendar_aware_addition() {
        let jan31 = Timestamp::parse("2024-01-31T10:00:00Z").unwrap();
        let plus_month = jan31.plus(&Duration::parse("P1M").unwrap());
        assert_eq!(plus_month.to_rfc3339(), "2024-02-29T10:00:00.000000+00:00");
        let plus = jan31.plus(&Duration::parse("P1DT2H").unwrap());
        assert_eq!(plus.to_rfc3339(), "2024-02-01T12:00:00.000000+00:00");
    }
}
