//! graphql-js 17 input coercion: variable values (`getVariableValues`),
//! argument values (`getArgumentValues`), literals (`coerceInputLiteral`) and
//! the error messages of `validateInputValue` / `validateInputLiteral`, plus
//! the built-in scalars' and enums' input and output coercion.
//!
//! Coerced values are JSON. `None` plays JavaScript's `undefined`.

use serde_json::{Map, Value};

use crate::gql::parser::{Argument, OperationDefinition, TypeNode, Value as Ast, ValueNode};
use crate::gql::validate::{did_you_mean, suggestion_list};
use crate::gql::{print_value, GqlError};
use crate::ir::{InputValue, TypeDef, TypeRef};
use crate::schema::Schema;
use crate::values::js_number_string;

const MAX_INT: f64 = 2147483647.0;
const MIN_INT: f64 = -2147483648.0;

/// A segment of an input path (`printPathArray`).
#[derive(Debug, Clone)]
enum Key {
    Field(String),
    Index(usize),
}

fn print_path(path: &[Key]) -> String {
    if path.is_empty() {
        return String::new();
    }
    let mut s = String::from(" at ");
    for k in path {
        match k {
            Key::Field(f) => {
                s.push('.');
                s.push_str(f);
            }
            Key::Index(i) => s.push_str(&format!("[{i}]")),
        }
    }
    s
}

fn with(path: &[Key], k: Key) -> Vec<Key> {
    let mut p = path.to_vec();
    p.push(k);
    p
}

