//! gqlize's own scalars that check their values (graphql-types `bigint.ts`,
//! `ip.ts`): what their `parseValue`, `parseLiteral` and `serialize` accept,
//! and the messages they fail with.

use serde_json::Value;

use crate::gql::parser::{Value as Ast, ValueNode};

/// graphql-js `Kind` of a literal (`IntValue`, ...).
pub fn kind_name(v: &ValueNode) -> &'static str {
    match &v.value {
        Ast::Variable(_) => "Variable",
        Ast::Int(_) => "IntValue",
        Ast::Float(_) => "FloatValue",
        Ast::String { .. } => "StringValue",
        Ast::Boolean(_) => "BooleanValue",
        Ast::Null => "NullValue",
        Ast::Enum(_) => "EnumValue",
        Ast::List(_) => "ListValue",
        Ast::Object(_) => "ObjectValue",
    }
}

/// A scalar's failure: a GraphQLError (its message is the whole message) or
/// another error (graphql-js wraps it: `Expected value of type ..., but
/// encountered error "..."`).
pub enum Failure {
    Graphql(String),
    Thrown(String),
}

/// JS `BigInt(value)` of a string: decimal digits with an optional sign,
/// surrounding whitespace ignored (`""` is 0).
fn bigint_of_str(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        return Some("0".into());
    }
    let (sign, digits) = match t.strip_prefix('-') {
        Some(d) => ("-", d),
        None => ("", t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let trimmed = digits.trim_start_matches('0');
    let body = if trimmed.is_empty() { "0" } else { trimmed };
    Some(if body == "0" {
        "0".into()
    } else {
        format!("{sign}{body}")
    })
}

/// `GQLTBigInt.parseValue` (a variable): the integer as a decimal string.
pub fn bigint_value(v: &Value) -> Result<Value, Failure> {
    match v {
        Value::String(s) => bigint_of_str(s)
            .map(Value::String)
            .ok_or_else(|| Failure::Thrown(format!("Cannot convert {s} to a BigInt"))),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.is_finite() => {
                Ok(Value::String(crate::values::js_number_string(f)))
            }
            Some(f) => Err(Failure::Thrown(format!(
                "The number {} cannot be converted to a BigInt because it is not an integer",
                crate::values::js_number_string(f)
            ))),
            None => Err(Failure::Thrown("Cannot convert to a BigInt".into())),
        },
        Value::Bool(b) => Ok(Value::String(if *b { "1" } else { "0" }.into())),
        _ => Err(Failure::Thrown(format!(
            "Cannot convert {} to a BigInt",
            crate::gql::coerce::inspect(v)
        ))),
    }
}

/// `GQLTBigInt.parseLiteral`.
pub fn bigint_literal(node: &ValueNode) -> Result<Value, Failure> {
    match &node.value {
        Ast::String { value, .. } => bigint_of_str(value)
            .map(Value::String)
            .ok_or_else(|| Failure::Thrown(format!("Cannot convert {value} to a BigInt"))),
        _ => Err(Failure::Graphql(format!(
            "Can only validate strings as big integers but got a: {}",
            kind_name(node)
        ))),
    }
}

/// `GQLTBigInt.serialize`.
pub fn bigint_output(v: &Value) -> Result<Value, String> {
    match v {
        Value::String(s) => Ok(Value::String(s.clone())),
        Value::Number(n) => Ok(Value::String(
            n.as_f64()
                .map(crate::values::js_number_string)
                .unwrap_or_else(|| n.to_string()),
        )),
        Value::Bool(b) => Ok(Value::String(b.to_string())),
        _ => Err("BigInt cannot represent value: object".into()),
    }
}

/// One IPv4 octet as graphql-types' regex takes it: up to three digits
/// (leading zeros allowed), at most 255.
fn octet(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 3
        && s.chars().all(|c| c.is_ascii_digit())
        && s.parse::<u16>().is_ok_and(|n| n <= 255)
}

fn ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| octet(p))
}

/// A prefix length: no leading zeros (`[0-9]|[1-2][0-9]|3[0-2]` and the
/// IPv6 form's `0?0?[0-9]|0?[1-9][0-9]|1[01][0-9]|12[0-8]`).
fn prefix_ok(p: &str, v6: bool) -> bool {
    if p.is_empty() || p.len() > 3 || !p.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let n: u16 = p.parse().unwrap_or(999);
    if v6 {
        n <= 128
    } else {
        (p.len() == 1 || !p.starts_with('0')) && n <= 32
    }
}

fn ipv6(s: &str) -> bool {
    // the embedded IPv4 tail may have leading zeros, which std rejects
    let normalised = match s.rfind(':') {
        Some(i) if s[i + 1..].contains('.') => {
            let tail = &s[i + 1..];
            if !ipv4(tail) {
                return false;
            }
            let octets: Vec<String> = tail
                .split('.')
                .map(|o| o.parse::<u16>().unwrap_or(0).to_string())
                .collect();
            format!("{}{}", &s[..=i], octets.join("."))
        }
        _ => s.to_string(),
    };
    normalised.parse::<std::net::Ipv6Addr>().is_ok()
}

/// graphql-types `IP`'s `validate`: an IPv4 or IPv6 address, with an
/// optional prefix length.
pub fn ip_valid(s: &str) -> bool {
    let (addr, prefix) = match s.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (s, None),
    };
    if ipv4(addr) {
        return prefix.is_none_or(|p| prefix_ok(p, false));
    }
    if ipv6(addr) {
        return prefix.is_none_or(|p| prefix_ok(p, true));
    }
    false
}

/// `IP.parseValue` / `serialize`.
pub fn ip_value(v: &Value) -> Result<Value, Failure> {
    match v {
        Value::String(s) if ip_valid(s) => Ok(v.clone()),
        Value::String(s) => Err(Failure::Thrown(format!(
            "Value is not a valid IP address: {s}"
        ))),
        other => Err(Failure::Thrown(format!(
            "Value is not string: got typeof {}",
            match other {
                Value::Number(_) => "number",
                Value::Bool(_) => "boolean",
                _ => "object",
            }
        ))),
    }
}

/// `IP.parseLiteral`.
pub fn ip_literal(node: &ValueNode) -> Result<Value, Failure> {
    match &node.value {
        Ast::String { value, .. } => ip_value(&Value::String(value.clone())),
        _ => Err(Failure::Graphql(format!(
            "Can only validate strings as IP addresses but got a: {}",
            kind_name(node)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ips_like_graphql_types() {
        for ok in [
            "127.0.0.1",
            "010.000.001.255",
            "10.0.0.0/8",
            "::1",
            "fe80::1/64",
            "::ffff:001.002.003.004",
            "2001:db8::",
        ] {
            assert!(ip_valid(ok), "{ok}");
        }
        for bad in [
            "256.0.0.1",
            "1.2.3",
            "10.0.0.0/33",
            "10.0.0.0/08",
            "fe80::1/129",
            "nope",
            "",
        ] {
            assert!(!ip_valid(bad), "{bad}");
        }
    }

    #[test]
    fn bigints_like_js() {
        assert_eq!(bigint_of_str(" 0042 ").as_deref(), Some("42"));
        assert_eq!(bigint_of_str("-0").as_deref(), Some("0"));
        assert_eq!(bigint_of_str("").as_deref(), Some("0"));
        assert_eq!(bigint_of_str("1.5"), None);
    }
}
