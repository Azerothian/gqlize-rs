//! graphql-js's introspection resolvers (`type/introspection.js`) over the
//! schema IR.

use serde_json::{Map, Value};

use crate::exec::{Obj, Resolved};
use crate::ir::{EnumValue, InputValue, TypeDef, TypeRef};
use crate::schema::{Resolve, Schema};

/// An introspection object.
#[derive(Debug, Clone)]
pub enum Intro {
    Schema,
    /// A named type or a wrapper (`[T]`, `T!`).
    Type(TypeRef),
    /// Field `index` of object or interface type `owner`.
    Field(String, usize),
    InputValue(Box<InputValue>),
    EnumValue(Box<EnumValue>),
    Directive(usize),
}

impl Intro {
    /// The object type it is an instance of.
    pub fn type_name(&self) -> &'static str {
        match self {
            Intro::Schema => "__Schema",
            Intro::Type(_) => "__Type",
            Intro::Field(..) => "__Field",
            Intro::InputValue(_) => "__InputValue",
            Intro::EnumValue(_) => "__EnumValue",
            Intro::Directive(_) => "__Directive",
        }
    }
}

fn obj(i: Intro) -> Resolved {
    Resolved::Obj(Obj::Intro(i))
}

fn opt_str(s: &Option<String>) -> Resolved {
    match s {
        Some(s) => Resolved::Leaf(Value::String(s.clone())),
        None => Resolved::Null,
    }
}

fn include_deprecated(args: &Map<String, Value>) -> bool {
    matches!(args.get("includeDeprecated"), Some(Value::Bool(true)))
}

/// Every named type, in the order graphql-js's schema type map holds them:
/// the roots' reachable types, then the directives' argument types, then the
/// introspection types; anything unreachable last.
pub fn type_map(schema: &Schema) -> Vec<&str> {
    fn collect<'a>(s: &'a Schema, name: &'a str, seen: &mut indexmap::IndexSet<&'a str>) {
        if !seen.insert(name) {
            return;
        }
        match s.types.get(name) {
            Some(TypeDef::Object {
                interfaces, fields, ..
            }) => {
                for i in interfaces {
                    collect(s, i, seen);
                }
                for f in fields {
                    collect(s, f.ty.named_type(), seen);
                    for a in &f.args {
                        collect(s, a.ty.named_type(), seen);
                    }
                }
            }
            Some(TypeDef::Interface { fields, .. }) => {
                for f in fields {
                    collect(s, f.ty.named_type(), seen);
                    for a in &f.args {
                        collect(s, a.ty.named_type(), seen);
                    }
                }
            }
            Some(TypeDef::Input { fields, .. }) => {
                for f in fields {
                    collect(s, f.ty.named_type(), seen);
                }
            }
            _ => {}
        }
    }
    let mut seen: indexmap::IndexSet<&str> = schema.type_order().keys().copied().collect();
    collect(schema, "__Schema", &mut seen);
    for name in schema.types.keys() {
        // implementations are reachable only through `types` in graphql-js;
        // built-in scalars nothing references are not in the type map
        if !matches!(name.as_str(), "String" | "Int" | "Float" | "Boolean" | "ID") {
            seen.insert(name.as_str());
        }
    }
    seen.into_iter()
        .filter(|n| schema.types.contains_key(*n))
        .collect()
}

/// `__schema` / `__type(name:)` on the query root.
pub fn root_field(schema: &Schema, field: &str, args: &Map<String, Value>) -> Resolved {
    match field {
        "__schema" => obj(Intro::Schema),
        "__type" => match args.get("name").and_then(|n| n.as_str()) {
            Some(n) if schema.types.contains_key(n) => obj(Intro::Type(TypeRef::named(n))),
            _ => Resolved::Null,
        },
        _ => Resolved::Null,
    }
}

fn fields_of<'a>(schema: &'a Schema, name: &str) -> Option<&'a [crate::ir::Field<Resolve>]> {
    match schema.types.get(name)? {
        TypeDef::Object { fields, .. } | TypeDef::Interface { fields, .. } => Some(fields),
        _ => None,
    }
}

fn input_values(list: &[InputValue], args: &Map<String, Value>) -> Resolved {
    let all = include_deprecated(args);
    Resolved::List(
        list.iter()
            .filter(|a| all || a.deprecation.is_none())
            .map(|a| obj(Intro::InputValue(Box::new(a.clone()))))
            .collect(),
    )
}