/// graphql-js `inspect` of a JSON value.
pub fn inspect(v: &Value) -> String {
    fn go(v: &Value, depth: usize) -> String {
        match v {
            Value::Null => "null".into(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n
                .as_f64()
                .map(js_number_string)
                .unwrap_or_else(|| n.to_string()),
            Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
            Value::Array(a) => {
                if a.is_empty() {
                    return "[]".into();
                }
                if depth > 2 {
                    return "[Array]".into();
                }
                let len = a.len().min(10);
                let mut items: Vec<String> = a[..len].iter().map(|x| go(x, depth + 1)).collect();
                match a.len() - len {
                    0 => {}
                    1 => items.push("... 1 more item".into()),
                    n => items.push(format!("... {n} more items")),
                }
                format!("[{}]", items.join(", "))
            }
            Value::Object(o) => {
                if o.is_empty() {
                    return "{}".into();
                }
                if depth > 2 {
                    return "[Object]".into();
                }
                let props: Vec<String> = o
                    .iter()
                    .map(|(k, x)| format!("{k}: {}", go(x, depth + 1)))
                    .collect();
                format!("{{ {} }}", props.join(", "))
            }
        }
    }
    go(v, 1)
}

/// A variable definition's type as a type reference.
pub fn type_of_node(t: &TypeNode) -> TypeRef {
    match t {
        TypeNode::Named(n) => TypeRef::named(n.value.clone()),
        TypeNode::List(t, _) => type_of_node(t).list(),
        TypeNode::NonNull(t, _) => type_of_node(t).non_null(),
    }
}

pub fn is_input_type(schema: &Schema, t: &TypeRef) -> bool {
    matches!(
        schema.types.get(t.named_type()),
        Some(TypeDef::Scalar { .. } | TypeDef::Enum { .. } | TypeDef::Input { .. })
    )
}

/// A parsed default value literal.
fn default_literal(iv: &InputValue) -> Option<ValueNode> {
    iv.default
        .as_deref()
        .and_then(|d| crate::gql::parser::parse_value(d).ok())
}

fn is_required(iv: &InputValue) -> bool {
    matches!(iv.ty, TypeRef::NonNull(_)) && iv.default.is_none()
}

/// `coerceDefaultValue`.
fn coerce_default(schema: &Schema, iv: &InputValue) -> Option<Value> {
    let lit = default_literal(iv)?;
    coerce_literal(schema, &lit, &iv.ty, None)
}

// ----- leaf types ------------------------------------------------------------

fn as_number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

fn int_from_number(n: f64, v: &Value) -> Result<Value, String> {
    if n.fract() != 0.0 || !n.is_finite() {
        return Err(format!(
            "Int cannot represent non-integer value: {}",
            inspect(v)
        ));
    }
    if !(MIN_INT..=MAX_INT).contains(&n) {
        return Err(format!(
            "Int cannot represent non 32-bit signed integer value: {}",
            inspect(v)
        ));
    }
    Ok(Value::from(n as i64))
}

fn float_value(n: f64) -> Value {
    crate::values::js_number(n)
}

/// A leaf type's `coerceInputValue` (from a JSON variable value).
fn leaf_input_value(schema: &Schema, name: &str, v: &Value) -> Result<Value, String> {
    match name {
        "Int" => match as_number(v) {
            Some(n) => int_from_number(n, v),
            None => Err(format!(
                "Int cannot represent non-integer value: {}",
                inspect(v)
            )),
        },
        "Float" => match as_number(v) {
            Some(n) if n.is_finite() => Ok(float_value(n)),
            _ => Err(format!(
                "Float cannot represent non numeric value: {}",
                inspect(v)
            )),
        },
        "String" => match v {
            Value::String(_) => Ok(v.clone()),
            _ => Err(format!(
                "String cannot represent a non string value: {}",
                inspect(v)
            )),
        },
        "Boolean" => match v {
            Value::Bool(_) => Ok(v.clone()),
            _ => Err(format!(
                "Boolean cannot represent a non boolean value: {}",
                inspect(v)
            )),
        },
        "ID" => match v {
            Value::String(_) => Ok(v.clone()),
            Value::Number(n) => match n.as_f64() {
                Some(f) if f.fract() == 0.0 => Ok(Value::String(js_number_string(f))),
                _ => Err(format!("ID cannot represent value: {}", inspect(v))),
            },
            _ => Err(format!("ID cannot represent value: {}", inspect(v))),
        },
        _ => match schema.types.get(name) {
            Some(TypeDef::Enum { values, .. }) => {
                let names: Vec<&str> = values.iter().map(|e| e.name.as_str()).collect();
                match v {
                    Value::String(s) if names.contains(&s.as_str()) => Ok(v.clone()),
                    Value::String(s) => Err(format!(
                        "Value \"{s}\" does not exist in \"{name}\" enum.{}",
                        did_you_mean(Some("the enum value"), &suggestion_list(s, &names))
                    )),
                    other => {
                        let s = inspect(other);
                        Err(format!(
                            "Enum \"{name}\" cannot represent non-string value: {s}.{}",
                            did_you_mean(Some("the enum value"), &suggestion_list(&s, &names))
                        ))
                    }
                }
            }
            _ => match name {
                "GQLTBigInt" | "IP" => {
                    let r = if name == "IP" {
                        crate::gql::scalars::ip_value(v)
                    } else {
                        crate::gql::scalars::bigint_value(v)
                    };
                    r.map_err(|f| match f {
                        crate::gql::scalars::Failure::Graphql(m) => m,
                        crate::gql::scalars::Failure::Thrown(m) => format!(
                            "Expected value of type \"{name}\", but encountered error \"{m}\"; found: {}.",
                            inspect(v)
                        ),
                    })
                }
                _ => Ok(custom_scalar_value(name, v)),
            },
        },
    }
}

/// gqlize's custom scalars' `parseValue`.
fn custom_scalar_value(name: &str, v: &Value) -> Value {
    match (name, v) {
        ("GQLTJson", Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        _ => v.clone(),
    }
}

/// A leaf type's `coerceInputLiteral` / `parseLiteral`, variables replaced.
fn leaf_literal(
    schema: &Schema,
    name: &str,
    node: &ValueNode,
    vars: Option<&Map<String, Value>>,
) -> Result<Value, String> {
    match name {
        "Int" => match &node.value {
            Ast::Int(s) => {
                let n: f64 = s.parse().unwrap_or(f64::NAN);
                if !(MIN_INT..=MAX_INT).contains(&n) {
                    Err(format!(
                        "Int cannot represent non 32-bit signed integer value: {s}"
                    ))
                } else {
                    Ok(Value::from(n as i64))
                }
            }
            _ => Err(format!(
                "Int cannot represent non-integer value: {}",
                print_value(node)
            )),
        },
        "Float" => match &node.value {
            Ast::Int(s) | Ast::Float(s) => Ok(float_value(s.parse().unwrap_or(0.0))),
            _ => Err(format!(
                "Float cannot represent non numeric value: {}",
                print_value(node)
            )),
        },
        "String" => match &node.value {
            Ast::String { value, .. } => Ok(Value::String(value.clone())),
            _ => Err(format!(
                "String cannot represent a non string value: {}",
                print_value(node)
            )),
        },
        "Boolean" => match &node.value {
            Ast::Boolean(b) => Ok(Value::Bool(*b)),
            _ => Err(format!(
                "Boolean cannot represent a non boolean value: {}",
                print_value(node)
            )),
        },
        "ID" => match &node.value {
            Ast::String { value, .. } => Ok(Value::String(value.clone())),
            Ast::Int(s) => Ok(Value::String(s.clone())),
            _ => Err(format!(
                "ID cannot represent a non-string and non-integer value: {}",
                print_value(node)
            )),
        },
        _ => match schema.types.get(name) {
            Some(TypeDef::Enum { values, .. }) => {
                let names: Vec<&str> = values.iter().map(|e| e.name.as_str()).collect();
                let s = print_value(node);
                match &node.value {
                    Ast::Enum(e) if names.contains(&e.as_str()) => Ok(Value::String(e.clone())),
                    Ast::Enum(_) => Err(format!(
                        "Value \"{s}\" does not exist in \"{name}\" enum.{}",
                        did_you_mean(Some("the enum value"), &suggestion_list(&s, &names))
                    )),
                    _ => Err(format!(
                        "Enum \"{name}\" cannot represent non-enum value: {s}.{}",
                        did_you_mean(Some("the enum value"), &suggestion_list(&s, &names))
                    )),
                }
            }
            _ => match name {
                "GQLTBigInt" | "IP" => {
                    let r = if name == "IP" {
                        crate::gql::scalars::ip_literal(node)
                    } else {
                        crate::gql::scalars::bigint_literal(node)
                    };
                    r.map_err(|f| match f {
                        crate::gql::scalars::Failure::Graphql(m) => m,
                        crate::gql::scalars::Failure::Thrown(m) => format!(
                            "Expected value of type \"{name}\", but encountered error \"{m}\"; found: {}.",
                            print_value(node)
                        ),
                    })
                }
                _ => Ok(custom_scalar_literal(name, node, vars)),
            },
        },
    }
}

/// gqlize's custom scalars' `parseLiteral`.
fn custom_scalar_literal(name: &str, node: &ValueNode, vars: Option<&Map<String, Value>>) -> Value {
    if name == "GQLTJson" {
        return ast_to_json(node, vars);
    }
    match &node.value {
        Ast::String { value, .. } => Value::String(value.clone()),
        Ast::Int(s) | Ast::Float(s) => s.parse::<f64>().map(float_value).unwrap_or(Value::Null),
        _ => ast_to_json(node, vars),
    }
}

/// A literal as plain JSON (`GQLTJson.parseLiteral`).
pub fn ast_to_json(node: &ValueNode, vars: Option<&Map<String, Value>>) -> Value {
    match &node.value {
        Ast::Variable(n) => vars
            .and_then(|v| v.get(&n.value))
            .cloned()
            .unwrap_or(Value::Null),
        Ast::Int(s) | Ast::Float(s) => s.parse::<f64>().map(float_value).unwrap_or(Value::Null),
        Ast::String { value, .. } => Value::String(value.clone()),
        Ast::Boolean(b) => Value::Bool(*b),
        Ast::Null => Value::Null,
        Ast::Enum(e) => Value::String(e.clone()),
        Ast::List(items) => Value::Array(items.iter().map(|i| ast_to_json(i, vars)).collect()),
        Ast::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|f| (f.name.value.clone(), ast_to_json(&f.value, vars)))
                .collect(),
        ),
    }
}

