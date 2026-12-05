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
        "JSON" | "JSONB" => normalize_numbers(v),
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

/// Sequelize stores a SQLite `DATETIME` as `YYYY-MM-DD HH:MM:SS.mmm +00:00`;
/// gqlize's `GQLTDate` serialises it as `Date#toISOString()`.
pub fn iso_date(stored: &str) -> Option<String> {
    let s = stored.trim();
    let (date, rest) = s.split_once([' ', 'T'])?;
    let time: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ':' || *c == '.')
        .collect();
    let (hms, frac) = time.split_once('.').unwrap_or((time.as_str(), "0"));
    let millis = format!("{frac:0<3}");
    Some(format!("{date}T{hms}.{}Z", &millis[..3]))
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
}
