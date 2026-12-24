mod context;
pub mod ingest;
mod lexicon;
pub mod notes;
pub mod search;
pub mod store;
mod svd;
pub mod vault;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(crate) fn utf8_prefix(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn parse_u32(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> Option<i64> {
    if !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe as i64 - 719_468)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn parse_iso_date_days(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y = i64::from(parse_u32(&s[0..4])?);
    let m = parse_u32(&s[5..7])?;
    let d = parse_u32(&s[8..10])?;
    days_from_civil(y, m, d)
}

pub(crate) fn is_iso_date(s: &str) -> bool {
    parse_iso_date_days(s).is_some()
}

pub(crate) fn format_utc_date(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

pub(crate) fn parse_timestamp(s: &str) -> Result<i64> {
    if let Some(days) = parse_iso_date_days(s) {
        return Ok(days * 86_400);
    }
    // RFC 3339: YYYY-MM-DD[T|t| ]HH:MM:SS(.frac)?(Z|z|[+-]HH:MM)
    let parse_rfc3339 = || -> Option<i64> {
        let b = s.as_bytes();
        if b.len() < 20 || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
            return None;
        }
        let days = parse_iso_date_days(&s[0..10])?;
        let hh = parse_u32(&s[11..13])?;
        let mm = parse_u32(&s[14..16])?;
        let ss = parse_u32(&s[17..19])?;
        if hh > 23 || mm > 59 || ss > 60 {
            return None;
        }
        let mut rest = &s[19..];
        if let Some(after_dot) = rest.strip_prefix('.') {
            let digits = after_dot
                .bytes()
                .take_while(|c| c.is_ascii_digit())
                .count();
            if digits == 0 {
                return None;
            }
            rest = &after_dot[digits..];
        }
        let offset = match rest {
            "Z" | "z" => 0i64,
            _ => {
                let rb = rest.as_bytes();
                if rb.len() != 6 || !matches!(rb[0], b'+' | b'-') || rb[3] != b':' {
                    return None;
                }
                let oh = parse_u32(&rest[1..3])?;
                let om = parse_u32(&rest[4..6])?;
                if oh > 23 || om > 59 {
                    return None;
                }
                let mag = i64::from(oh) * 3600 + i64::from(om) * 60;
                if rb[0] == b'-' { -mag } else { mag }
            }
        };
        let sec = i64::from(hh) * 3600 + i64::from(mm) * 60 + i64::from(ss.min(59));
        days.checked_mul(86_400)?
            .checked_add(sec)?
            .checked_sub(offset)
    };
    parse_rfc3339().ok_or_else(|| format!("invalid timestamp: {s}").into())
}

pub(crate) fn sync_dir(dir: &std::path::Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_date_and_rfc3339_roundtrip() {
        assert_eq!(parse_timestamp("1970-01-01").unwrap(), 0);
        assert_eq!(format_utc_date(0), "1970-01-01");
        assert_eq!(parse_timestamp("2021-05-01").unwrap(), 1_619_827_200);
        assert_eq!(format_utc_date(1_619_827_200), "2021-05-01");
        assert_eq!(
            parse_timestamp("2024-03-02T08:00:00+03:00").unwrap(),
            parse_timestamp("2024-03-02T05:00:00Z").unwrap()
        );
        assert_eq!(
            format_utc_date(parse_timestamp("2024-02-29T23:59:59Z").unwrap()),
            "2024-02-29"
        );
        assert!(parse_timestamp("2023-02-29").is_err());
        assert!(parse_timestamp("2024-03-02T25:00:00Z").is_err());
    }
}
