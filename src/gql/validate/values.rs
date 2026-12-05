//! Literal checks: graphql-js `validateInputLiteral` in its static form (as
//! `ValuesOfCorrectTypeRule` runs it), the scalars' `coerceInputLiteral` /
//! `parseLiteral` messages, and `print` for value literals.

use std::cmp::Ordering;

use crate::gql::parser::{ObjectField, Value, ValueNode};
use crate::ir::{TypeDef, TypeRef};

use super::suggest::{did_you_mean, natural_compare, suggestion_list};
use super::types::{Sch, Ty};

const MAX_LINE_LENGTH: usize = 80;

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// graphql-js `print()` for a value literal (lines over 80 characters wrap).
pub fn print(v: &ValueNode) -> String {
    match &v.value {
        Value::Variable(n) => format!("${}", n.value),
        Value::Int(s) | Value::Float(s) => s.clone(),
        Value::String { value, block } => {
            if *block {
                crate::ir::print_block_string_pub(value)
            } else {
                crate::ir::print_string_pub(value)
            }
        }
        Value::Boolean(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Enum(e) => e.clone(),
        Value::List(items) => {
            let items: Vec<String> = items.iter().map(print).collect();
            let line = format!("[{}]", items.join(", "));
            if utf16_len(&line) > MAX_LINE_LENGTH {
                format!("[\n{}\n]", indent(&items.join("\n")))
            } else {
                line
            }
        }
        Value::Object(fields) => {
            let fields: Vec<String> = fields.iter().map(print_field).collect();
            let line = format!("{{ {} }}", fields.join(", "));
            if utf16_len(&line) > MAX_LINE_LENGTH {
                // block(): wrap('{\n', indent(join(fields, '\n')), '\n}')
                if fields.is_empty() {
                    String::new()
                } else {
                    format!("{{\n{}\n}}", indent(&fields.join("\n")))
                }
            } else {
                line
            }
        }
    }
}

fn print_field(f: &ObjectField) -> String {
    format!("{}: {}", f.name.value, print(&f.value))
}

fn indent(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else {
        format!("  {}", s.replace('\n', "\n  "))
    }
}

/// graphql-js `sortValueNode`: object fields in natural order, recursively.
pub fn sort_value(v: &ValueNode) -> ValueNode {
    let value = match &v.value {
        Value::Object(fields) => {
            let mut fields: Vec<ObjectField> = fields
                .iter()
                .map(|f| ObjectField {
                    name: f.name.clone(),
                    value: sort_value(&f.value),
                    pos: f.pos,
                })
                .collect();
            fields.sort_by(|a, b| natural_compare(&a.name.value, &b.name.value));
            Value::Object(fields)
        }
        Value::List(items) => Value::List(items.iter().map(sort_value).collect()),
        other => other.clone(),
    };
    ValueNode { value, pos: v.pos }
}

/// graphql-js `replaceVariables` with no variable values (validation): a
/// variable becomes `null`, an object field holding a variable is dropped.
fn replace_variables(v: &ValueNode) -> ValueNode {
    let value = match &v.value {
        Value::Variable(_) => Value::Null,
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter(|f| !matches!(f.value.value, Value::Variable(_)))
                .map(|f| ObjectField {
                    name: f.name.clone(),
                    value: replace_variables(&f.value),
                    pos: f.pos,
                })
                .collect(),
        ),
        Value::List(items) => Value::List(items.iter().map(replace_variables).collect()),
        other => other.clone(),
    };
    ValueNode { value, pos: v.pos }
}

/// An error found in a literal: its message and the offset of the node it
/// names (`None` for errors graphql-js reports without a node).
pub type LiteralError = (String, Option<usize>);