/// A leaf type's `coerceOutputValue`.
pub fn leaf_output(schema: &Schema, name: &str, v: &Value) -> Result<Value, String> {
    match name {
        "Int" => match v {
            Value::Number(n) => int_from_number(n.as_f64().unwrap_or(f64::NAN), v),
            Value::Bool(b) => Ok(Value::from(*b as i64)),
            Value::String(s) => {
                let n: f64 = if s.trim().is_empty() {
                    f64::NAN
                } else {
                    s.trim().parse().unwrap_or(f64::NAN)
                };
                if s.is_empty() || n.fract() != 0.0 || !n.is_finite() {
                    Err(format!(
                        "Int cannot represent non-integer value: {}",
                        inspect(v)
                    ))
                } else if !(MIN_INT..=MAX_INT).contains(&n) {
                    Err(format!(
                        "Int cannot represent non 32-bit signed integer value: {}",
                        inspect(v)
                    ))
                } else {
                    Ok(Value::from(n as i64))
                }
            }
            _ => Err(format!(
                "Int cannot represent non-integer value: {}",
                inspect(v)
            )),
        },
        "Float" => match v {
            Value::Number(n) => Ok(float_value(n.as_f64().unwrap_or(0.0))),
            Value::Bool(b) => Ok(Value::from(*b as i64)),
            Value::String(s) => match s.trim().parse::<f64>() {
                Ok(n) if !s.is_empty() && n.is_finite() => Ok(float_value(n)),
                _ => Err(format!(
                    "Float cannot represent non numeric value: {}",
                    inspect(v)
                )),
            },
            _ => Err(format!(
                "Float cannot represent non numeric value: {}",
                inspect(v)
            )),
        },
        "String" => match v {
            Value::String(_) => Ok(v.clone()),
            Value::Bool(b) => Ok(Value::String(b.to_string())),
            Value::Number(n) => Ok(Value::String(
                n.as_f64()
                    .map(js_number_string)
                    .unwrap_or_else(|| n.to_string()),
            )),
            _ => Err(format!("String cannot represent value: {}", inspect(v))),
        },
        "Boolean" => match v {
            Value::Bool(_) => Ok(v.clone()),
            Value::Number(n) => Ok(Value::Bool(n.as_f64() != Some(0.0))),
            _ => Err(format!(
                "Boolean cannot represent a non boolean value: {}",
                inspect(v)
            )),
        },
        "ID" => match v {
            Value::String(_) => Ok(v.clone()),
            Value::Number(n) => match n.as_f64() {
                Some(f) if f.fract() == 0.0 => Ok(Value::String(js_number_string(f))),
                _ => Err(format!("ID cannot represent value: {}", inspect(v))),
            },
            _ => Err(format!("ID cannot represent value: {}", inspect(v))),
        },
        _ => match schema.types.get(name) {
            Some(TypeDef::Enum { name, values, .. }) => match v {
                Value::String(s) if values.iter().any(|e| &e.name == s) => Ok(v.clone()),
                _ => Err(format!(
                    "Enum \"{name}\" cannot represent value: {}",
                    inspect(v)
                )),
            },
            _ => match name {
                "GQLTBigInt" => crate::gql::scalars::bigint_output(v),
                "IP" => crate::gql::scalars::ip_value(v).map_err(|f| match f {
                    crate::gql::scalars::Failure::Graphql(m)
                    | crate::gql::scalars::Failure::Thrown(m) => m,
                }),
                _ => Ok(v.clone()),
            },
        },
    }
}

