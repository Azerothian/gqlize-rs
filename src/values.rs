//! Column values on the wire: what gqlize's scalars make of what Sequelize
//! read, following JavaScript's number and string rules.

use serde_json::{Number, Value};

use ormize::definition::DataType;

/// JavaScript's `String(n)` for a finite number.
pub fn js_number_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if n == n.trunc() && n.abs() < 1e21 {
        return format!("{}", n as i128);
    }
    // JS switches to exponent form below 1e-6 and from 1e21 (`1e-7`, `1e+21`);
    // Rust's `{:e}` writes the same digits without the `+`
    if n != 0.0 && (n.abs() < 1e-6 || n.abs() >= 1e21) {
        let e = format!("{n:e}");
        return if e.contains("e-") {
            e
        } else {
            e.replace('e', "e+")
        };
    }
    format!("{n}")
}

/// A JSON number the way `JSON.stringify` writes it: integral values without
/// a fraction.
pub fn js_number(n: f64) -> Value {
    if n == n.trunc() && n.abs() < 9.007_199_254_740_992e15 {
        Value::Number(Number::from(n as i64))
    } else {
        Number::from_f64(n)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

/// Normalise numbers in a JSON value as `JSON.stringify` would print them.
pub fn normalize_numbers(v: Value) -> Value {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => js_number(f),
            _ => Value::Number(n),
        },
        Value::Array(a) => Value::Array(a.into_iter().map(normalize_numbers).collect()),
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| (k, normalize_numbers(v)))
                .collect(),
        ),
        other => other,
    }
}

/// The output value of a column of type `t` holding `v`.
pub fn serialize(t: &DataType, v: Value) -> Value {
    if v.is_null() {
        return v;
    }
    match t.name.as_str() {
        // `String` fields over numeric storage: GraphQLString's `String(n)`
        "DECIMAL" | "BIGINT" => match v {
            Value::Number(n) => Value::String(js_number_string(n.as_f64().unwrap_or(0.0))),
            other => other,
        },
        "FLOAT" | "REAL" | "DOUBLE" => match v {
            Value::Number(n) => js_number(n.as_f64().unwrap_or(0.0)),
            Value::String(s) => s.parse::<f64>().map(js_number).unwrap_or(Value::String(s)),
            other => other,
        },
        "BOOLEAN" => match v {
            Value::Number(n) => Value::Bool(n.as_i64() != Some(0)),
            other => other,
        },
        "DATE" => match v {
            Value::String(s) => Value::String(crate::values::iso_date(&s).unwrap_or(s)),
            other => other,
        },
        // GEOMETRY: the GeoJSON ormize reads (PostGIS, `ST_AsGeoJSON`)
        "JSON" | "JSONB" | "GEOMETRY" => normalize_numbers(v),
        _ => match v {
            // `String` fields over numbers (STRING columns holding numeric text)
            Value::Number(n) if is_string_type(t) => {
                Value::String(js_number_string(n.as_f64().unwrap_or(0.0)))
            }
            other => other,
        },
    }
}

fn is_string_type(t: &DataType) -> bool {
    matches!(
        t.name.as_str(),
        "STRING"
            | "CHAR"
            | "TEXT"
            | "CITEXT"
            | "UUID"
            | "DATEONLY"
            | "TIME"
            | "MACADDR"
            | "CIDR"
            | "INET"
    )
}