/// `validateInputLiteral(valueNode, type, onError)` without variables.
pub fn check_literal(sch: &Sch<'_>, v: &ValueNode, ty: &Ty<'_>, out: &mut Vec<LiteralError>) {
    if matches!(v.value, Value::Variable(_)) {
        return;
    }
    match ty {
        Ty::NonNull(inner) => {
            if matches!(v.value, Value::Null) {
                out.push((
                    format!("Expected value of non-null type \"{ty}\" not to be null."),
                    Some(v.pos),
                ));
                return;
            }
            check_literal(sch, v, inner, out);
        }
        _ if matches!(v.value, Value::Null) => {}
        Ty::List(item) => match &v.value {
            Value::List(items) => {
                for i in items {
                    check_literal(sch, i, item, out);
                }
            }
            _ => check_literal(sch, v, item, out),
        },
        Ty::Named(def) => {
            match def {
                TypeDef::Input {
                    name,
                    fields: defs,
                    one_of,
                    ..
                } => {
                    let Value::Object(fields) = &v.value else {
                        out.push((
                            format!(
                                "Expected value of type \"{name}\" to be an object, found: {}.",
                                print(v)
                            ),
                            Some(v.pos),
                        ));
                        return;
                    };
                    for def in defs {
                        // keyMap: the last field of a name wins
                        match fields.iter().rev().find(|f| f.name.value == def.name) {
                            None => {
                                if matches!(def.ty, TypeRef::NonNull(_)) && def.default.is_none() {
                                    out.push((
                                    format!(
                                        "Expected value of type \"{name}\" to include required field \"{}\", found: {}.",
                                        def.name,
                                        print(v)
                                    ),
                                    Some(v.pos),
                                ));
                                }
                            }
                            Some(f) => {
                                if let Some(t) = sch.type_from_ref(&def.ty) {
                                    check_literal(sch, &f.value, &t, out);
                                }
                            }
                        }
                    }
                    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
                    for f in fields {
                        if !names.contains(&f.name.value.as_str()) {
                            let suggestion =
                                did_you_mean(None, &suggestion_list(&f.name.value, &names));
                            let sep = if suggestion.is_empty() {
                                ", found".to_string()
                            } else {
                                format!(".{suggestion} Found")
                            };
                            out.push((
                            format!(
                                "Expected value of type \"{name}\" not to include unknown field \"{}\"{sep}: {}.",
                                f.name.value,
                                print(v)
                            ),
                            Some(f.pos),
                        ));
                        }
                    }
                    if *one_of {
                        let known: Vec<_> = fields
                            .iter()
                            .filter(|f| names.contains(&f.name.value.as_str()))
                            .collect();
                        if known.len() != 1 || matches!(known[0].value.value, Value::Null) {
                            out.push((format!("Within OneOf Input Object type \"{name}\", exactly one field must be specified, and the value for that field must be non-null."), Some(v.pos)));
                        }
                    }
                }
                TypeDef::Enum { name, values, .. } => {
                    let names: Vec<&str> = values.iter().map(|v| v.name.as_str()).collect();
                    let node = replace_variables(v);
                    let value_str = print(&node);
                    let suggest =
                        |s: &str| did_you_mean(Some("the enum value"), &suggestion_list(s, &names));
                    match &node.value {
                        Value::Enum(e) => {
                            if !names.contains(&e.as_str()) {
                                out.push((
                                format!("Value \"{value_str}\" does not exist in \"{name}\" enum.{}", suggest(&value_str)),
                                Some(v.pos),
                            ));
                            }
                        }
                        _ => out.push((
                            format!(
                                "Enum \"{name}\" cannot represent non-enum value: {value_str}.{}",
                                suggest(&value_str)
                            ),
                            Some(v.pos),
                        )),
                    }
                }
                TypeDef::Scalar { name, .. } => {
                    if let Some(e) = check_scalar(name, v) {
                        out.push(e);
                    }
                }
                _ => {}
            }
        }
    }
}