// ----- coerceInputValue / validateInputValue (variables) ----------------------

/// `coerceInputValue`: `None` when the value is invalid.
fn coerce_value(schema: &Schema, v: Option<&Value>, ty: &TypeRef) -> Option<Value> {
    match ty {
        TypeRef::NonNull(inner) => match v {
            None | Some(Value::Null) => None,
            Some(_) => coerce_value(schema, v, inner),
        },
        _ if matches!(v, None | Some(Value::Null)) => Some(Value::Null),
        TypeRef::List(inner) => match v? {
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for i in items {
                    out.push(coerce_value(schema, Some(i), inner)?);
                }
                Some(Value::Array(out))
            }
            other => Some(Value::Array(vec![coerce_value(
                schema,
                Some(other),
                inner,
            )?])),
        },
        TypeRef::Named(name) => match schema.types.get(name.as_str()) {
            Some(TypeDef::Input { fields, one_of, .. }) => {
                let Some(Value::Object(o)) = v else {
                    return None;
                };
                if o.keys().any(|k| !fields.iter().any(|f| &f.name == k)) {
                    return None;
                }
                if *one_of && (o.len() != 1 || o.values().any(Value::is_null)) {
                    return None;
                }
                let mut out = Map::new();
                for f in fields {
                    match o.get(&f.name) {
                        None => {
                            if is_required(f) {
                                return None;
                            }
                            if let Some(d) = coerce_default(schema, f) {
                                out.insert(f.name.clone(), d);
                            }
                        }
                        Some(fv) => {
                            out.insert(f.name.clone(), coerce_value(schema, Some(fv), &f.ty)?);
                        }
                    }
                }
                Some(Value::Object(out))
            }
            _ => leaf_input_value(schema, name, v?).ok(),
        },
    }
}

