//! Parsers for human-friendly sizes ("3GiB", "512MiB") and durations
//! ("15m", "60s", "1h", "0").

use std::time::Duration;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum UnitError {
    #[error("invalid size {0:?}: use e.g. 3GiB, 512MiB or 64G")]
    Size(String),
    #[error("invalid duration {0:?}: use e.g. 15m, 90s, 1h or 0")]
    Duration(String),
}

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;
const TIB: u64 = 1024 * GIB;

/// Parse a size into bytes. A bare number means MiB (the unit people use for
/// VM memory). Decimal and binary suffixes are both read as binary units.
pub fn parse_size(s: &str) -> Result<u64, UnitError> {
    let err = || UnitError::Size(s.to_string());
    let t = s.trim();
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    if num.is_empty() {
        return Err(err());
    }
    let n: f64 = num.parse().map_err(|_| err())?;
    let mult = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "m" | "mb" | "mib" => MIB,
        "k" | "kb" | "kib" => KIB,
        "g" | "gb" | "gib" => GIB,
        "t" | "tb" | "tib" => TIB,
        "b" => 1,
        _ => return Err(err()),
    };
    let bytes = n * mult as f64;
    if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
        return Err(err());
    }
    Ok(bytes.round() as u64)
}

/// Format bytes compactly: exact whole units when possible (`3GiB`,
/// `768MiB`), otherwise one decimal of the largest unit (`663.5MiB`).
pub fn format_size(bytes: u64) -> String {
    let units = [("TiB", TIB), ("GiB", GIB), ("MiB", MIB), ("KiB", KIB)];
    for (unit, m) in units {
        if bytes >= m {
            if bytes % m == 0 {
                return format!("{}{}", bytes / m, unit);
            }
            return format!("{:.1}{}", bytes as f64 / m as f64, unit);
        }
    }
    format!("{bytes}B")
}

/// Parse a duration. `0`, `off` and `never` mean "disabled" (zero).
pub fn parse_duration(s: &str) -> Result<Duration, UnitError> {
    let err = || UnitError::Duration(s.to_string());
    let t = s.trim().to_ascii_lowercase();
    if matches!(t.as_str(), "0" | "off" | "never" | "disabled") {
        return Ok(Duration::ZERO);
    }
    let mut total = Duration::ZERO;
    let mut rest = t.as_str();
    if rest.is_empty() {
        return Err(err());
    }
    while !rest.is_empty() {
        let split = rest.find(|c: char| !c.is_ascii_digit()).ok_or_else(err)?;
        let (num, tail) = rest.split_at(split);
        let n: u64 = num.parse().map_err(|_| err())?;
        let unit_len = tail
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(tail.len());
        let (unit, next) = tail.split_at(unit_len);
        let secs = match unit {
            "ms" => {
                total = total
                    .checked_add(Duration::from_millis(n))
                    .ok_or_else(err)?;
                rest = next;
                continue;
            }
            "s" | "sec" | "secs" => n,
            "m" | "min" | "mins" => n.checked_mul(60).ok_or_else(err)?,
            "h" | "hr" | "hrs" => n.checked_mul(3600).ok_or_else(err)?,
            "d" => n.checked_mul(86400).ok_or_else(err)?,
            _ => return Err(err()),
        };
        total = total
            .checked_add(Duration::from_secs(secs))
            .ok_or_else(err)?;
        rest = next;
    }
    Ok(total)
}

/// Format a duration compactly (`15m`, `90s`, `1h30m`, `0`).
pub fn format_duration(d: Duration) -> String {
    let mut s = d.as_secs();
    if s == 0 {
        return if d.is_zero() {
            "0".into()
        } else {
            format!("{}ms", d.as_millis())
        };
    }
    let mut out = String::new();
    for (unit, n) in [("d", 86400), ("h", 3600), ("m", 60), ("s", 1)] {
        if s >= n {
            out.push_str(&format!("{}{}", s / n, unit));
            s %= n;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("3GiB").unwrap(), 3 * GIB);
        assert_eq!(parse_size("3g").unwrap(), 3 * GIB);
        assert_eq!(parse_size("512").unwrap(), 512 * MIB);
        assert_eq!(parse_size("1.5GiB").unwrap(), 1536 * MIB);
        assert_eq!(parse_size(" 64 GiB ").unwrap(), 64 * GIB);
        assert!(parse_size("GiB").is_err());
        assert!(parse_size("3 parsecs").is_err());
        assert!(parse_size("-1G").is_err());
        assert_eq!(format_size(3 * GIB), "3GiB");
        assert_eq!(format_size(768 * MIB), "768MiB");
        assert_eq!(format_size(679_400 * KIB), "663.5MiB");
        assert_eq!(format_size(512), "512B");
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("15m").unwrap(), Duration::from_secs(900));
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::from_secs(5400));
        assert_eq!(parse_duration("90s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
        assert_eq!(parse_duration("off").unwrap(), Duration::ZERO);
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        assert!(parse_duration("15").is_err());
        assert!(parse_duration("m").is_err());
        assert!(parse_duration("").is_err());
        assert!(
            parse_duration("18446744073709551615s1s").is_err(),
            "overflow is an error, not a panic"
        );
        assert_eq!(format_duration(Duration::from_secs(5400)), "1h30m");
        assert_eq!(format_duration(Duration::ZERO), "0");
    }
}