/// A field of an introspection object.
/// `types` is [`type_map`], computed once per schema.
pub fn resolve(
    schema: &Schema,
    types: &[String],
    i: &Intro,
    field: &str,
    args: &Map<String, Value>,
) -> Resolved {
    match i {
        Intro::Schema => match field {
            "description" => match &schema.description {
                Some(d) => Resolved::Leaf(Value::String(d.clone())),
                None => Resolved::Null,
            },
            "types" => Resolved::List(
                types
                    .iter()
                    .map(|n| obj(Intro::Type(TypeRef::named(n.clone()))))
                    .collect(),
            ),
            "queryType" => obj(Intro::Type(TypeRef::named(schema.query.clone()))),
            "mutationType" => match &schema.mutation {
                Some(m) => obj(Intro::Type(TypeRef::named(m.clone()))),
                None => Resolved::Null,
            },
            "subscriptionType" => match &schema.subscription {
                Some(m) => obj(Intro::Type(TypeRef::named(m.clone()))),
                None => Resolved::Null,
            },
            "directives" => Resolved::List(
                (0..schema.directives.len())
                    .map(|d| obj(Intro::Directive(d)))
                    .collect(),
            ),
            _ => Resolved::Null,
        },
        Intro::Directive(idx) => {
            let d = &schema.directives[*idx];
            match field {
                "name" => Resolved::Leaf(Value::String(d.name.clone())),
                "description" => opt_str(&d.description),
                "isRepeatable" => Resolved::Leaf(Value::Bool(d.repeatable)),
                "locations" => Resolved::List(
                    d.locations
                        .iter()
                        .map(|l| Resolved::Leaf(Value::String(l.clone())))
                        .collect(),
                ),
                "args" => input_values(&d.args, args),
                "isDeprecated" => Resolved::Leaf(Value::Bool(false)),
                "deprecationReason" => Resolved::Null,
                _ => Resolved::Null,
            }
        }
        Intro::Type(t) => type_field(schema, types, t, field, args),
        Intro::Field(owner, idx) => {
            let Some(f) = fields_of(schema, owner).and_then(|fs| fs.get(*idx)) else {
                return Resolved::Null;
            };
            match field {
                "name" => Resolved::Leaf(Value::String(f.name.clone())),
                "description" => opt_str(&f.description),
                "args" => input_values(&f.args, args),
                "type" => obj(Intro::Type(f.ty.clone())),
                "isDeprecated" => Resolved::Leaf(Value::Bool(f.deprecation.is_some())),
                "deprecationReason" => opt_str(&f.deprecation),
                _ => Resolved::Null,
            }
        }
        Intro::InputValue(v) => match field {
            "name" => Resolved::Leaf(Value::String(v.name.clone())),
            "description" => opt_str(&v.description),
            "type" => obj(Intro::Type(v.ty.clone())),
            "defaultValue" => opt_str(&v.default),
            "isDeprecated" => Resolved::Leaf(Value::Bool(v.deprecation.is_some())),
            "deprecationReason" => opt_str(&v.deprecation),
            _ => Resolved::Null,
        },
        Intro::EnumValue(v) => match field {
            "name" => Resolved::Leaf(Value::String(v.name.clone())),
            "description" => opt_str(&v.description),
            "isDeprecated" => Resolved::Leaf(Value::Bool(v.deprecation.is_some())),
            "deprecationReason" => opt_str(&v.deprecation),
            _ => Resolved::Null,
        },
    }
}

fn type_field(
    schema: &Schema,
    types: &[String],
    t: &TypeRef,
    field: &str,
    args: &Map<String, Value>,
) -> Resolved {
    let leaf = |s: &str| Resolved::Leaf(Value::String(s.to_string()));
    match t {
        TypeRef::List(inner) | TypeRef::NonNull(inner) => match field {
            "kind" => leaf(if matches!(t, TypeRef::List(_)) {
                "LIST"
            } else {
                "NON_NULL"
            }),
            "ofType" => obj(Intro::Type((**inner).clone())),
            _ => Resolved::Null,
        },
        TypeRef::Named(name) => {
            let Some(def) = schema.types.get(name.as_str()) else {
                return Resolved::Null;
            };
            match field {
                "kind" => leaf(match def {
                    TypeDef::Scalar { .. } => "SCALAR",
                    TypeDef::Object { .. } => "OBJECT",
                    TypeDef::Interface { .. } => "INTERFACE",
                    TypeDef::Enum { .. } => "ENUM",
                    TypeDef::Input { .. } => "INPUT_OBJECT",
                }),
                "name" => leaf(name),
                "description" => match def {
                    TypeDef::Scalar { description, .. }
                    | TypeDef::Object { description, .. }
                    | TypeDef::Interface { description, .. }
                    | TypeDef::Enum { description, .. }
                    | TypeDef::Input { description, .. } => opt_str(description),
                },
                "specifiedByURL" => Resolved::Null,
                "fields" => match def {
                    TypeDef::Object { fields, .. } | TypeDef::Interface { fields, .. } => {
                        let all = include_deprecated(args);
                        Resolved::List(
                            fields
                                .iter()
                                .enumerate()
                                .filter(|(_, f)| all || f.deprecation.is_none())
                                .map(|(i, _)| obj(Intro::Field(name.clone(), i)))
                                .collect(),
                        )
                    }
                    _ => Resolved::Null,
                },
                "interfaces" => match def {
                    TypeDef::Object { interfaces, .. } => Resolved::List(
                        interfaces.iter().map(|i| obj(Intro::Type(TypeRef::named(i.clone())))).collect(),
                    ),
                    TypeDef::Interface { .. } => Resolved::List(vec![]),
                    _ => Resolved::Null,
                },
                "possibleTypes" => match def {
                    TypeDef::Interface { .. } => Resolved::List(
                        types
                            .iter()
                            .filter(|n| {
                                matches!(schema.types.get(n.as_str()), Some(TypeDef::Object { interfaces, .. }) if interfaces.iter().any(|i| i == name))
                            })
                            .map(|n| obj(Intro::Type(TypeRef::named(n.clone()))))
                            .collect(),
                    ),
                    _ => Resolved::Null,
                },
                "enumValues" => match def {
                    TypeDef::Enum { values, .. } => {
                        let all = include_deprecated(args);
                        Resolved::List(
                            values
                                .iter()
                                .filter(|v| all || v.deprecation.is_none())
                                .map(|v| obj(Intro::EnumValue(Box::new(v.clone()))))
                                .collect(),
                        )
                    }
                    _ => Resolved::Null,
                },
                "inputFields" => match def {
                    TypeDef::Input { fields, .. } => input_values(fields, args),
                    _ => Resolved::Null,
                },
                "ofType" => Resolved::Null,
                "isOneOf" => match def {
                    TypeDef::Input { one_of, .. } => Resolved::Leaf(Value::Bool(*one_of)),
                    _ => Resolved::Null,
                },
                _ => Resolved::Null,
            }
        }
    }
}