/// `validateInputValue`: the errors of an invalid variable value.
fn validate_value(
    schema: &Schema,
    v: Option<&Value>,
    ty: &TypeRef,
    path: &[Key],
    out: &mut Vec<(String, Vec<Key>)>,
) {
    match ty {
        TypeRef::NonNull(inner) => match v {
            None => out.push((
                format!("Expected a value of non-null type \"{ty}\" to be provided."),
                path.to_vec(),
            )),
            Some(Value::Null) => out.push((
                format!("Expected value of non-null type \"{ty}\" not to be null."),
                path.to_vec(),
            )),
            Some(_) => validate_value(schema, v, inner, path, out),
        },
        _ if matches!(v, None | Some(Value::Null)) => {}
        TypeRef::List(inner) => match v {
            Some(Value::Array(items)) => {
                for (i, item) in items.iter().enumerate() {
                    validate_value(schema, Some(item), inner, &with(path, Key::Index(i)), out);
                }
            }
            _ => validate_value(schema, v, inner, path, out),
        },
        TypeRef::Named(name) => {
            let v = v.expect("checked above");
            match schema.types.get(name.as_str()) {
                Some(TypeDef::Input { fields, one_of, .. }) => {
                    let Value::Object(o) = v else {
                        out.push((
                            format!(
                                "Expected value of type \"{name}\" to be an object, found: {}.",
                                inspect(v)
                            ),
                            path.to_vec(),
                        ));
                        return;
                    };
                    for f in fields {
                        match o.get(&f.name) {
                            None => {
                                if is_required(f) {
                                    out.push((
                                        format!(
                                            "Expected value of type \"{name}\" to include required field \"{}\", found: {}.",
                                            f.name,
                                            inspect(v)
                                        ),
                                        path.to_vec(),
                                    ));
                                }
                            }
                            Some(fv) => validate_value(
                                schema,
                                Some(fv),
                                &f.ty,
                                &with(path, Key::Field(f.name.clone())),
                                out,
                            ),
                        }
                    }
                    let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
                    for k in o.keys() {
                        if !names.contains(&k.as_str()) {
                            let suggestion = did_you_mean(None, &suggestion_list(k, &names));
                            let sep = if suggestion.is_empty() {
                                ", found".to_string()
                            } else {
                                format!(".{suggestion} Found")
                            };
                            out.push((
                                format!(
                                    "Expected value of type \"{name}\" not to include unknown field \"{k}\"{sep}: {}.",
                                    inspect(v)
                                ),
                                path.to_vec(),
                            ));
                        }
                    }
                    if *one_of {
                        let known: Vec<&String> =
                            o.keys().filter(|k| names.contains(&k.as_str())).collect();
                        if known.len() != 1 {
                            out.push((format!("Within OneOf Input Object type \"{name}\", exactly one field must be specified, and the value for that field must be non-null."), path.to_vec()));
                        }
                        if let Some(k) = known.first() {
                            if o[*k].is_null() {
                                out.push((
                                    format!("Within OneOf Input Object type \"{name}\", exactly one field must be specified, and the value for that field must be non-null."),
                                    with(path, Key::Field((*k).clone())),
                                ));
                            }
                        }
                    }
                }
                _ => {
                    if let Err(m) = leaf_input_value(schema, name, v) {
                        out.push((m, path.to_vec()));
                    }
                }
            }
        }
    }
}

