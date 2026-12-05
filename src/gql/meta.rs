//! graphql-js's meta-schema (introspection types, built-in scalars,
//! specified directives, the `__schema` / `__type` / `__typename` fields),
//! loaded from `meta.json`, which graphql-js 17.0.2 itself produced
//! (`conformance/dump-meta.js`).

use std::sync::OnceLock;

use serde::Deserialize;

use crate::ir::{DirectiveDef, EnumValue, Field, InputValue, TypeDef, TypeRef};
use crate::schema::{Resolve, Schema};

#[derive(Deserialize)]
struct Meta {
    types: Vec<MetaType>,
    directives: Vec<MetaDirective>,
    meta: MetaFields,
}

#[derive(Deserialize)]
struct MetaType {
    name: String,
    description: Option<String>,
    kind: String,
    #[serde(default)]
    fields: Vec<MetaField>,
    #[serde(default)]
    values: Vec<MetaEnumValue>,
}

#[derive(Deserialize, Clone)]
pub struct MetaField {
    pub name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub args: Vec<MetaArg>,
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(default, rename = "deprecationReason")]
    pub deprecation: Option<String>,
}

#[derive(Deserialize, Clone)]
pub struct MetaArg {
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(rename = "defaultValue")]
    pub default: Option<String>,
    #[serde(rename = "deprecationReason")]
    pub deprecation: Option<String>,
}

#[derive(Deserialize)]
struct MetaEnumValue {
    name: String,
    description: Option<String>,
    #[serde(rename = "deprecationReason")]
    deprecation: Option<String>,
}

#[derive(Deserialize)]
struct MetaDirective {
    name: String,
    description: Option<String>,
    locations: Vec<String>,
    args: Vec<MetaArg>,
    #[serde(rename = "isRepeatable")]
    repeatable: bool,
}

#[derive(Deserialize)]
struct MetaFields {
    #[serde(rename = "schemaField")]
    schema_field: MetaField,
    #[serde(rename = "typeField")]
    type_field: MetaField,
    #[serde(rename = "typenameField")]
    typename_field: MetaField,
    scalars: Vec<MetaScalar>,
}

#[derive(Deserialize)]
struct MetaScalar {
    name: String,
    description: Option<String>,
}

fn meta() -> &'static Meta {
    static META: OnceLock<Meta> = OnceLock::new();
    META.get_or_init(|| serde_json::from_str(include_str!("meta.json")).expect("meta.json"))
}

/// Parse a printed type reference: `[__Type!]!`.
pub fn parse_type_ref(s: &str) -> TypeRef {
    let s = s.trim();
    if let Some(inner) = s.strip_suffix('!') {
        return parse_type_ref(inner).non_null();
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        return parse_type_ref(inner).list();
    }
    TypeRef::named(s)
}

fn arg(a: &MetaArg) -> InputValue {
    InputValue {
        name: a.name.clone(),
        description: a.description.clone(),
        ty: parse_type_ref(&a.ty),
        deprecation: a.deprecation.clone(),
        default: a.default.as_ref().map(|d| json_literal(d)),
    }
}

/// A JSON default (`false`, `"x"`) as a GraphQL literal.
fn json_literal(json: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(serde_json::Value::String(s)) => crate::ir::print_string_pub(&s),
        Ok(v) => v.to_string(),
        Err(_) => json.to_string(),
    }
}

fn field(type_name: &str, f: &MetaField) -> Field<Resolve> {
    Field {
        name: f.name.clone(),
        description: f.description.clone(),
        args: f.args.iter().map(arg).collect(),
        ty: parse_type_ref(&f.ty),
        deprecation: f.deprecation.clone(),
        resolve: Resolve::Introspection {
            type_name: type_name.to_string(),
            field: f.name.clone(),
        },
    }
}

/// Add the built-in scalars, introspection types and directives to a schema.
pub fn install(schema: &mut Schema) {
    let m = meta();
    for s in &m.meta.scalars {
        schema
            .types
            .entry(s.name.clone())
            .or_insert(TypeDef::Scalar {
                name: s.name.clone(),
                description: s.description.clone(),
            });
    }
    for t in &m.types {
        let def = match t.kind.as_str() {
            "OBJECT" => TypeDef::Object {
                name: t.name.clone(),
                description: t.description.clone(),
                interfaces: vec![],
                fields: t.fields.iter().map(|f| field(&t.name, f)).collect(),
            },
            _ => TypeDef::Enum {
                name: t.name.clone(),
                description: t.description.clone(),
                values: t
                    .values
                    .iter()
                    .map(|v| EnumValue {
                        name: v.name.clone(),
                        description: v.description.clone(),
                        deprecation: v.deprecation.clone(),
                        value: None,
                    })
                    .collect(),
            },
        };
        schema.types.insert(t.name.clone(), def);
    }
    schema.directives = m
        .directives
        .iter()
        .map(|d| DirectiveDef {
            name: d.name.clone(),
            description: d.description.clone(),
            locations: d.locations.clone(),
            args: d.args.iter().map(arg).collect(),
            repeatable: d.repeatable,
        })
        .collect();
}

/// `__schema`, `__type`, `__typename` as field definitions.
pub fn schema_field() -> &'static Field<Resolve> {
    static F: OnceLock<Field<Resolve>> = OnceLock::new();
    F.get_or_init(|| field("", &meta().meta.schema_field))
}
pub fn type_field() -> &'static Field<Resolve> {
    static F: OnceLock<Field<Resolve>> = OnceLock::new();
    F.get_or_init(|| field("", &meta().meta.type_field))
}
pub fn typename_field() -> &'static Field<Resolve> {
    static F: OnceLock<Field<Resolve>> = OnceLock::new();
    F.get_or_init(|| field("", &meta().meta.typename_field))
}
