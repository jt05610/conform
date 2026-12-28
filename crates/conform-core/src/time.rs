//! Timestamps and durations as the checker counts them: whole milliseconds (`Timestamp` since the Unix epoch,
//! `Duration` as a length).

const NS_PER_MS: i128 = 1_000_000;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub fn parse_timestamp(s: &str) -> Option<i128> {
    let b = s.as_bytes();
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    let sep = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(sep(4, b'-') && sep(7, b'-') && sep(10, b'T') && sep(13, b':') && sep(16, b':')) {
        return None;
    }
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let month_days = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if !(1..=12).contains(&mo) || !(1..=month_days[mo as usize - 1]).contains(&d) {
        return None;
    }
    if h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    let mut i = 19;
    let mut nanos = 0i64;
    if sep(i, b'.') {
        let digits = s[i + 1..].bytes().take_while(u8::is_ascii_digit).count();
        if !(1..=9).contains(&digits) {
            return None;
        }
        nanos = format!("{:0<9}", &s[i + 1..i + 1 + digits]).parse().ok()?;
        i += 1 + digits;
    }
    let offset = match b.get(i)? {
        b'Z' if i + 1 == b.len() => 0,
        b'+' | b'-' if i + 6 == b.len() && sep(i + 3, b':') => {
            let (oh, om) = (num(i + 1..i + 3)?, num(i + 4..i + 6)?);
            if oh > 23 || om > 59 {
                return None;
            }
            (oh * 60 + om) * if b[i] == b'-' { -1 } else { 1 }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - offset * 60;
    Some(i128::from(secs) * 1_000_000_000 + i128::from(nanos))
}

pub fn format_timestamp(ms: i64) -> String {
    let (secs, frac) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    let fraction = if frac == 0 {
        String::new()
    } else {
        format!(".{frac:03}")
    };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}{fraction}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

pub fn parse_duration(s: &str) -> Option<i128> {
    let (neg, mut rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let mut total = 0i128;
    while !rest.is_empty() {
        let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let (num, tail) = rest.split_at(end);
        let (unit, per_unit) = [
            ("ms", 1_000_000i128),
            ("h", 3_600_000_000_000),
            ("m", 60_000_000_000),
            ("s", 1_000_000_000),
        ]
        .into_iter()
        .find(|(u, _)| tail.starts_with(u))?;
        let (int, frac) = num.split_once('.').unwrap_or((num, ""));
        if (int.is_empty() && frac.is_empty()) || frac.len() > 9 {
            return None;
        }
        let whole: i128 = if int.is_empty() { 0 } else { int.parse().ok()? };
        let part: i128 = if frac.is_empty() {
            0
        } else {
            format!("{frac:0<9}").parse().ok()?
        };
        total = total
            .checked_add(whole.checked_mul(per_unit)?)?
            .checked_add(part * per_unit / 1_000_000_000)?;
        rest = &tail[unit.len()..];
    }
    Some(if neg { -total } else { total })
}

pub fn format_duration(ms: i64) -> String {
    let (secs, frac) = (ms.unsigned_abs() / 1000, ms.unsigned_abs() % 1000);
    let sign = if ms < 0 { "-" } else { "" };
    if frac == 0 {
        format!("{sign}{secs}s")
    } else {
        format!("{sign}{secs}.{frac:03}s")
    }
}

pub fn exact_ms(ns: i128) -> Option<i128> {
    (ns % NS_PER_MS == 0).then_some(ns / NS_PER_MS)
}

pub fn floor_ms(ns: i128) -> i128 {
    ns.div_euclid(NS_PER_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        let t = parse_timestamp("2026-01-02T03:04:05.250Z").unwrap();
        assert_eq!(exact_ms(t), Some(1_767_323_045_250));
        assert_eq!(
            format_timestamp(1_767_323_045_250),
            "2026-01-02T03:04:05.250Z"
        );
        assert_eq!(format_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_timestamp(-1), "1969-12-31T23:59:59.999Z");
        assert_eq!(
            parse_timestamp("2026-01-02T05:04:05+02:00"),
            parse_timestamp("2026-01-02T03:04:05Z")
        );
        assert_eq!(
            exact_ms(parse_timestamp("2026-01-02T03:04:05.0005Z").unwrap()),
            None
        );
        assert!(parse_timestamp("2026-02-30T00:00:00Z").is_none());
        assert!(parse_timestamp("2026-01-02 03:04:05Z").is_none());
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("24h"), Some(86_400_000_000_000));
        assert_eq!(parse_duration("1h30m"), Some(5_400_000_000_000));
        assert_eq!(parse_duration("-1.5s"), Some(-1_500_000_000));
        assert_eq!(parse_duration("250ms"), Some(250_000_000));
        assert!(parse_duration("1d").is_none());
        assert!(parse_duration("").is_some_and(|n| n == 0));
        assert_eq!(format_duration(-1500), "-1.500s");
        assert_eq!(format_duration(3_600_000), "3600s");
    }
}