/// A leaf scalar's literal coercion error, as graphql-js and gqlize's
/// custom scalars report it.
fn check_scalar(name: &str, v: &ValueNode) -> Option<LiteralError> {
    let printed = || print(&replace_variables(v));
    let at = |m: String| Some((m, Some(v.pos)));
    match name {
        "Int" => match &v.value {
            Value::Int(s) => {
                let n = parse_int(s);
                if out_of_int_range(n) {
                    return at(format!("Int cannot represent non 32-bit signed integer value: {s}"));
                }
                None
            }
            _ => at(format!("Int cannot represent non-integer value: {}", printed())),
        },
        "Float" => match &v.value {
            Value::Int(_) | Value::Float(_) => None,
            _ => at(format!("Float cannot represent non numeric value: {}", printed())),
        },
        "String" => match &v.value {
            Value::String { .. } => None,
            _ => at(format!("String cannot represent a non string value: {}", printed())),
        },
        "Boolean" => match &v.value {
            Value::Boolean(_) => None,
            _ => at(format!("Boolean cannot represent a non boolean value: {}", printed())),
        },
        "ID" => match &v.value {
            Value::String { .. } | Value::Int(_) => None,
            _ => at(format!("ID cannot represent a non-string and non-integer value: {}", printed())),
        },
        // graphql-types' Upload: `parseLiteral() { throw new Error(...) }`
        "GQLTUpload" => at(format!(
            "Expected value of type \"GQLTUpload\", but encountered error \"Upload scalar literal unsupported\"; found: {}.",
            print(v)
        )),
        // graphql-types' JSON: Int and Float go through graphql-js's default
        // `parseLiteral` (no node on the error, so no location).
        "GQLTJson" => json_literal_error(v).map(|m| (m, None)),
        // graphql-types' BigInt and IP: a GraphQLError for a non-string (no
        // node, so no location), a thrown error wrapped otherwise
        "GQLTBigInt" | "IP" => {
            let r = if name == "IP" {
                crate::gql::scalars::ip_literal(v)
            } else {
                crate::gql::scalars::bigint_literal(v)
            };
            match r {
                Ok(_) => None,
                Err(crate::gql::scalars::Failure::Graphql(m)) => Some((m, None)),
                Err(crate::gql::scalars::Failure::Thrown(m)) => at(format!(
                    "Expected value of type \"{name}\", but encountered error \"{m}\"; found: {}.",
                    print(v)
                )),
            }
        }
        // GQLTDate's parseLiteral returns a Date for anything.
        _ => None,
    }
}

fn out_of_int_range(n: f64) -> bool {
    n > 2147483647.0 || n < -2147483648.0
}

/// JS `parseInt(s, 10)` of an Int token.
fn parse_int(s: &str) -> f64 {
    s.parse::<f64>().unwrap_or(f64::NAN)
}

fn json_literal_error(v: &ValueNode) -> Option<String> {
    match &v.value {
        Value::Int(s) => {
            let n = parse_int(s);
            if !n.is_finite() {
                return Some(format!(
                    "Int cannot represent non-integer value: {}",
                    js_number(n)
                ));
            }
            if out_of_int_range(n) {
                return Some(format!(
                    "Int cannot represent non 32-bit signed integer value: {}",
                    js_number(n)
                ));
            }
            None
        }
        Value::Float(s) => {
            let n = s.parse::<f64>().unwrap_or(f64::NAN);
            (!n.is_finite())
                .then(|| format!("Float cannot represent non numeric value: {}", js_number(n)))
        }
        Value::List(items) => items.iter().find_map(json_literal_error),
        Value::Object(fields) => fields.iter().find_map(|f| json_literal_error(&f.value)),
        _ => None,
    }
}

/// JS `String(number)`.
pub fn js_number(n: f64) -> String {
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
    if n == 0.0 {
        return "0".into();
    }
    let sign = if n < 0.0 { "-" } else { "" };
    // shortest round-trip digits and exponent: d.ddde±x
    let e = format!("{:e}", n.abs());
    let (mantissa, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exp: i32 = exp.parse().unwrap_or(0);
    let k = digits.len() as i32;
    let point = exp + 1; // JS's n: the decimal point sits after `point` digits
    let body = if k <= point && point <= 21 {
        format!("{digits}{}", "0".repeat((point - k) as usize))
    } else if 0 < point && point <= 21 {
        format!(
            "{}.{}",
            &digits[..point as usize],
            &digits[point as usize..]
        )
    } else if -6 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else {
        let e = point - 1;
        let e = if e >= 0 {
            format!("+{e}")
        } else {
            e.to_string()
        };
        if k == 1 {
            format!("{digits}e{e}")
        } else {
            format!("{}.{}e{e}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

/// Compare two printed values the way `sameArguments` does.
pub fn same_value(a: &ValueNode, b: &ValueNode) -> bool {
    print(&sort_value(a)).cmp(&print(&sort_value(b))) == Ordering::Equal
}