/// A stored date and time as gqlize's `GQLTDate` serialises it,
/// `Date#toISOString()`: `YYYY-MM-DDTHH:MM:SS.mmmZ`, in UTC. Sequelize stores a
/// SQLite `DATETIME` as `YYYY-MM-DD HH:MM:SS.mmm +00:00`; a stored UTC offset
/// (`+10:00`, `-0530`, `+10`, `Z`; none means UTC) is applied, so a value
/// written by another client in local time comes out as the same instant.
/// Fractional seconds are cut to milliseconds. `None` when it does not read as
/// a date and time.
pub fn iso_date(stored: &str) -> Option<String> {
    let s = stored.trim();
    let (date, rest) = s.split_once([' ', 'T'])?;
    let time: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ':' || *c == '.')
        .collect();
    let zone = rest[time.len()..].trim();
    let (hms, frac) = time.split_once('.').unwrap_or((time.as_str(), "0"));
    let millis: i64 = format!("{frac:0<3}")[..3].parse().ok()?;
    let mut ymd = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, mo, d) = (ymd.next()??, ymd.next()??, ymd.next()??);
    let mut t = hms.split(':').map(|p| p.parse::<i64>().ok());
    let (h, mi, sec) = (
        t.next()??,
        t.next().unwrap_or(Some(0))?,
        t.next().unwrap_or(Some(0))?,
    );
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 24 || mi > 59 || sec > 60 {
        return None;
    }
    let offset = utc_offset_minutes(zone)?;
    let ms =
        ((days_from_civil(y, mo, d) * 24 + h) * 60 + mi - offset) * 60_000 + sec * 1000 + millis;
    let days = ms.div_euclid(86_400_000);
    let of_day = ms.rem_euclid(86_400_000);
    let (y, mo, d) = civil_from_days(days);
    Some(format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1000 % 60,
        of_day % 1000
    ))
}

/// A UTC offset in minutes: empty or `Z` is 0; `+HH:MM`, `+HHMM`, `+HH`.
fn utc_offset_minutes(zone: &str) -> Option<i64> {
    if zone.is_empty() || zone.eq_ignore_ascii_case("z") || zone.eq_ignore_ascii_case("utc") {
        return Some(0);
    }
    let (sign, digits) = match zone.split_at(1) {
        ("+", r) => (1, r),
        ("-", r) => (-1, r),
        _ => return None,
    };
    let digits: String = digits.chars().filter(|c| *c != ':').collect();
    if digits.is_empty() || digits.len() > 4 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (h, m) = match digits.len() {
        1 | 2 => (digits.parse::<i64>().ok()?, 0),
        3 => (
            digits[..1].parse::<i64>().ok()?,
            digits[1..].parse::<i64>().ok()?,
        ),
        _ => (
            digits[..2].parse::<i64>().ok()?,
            digits[2..].parse::<i64>().ok()?,
        ),
    };
    Some(sign * (h * 60 + m))
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The inverse of [`days_from_civil`].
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_number_strings() {
        assert_eq!(js_number_string(0.0), "0");
        assert_eq!(js_number_string(1.5), "1.5");
        assert_eq!(js_number_string(10.25), "10.25");
        assert_eq!(js_number(2.0), Value::from(2));
        assert_eq!(
            iso_date("2026-12-05 01:02:03.004 +00:00").as_deref(),
            Some("2026-12-05T01:02:03.004Z")
        );
    }

    #[test]
    fn iso_dates_apply_the_stored_offset() {
        let iso = |s: &str| iso_date(s);
        // no offset, `Z`: UTC
        assert_eq!(
            iso("2026-12-05 01:02:03").as_deref(),
            Some("2026-12-05T01:02:03.000Z")
        );
        assert_eq!(
            iso("2026-12-05T01:02:03.5Z").as_deref(),
            Some("2026-12-05T01:02:03.500Z")
        );
        // microseconds are cut to milliseconds
        assert_eq!(
            iso("2026-12-05 01:02:03.004567+00").as_deref(),
            Some("2026-12-05T01:02:03.004Z")
        );
        // east of UTC: back across midnight, a month and a year
        assert_eq!(
            iso("2026-01-01 05:30:00.000 +10:00").as_deref(),
            Some("2025-12-31T19:30:00.000Z")
        );
        assert_eq!(
            iso("2026-03-01 00:15:00+0030").as_deref(),
            Some("2026-02-28T23:45:00.000Z")
        );
        // west of UTC: forward, through a leap day
        assert_eq!(
            iso("2024-02-28 20:00:00.250 -05:30").as_deref(),
            Some("2024-02-29T01:30:00.250Z")
        );
        assert_eq!(
            iso("2026-12-31T23:00:00-02").as_deref(),
            Some("2027-01-01T01:00:00.000Z")
        );
        // not a date and time
        assert_eq!(iso("2026-12-05"), None);
        assert_eq!(iso("yesterday at noon"), None);
        assert_eq!(iso("2026-12-05 01:02:03 PST"), None);
    }
}