/// `getVariableValues`: the coerced variables of an operation, or graphql-js's
/// errors (each located at its variable definition).
pub fn variable_values(
    schema: &Schema,
    op: &OperationDefinition,
    inputs: &Map<String, Value>,
    source: &str,
) -> Result<Map<String, Value>, Vec<GqlError>> {
    let mut errors = Vec::new();
    let mut coerced = Map::new();
    for def in &op.variables {
        let name = &def.variable.value;
        let ty = type_of_node(&def.ty);
        if !is_input_type(schema, &ty) {
            errors.push(GqlError::at(
                source,
                format!(
                    "Variable \"${name}\" expected value of type \"{}\" which cannot be used as an input type.",
                    def.ty
                ),
                &[def.ty.pos()],
            ));
            continue;
        }
        let value = inputs.get(name);
        if value.is_none() {
            if let Some(d) = &def.default {
                if let Some(v) = coerce_literal(schema, d, &ty, None) {
                    coerced.insert(name.clone(), v);
                }
                continue;
            } else if !matches!(ty, TypeRef::NonNull(_)) {
                continue;
            }
        }
        match coerce_value(schema, value, &ty) {
            Some(v) => {
                coerced.insert(name.clone(), v);
            }
            None => {
                let mut errs = Vec::new();
                validate_value(schema, value, &ty, &[], &mut errs);
                for (m, path) in errs {
                    if errors.len() >= 50 {
                        errors.push(GqlError::new(
                            "Too many errors processing variables, error limit reached. Execution aborted.",
                        ));
                        return Err(errors);
                    }
                    errors.push(GqlError::at(
                        source,
                        format!(
                            "Variable \"${name}\" has invalid value{}: {m}",
                            print_path(&path)
                        ),
                        &[def.pos],
                    ));
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(coerced)
    } else {
        Err(errors)
    }
}

// ----- coerceInputLiteral / validateInputLiteral (arguments) ------------------

fn var_value<'a>(node: &ValueNode, vars: Option<&'a Map<String, Value>>) -> Option<&'a Value> {
    match &node.value {
        Ast::Variable(n) => vars?.get(&n.value),
        _ => None,
    }
}

/// `coerceInputLiteral`: `None` when the literal is invalid.
pub fn coerce_literal(
    schema: &Schema,
    node: &ValueNode,
    ty: &TypeRef,
    vars: Option<&Map<String, Value>>,
) -> Option<Value> {
    if let Ast::Variable(_) = &node.value {
        let v = var_value(node, vars);
        if matches!(v, None | Some(Value::Null)) && matches!(ty, TypeRef::NonNull(_)) {
            return None;
        }
        // an undefined variable is `undefined`, i.e. the field is left out
        return v.cloned();
    }
    match ty {
        TypeRef::NonNull(inner) => {
            if let Ast::Null = node.value {
                return None;
            }
            coerce_literal(schema, node, inner, vars)
        }
        _ if matches!(node.value, Ast::Null) => Some(Value::Null),
        TypeRef::List(inner) => match &node.value {
            Ast::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match coerce_literal(schema, item, inner, vars) {
                        Some(v) => out.push(v),
                        None => {
                            if matches!(item.value, Ast::Variable(_))
                                && matches!(var_value(item, vars), None | Some(Value::Null))
                                && !matches!(**inner, TypeRef::NonNull(_))
                            {
                                out.push(Value::Null);
                            } else {
                                return None;
                            }
                        }
                    }
                }
                Some(Value::Array(out))
            }
            _ => Some(Value::Array(vec![coerce_literal(
                schema, node, inner, vars,
            )?])),
        },
        TypeRef::Named(name) => match schema.types.get(name.as_str()) {
            Some(TypeDef::Input { fields, one_of, .. }) => {
                let Ast::Object(nodes) = &node.value else {
                    return None;
                };
                if nodes
                    .iter()
                    .any(|n| !fields.iter().any(|f| f.name == n.name.value))
                {
                    return None;
                }
                let mut out = Map::new();
                for f in fields {
                    let fnode = nodes.iter().find(|n| n.name.value == f.name);
                    let missing = match fnode {
                        None => true,
                        Some(n) => {
                            matches!(n.value.value, Ast::Variable(_))
                                && var_value(&n.value, vars).is_none()
                        }
                    };
                    if missing {
                        if is_required(f) {
                            return None;
                        }
                        if let Some(d) = coerce_default(schema, f) {
                            out.insert(f.name.clone(), d);
                        }
                    } else {
                        let v =
                            coerce_literal(schema, &fnode.expect("present").value, &f.ty, vars)?;
                        out.insert(f.name.clone(), v);
                    }
                }
                if *one_of
                    && (nodes.len() != 1
                        || out.len() != 1
                        || matches!(nodes[0].value.value, Ast::Null)
                        || out.values().any(Value::is_null))
                {
                    return None;
                }
                Some(Value::Object(out))
            }
            _ => leaf_literal(schema, name, node, vars).ok(),
        },
    }
}

/// `validateInputLiteral`: the first error of an invalid literal, with its
/// node offset (graphql-js throws on the first).
fn validate_literal(
    schema: &Schema,
    node: &ValueNode,
    ty: &TypeRef,
    vars: Option<&Map<String, Value>>,
    path: &[Key],
) -> Option<(String, usize, Vec<Key>)> {
    if let Ast::Variable(n) = &node.value {
        if let TypeRef::NonNull(_) = ty {
            match var_value(node, vars) {
                None => {
                    return Some((
                        format!("Expected variable \"${}\" provided to type \"{ty}\" to provide a runtime value.", n.value),
                        node.pos,
                        path.to_vec(),
                    ))
                }
                Some(Value::Null) => {
                    return Some((
                        format!("Expected variable \"${}\" provided to non-null type \"{ty}\" not to be null.", n.value),
                        node.pos,
                        path.to_vec(),
                    ))
                }
                _ => {}
            }
        }
        return None;
    }
    match ty {
        TypeRef::NonNull(inner) => {
            if let Ast::Null = node.value {
                return Some((
                    format!("Expected value of non-null type \"{ty}\" not to be null."),
                    node.pos,
                    path.to_vec(),
                ));
            }
            validate_literal(schema, node, inner, vars, path)
        }
        _ if matches!(node.value, Ast::Null) => None,
        TypeRef::List(inner) => match &node.value {
            Ast::List(items) => items.iter().enumerate().find_map(|(i, item)| {
                validate_literal(schema, item, inner, vars, &with(path, Key::Index(i)))
            }),
            _ => validate_literal(schema, node, inner, vars, path),
        },
        TypeRef::Named(name) => match schema.types.get(name.as_str()) {
            Some(TypeDef::Input { fields, one_of, .. }) => {
                let Ast::Object(nodes) = &node.value else {
                    return Some((
                        format!(
                            "Expected value of type \"{name}\" to be an object, found: {}.",
                            print_value(node)
                        ),
                        node.pos,
                        path.to_vec(),
                    ));
                };
                for f in fields {
                    match nodes.iter().find(|n| n.name.value == f.name) {
                        None => {
                            if is_required(f) {
                                return Some((
                                    format!(
                                        "Expected value of type \"{name}\" to include required field \"{}\", found: {}.",
                                        f.name,
                                        print_value(node)
                                    ),
                                    node.pos,
                                    path.to_vec(),
                                ));
                            }
                        }
                        Some(n) => {
                            if let (Ast::Variable(var), Some(vs)) = (&n.value.value, vars) {
                                let value = vs.get(&var.value);
                                if *one_of {
                                    let state = match value {
                                        None => Some("to provide a runtime value"),
                                        Some(Value::Null) => Some("not to be null"),
                                        _ => None,
                                    };
                                    if let Some(state) = state {
                                        return Some((
                                            format!(
                                                "Expected variable \"${}\" provided to field \"{}\" for OneOf Input Object type \"{name}\" {state}.",
                                                var.value, f.name
                                            ),
                                            node.pos,
                                            path.to_vec(),
                                        ));
                                    }
                                } else if value.is_none() && !is_required(f) {
                                    continue;
                                }
                            } else if matches!(n.value.value, Ast::Variable(_))
                                && var_value(&n.value, vars).is_none()
                                && !is_required(f)
                            {
                                continue;
                            }
                            if let Some(e) = validate_literal(
                                schema,
                                &n.value,
                                &f.ty,
                                vars,
                                &with(path, Key::Field(f.name.clone())),
                            ) {
                                return Some(e);
                            }
                        }
                    }
                }
                let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
                for n in nodes {
                    let k = &n.name.value;
                    if !names.contains(&k.as_str()) {
                        let suggestion = did_you_mean(None, &suggestion_list(k, &names));
                        let sep = if suggestion.is_empty() {
                            ", found".to_string()
                        } else {
                            format!(".{suggestion} Found")
                        };
                        return Some((
                            format!(
                                "Expected value of type \"{name}\" not to include unknown field \"{k}\"{sep}: {}.",
                                print_value(node)
                            ),
                            n.pos,
                            path.to_vec(),
                        ));
                    }
                }
                if *one_of {
                    if nodes.len() != 1 {
                        return Some((format!("Within OneOf Input Object type \"{name}\", exactly one field must be specified, and the value for that field must be non-null."), node.pos, path.to_vec()));
                    }
                    if matches!(nodes[0].value.value, Ast::Null) {
                        return Some((
                            format!("Within OneOf Input Object type \"{name}\", exactly one field must be specified, and the value for that field must be non-null."),
                            node.pos,
                            with(path, Key::Field(nodes[0].name.value.clone())),
                        ));
                    }
                }
                None
            }
            _ => leaf_literal(schema, name, node, vars)
                .err()
                .map(|m| (m, node.pos, path.to_vec())),
        },
    }
}

/// `getArgumentValues` for a field (`label`: `Type.field`) or directive
/// (`label`: `@name`). Errors are located at `node_pos` (the field or
/// directive node), as graphql-js locates them.
pub fn argument_values(
    schema: &Schema,
    defs: &[InputValue],
    args: &[Argument],
    vars: &Map<String, Value>,
    label: &[&str],
    source: &str,
    node_pos: usize,
) -> Result<Map<String, Value>, GqlError> {
    let mut out = Map::new();
    for def in defs {
        // built only for an error message (this runs for every field)
        let arg_label = || format!("Argument \"{}({}:)\"", label.concat(), def.name);
        let node = args.iter().find(|a| a.name.value == def.name);
        let Some(node) = node else {
            if is_required(def) {
                return Err(GqlError::at(
                    source,
                    format!(
                        "{} of required type \"{}\" was not provided.",
                        arg_label(),
                        def.ty
                    ),
                    &[node_pos],
                ));
            }
            if let Some(d) = coerce_default(schema, def) {
                out.insert(def.name.clone(), d);
            }
            continue;
        };
        if let Ast::Variable(n) = &node.value.value {
            if !vars.contains_key(&n.value) && !is_required(def) {
                if let Some(d) = coerce_default(schema, def) {
                    out.insert(def.name.clone(), d);
                }
                continue;
            }
        }
        match coerce_literal(schema, &node.value, &def.ty, Some(vars)) {
            Some(v) => {
                out.insert(def.name.clone(), v);
            }
            None => {
                let (m, pos, path) =
                    validate_literal(schema, &node.value, &def.ty, Some(vars), &[])
                        .unwrap_or_else(|| ("Invalid argument".into(), node.value.pos, vec![]));
                return Err(GqlError::at(
                    source,
                    format!(
                        "{} has invalid value{}: {m}",
                        arg_label(),
                        print_path(&path)
                    ),
                    &[pos],
                ));
            }
        }
    }
    Ok(out)
}

/// graphql-js `validateInputValue` then `coerceInputValue` on a value a
/// resolver built (a CSV row): the coerced value, or the first error and the
/// field its path starts at.
pub fn check_input(
    schema: &Schema,
    v: &Value,
    ty: &TypeRef,
) -> Result<Value, (String, Option<String>)> {
    let mut errors = Vec::new();
    validate_value(schema, Some(v), ty, &[], &mut errors);
    if let Some((message, path)) = errors.into_iter().next() {
        let column = match path.first() {
            Some(Key::Field(f)) => Some(f.clone()),
            _ => None,
        };
        return Err((message, column));
    }
    Ok(coerce_value(schema, Some(v), ty).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inspects_like_graphql_js() {
        assert_eq!(inspect(&json!({"nope": 1})), "{ nope: 1 }");
        assert_eq!(inspect(&json!("x")), "\"x\"");
        assert_eq!(inspect(&json!(1.5)), "1.5");
        assert_eq!(
            inspect(&json!({"a": {"b": {"c": 1}}})),
            "{ a: { b: [Object] } }"
        );
        assert_eq!(inspect(&json!([])), "[]");
        assert_eq!(
            inspect(&json!([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])),
            "[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, ... 2 more items]"
        );
    }

    #[test]
    fn prints_paths() {
        assert_eq!(print_path(&[]), "");
        assert_eq!(
            print_path(&[Key::Field("a".into()), Key::Index(0)]),
            " at .a[0]"
        );
    }
}
