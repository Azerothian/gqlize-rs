//! Pre-built schema artifacts (gqlize `@azerothian/gqlize/snapshot`).
//!
//! - [`snapshot_schema`] turns a built schema into a serializable IR, and
//!   [`materialize_schema`] turns that IR back into an executable schema
//!   (field resolvers are bindings by kind; `options.extend` fields are not
//!   part of the artifact and are re-attached from the options at load).
//! - [`fingerprint`] digests everything that shapes the schema, in named
//!   buckets, so a stale artifact can say *what* moved
//!   ([`compare_fingerprints`], [`describe_drift`]).
//! - [`build_artifact`] writes one to disk (atomically, optionally with an
//!   SDL sidecar), [`load_schema`] reads one and checks it against the live
//!   definitions (`on_mismatch`: throw / warn / rebuild), and [`check`] is
//!   `gqlize check`: the fingerprint compare, and with `strict` the printed
//!   schemas compared too (which also catches permission drift, the one
//!   thing a fingerprint cannot hash).
//!
//! The artifact format is this crate's own (the IR mirrors gqlize's
//! `SchemaSnapshot`, but its bindings name parton's resolvers, so artifacts
//! do not move between gqlize and gqlize-rs).

use std::path::Path;

use ormize::model::Registry;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::ir::{EnumValue, Field, InputValue, TypeDef, TypeRef};
use crate::schema::{Resolve, Schema, SchemaOptions};

pub const SNAPSHOT_FORMAT_VERSION: u32 = 2;
pub const FINGERPRINT_FORMAT_VERSION: u32 = 1;
/// The GraphQL semantics this crate implements (graphql-js).
pub const GRAPHQL_VERSION: &str = "17.0.2";

/// A digest of what shapes the schema, by bucket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fingerprint {
    pub format_version: u32,
    pub gqlize_version: String,
    pub graphql_version: String,
    /// Which engine serves the models (SeaORM; the dialect is left out).
    pub adapters: String,
    /// The definitions: fields, associations, overrides, exposes, CSV.
    pub models: String,
    /// Opaque stand-ins for what cannot be hashed (closures).
    pub permission_profile: Option<String>,
    pub id_profile: Option<String>,
    pub cursor_profile: Option<String>,
    /// Which options are present.
    pub options_shape: String,
}

/// The opaque profiles a fingerprint folds in.
#[derive(Debug, Clone, Default)]
pub struct FingerprintOptions {
    pub permission_profile: Option<String>,
    pub id_profile: Option<String>,
    pub cursor_profile: Option<String>,
}

fn hash(v: &Value) -> String {
    let mut h = Sha256::new();
    h.update(serde_json::to_vec(v).unwrap_or_default());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn model_projection(registry: &Registry, options: &SchemaOptions) -> Value {
    let mut names: Vec<&String> = registry.models.keys().collect();
    names.sort();
    Value::Array(
        names
            .into_iter()
            .map(|name| {
                let m = &registry.models[name];
                let mut fields: Vec<_> = m.fields.values().collect();
                fields.sort_by(|a, b| a.name.cmp(&b.name));
                let mut assocs: Vec<_> = m.associations.values().collect();
                assocs.sort_by(|a, b| a.name.cmp(&b.name));
                let keys = |i: &mut dyn Iterator<Item = &String>| {
                    let mut k: Vec<String> = i.cloned().collect();
                    k.sort();
                    k
                };
                let csv =
                    ormize::csv::resolve_limits(options.csv.as_ref(), m.definition.csv.as_ref())
                        .is_some();
                let mut p = json!({
                    "name": name,
                    "definition": m.definition,
                    "fields": fields.iter().map(|f| json!({
                        "name": f.name,
                        "type": f.data_type,
                        "allowNull": f.allow_null,
                        "primaryKey": f.primary_key,
                        "foreignKey": f.foreign_key,
                        "foreignTarget": f.foreign_target,
                        "description": f.description,
                        "writable": f.writable,
                        "autoPopulated": f.auto_populated,
                    })).collect::<Vec<_>>(),
                    "associations": assocs.iter().map(|a| json!({
                        "name": a.name,
                        "target": a.target,
                        "source": a.source,
                        "associationType": a.kind,
                        "foreignKey": a.foreign_key,
                        "sourceKey": a.source_key,
                        "otherKey": a.other_key,
                        "targetKey": a.target_key,
                        "through": a.through,
                        "throughModel": a.through_model,
                    })).collect::<Vec<_>>(),
                    "methods": {
                        "class": keys(&mut m.methods.class.keys()),
                        "instance": keys(&mut m.methods.instance.keys()),
                        "whereOperators": keys(&mut m.methods.where_operators.keys()),
                        "transforms": keys(&mut m.methods.transforms.keys()),
                        "orderBy": keys(&mut m.methods.order_by.keys()),
                        "overrideOutput": keys(&mut m.methods.override_output.keys()),
                        "overrideInput": keys(&mut m.methods.override_input.keys()),
                    },
                });
                // recorded only when on, so turning CSV on elsewhere leaves
                // every artifact built without it current
                if csv {
                    p["csv"] = Value::Bool(true);
                }
                p
            })
            .collect(),
    )
}

/// gqlize `fingerprintDefinitions`.
pub fn fingerprint(
    registry: &Registry,
    options: &SchemaOptions,
    profiles: &FingerprintOptions,
) -> Fingerprint {
    let mut names: Vec<&String> = registry.models.keys().collect();
    names.sort();
    let adapters: serde_json::Map<String, Value> = names
        .iter()
        .map(|n| ((*n).clone(), Value::from("SeaOrm")))
        .collect();
    let mut extend: Vec<&String> = options
        .extend_query
        .keys()
        .chain(options.extend_mutation.keys())
        .chain(options.extend_subscription.keys())
        .collect();
    extend.sort();
    let shape = json!({
        "permission": options.permission.is_some(),
        "id": options.id.is_some(),
        "cursor": options.cursor.is_some(),
        "csv": options.csv.map(|c| json!({ "maxRows": c.max_rows, "maxBytes": c.max_bytes, "maxFiles": c.max_files })),
        "extend": extend,
        "types": options.types.iter().map(|t| t.name().to_string()).collect::<Vec<_>>(),
    });
    Fingerprint {
        format_version: FINGERPRINT_FORMAT_VERSION,
        gqlize_version: env!("CARGO_PKG_VERSION").to_string(),
        graphql_version: GRAPHQL_VERSION.to_string(),
        adapters: hash(&Value::Object(adapters)),
        models: hash(&model_projection(registry, options)),
        permission_profile: profiles.permission_profile.clone(),
        id_profile: profiles.id_profile.clone(),
        cursor_profile: profiles.cursor_profile.clone(),
        options_shape: hash(&shape),
    }
}

/// gqlize `compareFingerprints`: the keys that differ (`["fingerprint"]`
/// when either side has none).
pub fn compare_fingerprints(a: Option<&Fingerprint>, b: Option<&Fingerprint>) -> Vec<String> {
    let (Some(a), Some(b)) = (a, b) else {
        return vec!["fingerprint".into()];
    };
    let (a, b) = (
        serde_json::to_value(a).unwrap_or_default(),
        serde_json::to_value(b).unwrap_or_default(),
    );
    let mut keys: Vec<String> = a
        .as_object()
        .into_iter()
        .chain(b.as_object())
        .flat_map(|o| o.keys().cloned())
        .collect();
    keys.sort();
    keys.dedup();
    keys.into_iter().filter(|k| a.get(k) != b.get(k)).collect()
}

/// gqlize `describeDrift`: the drift keys, with values where they read.
pub fn describe_drift(
    drift: &[String],
    artifact: Option<&Fingerprint>,
    live: Option<&Fingerprint>,
) -> String {
    let readable = [
        "formatVersion",
        "gqlizeVersion",
        "graphqlVersion",
        "permissionProfile",
        "idProfile",
        "cursorProfile",
    ];
    let (a, l) = (
        artifact.and_then(|a| serde_json::to_value(a).ok()),
        live.and_then(|l| serde_json::to_value(l).ok()),
    );
    drift
        .iter()
        .map(|key| match (&a, &l) {
            (Some(a), Some(l)) if readable.contains(&key.as_str()) => format!(
                "{key} (artifact {}, live {})",
                a.get(key).cloned().unwrap_or(Value::Null),
                l.get(key).cloned().unwrap_or(Value::Null)
            ),
            _ => key.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ----- the IR -------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputValueIr {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deprecation_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_literal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldIr {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deprecation_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<InputValueIr>,
    pub binding: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnumValueIr {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deprecation_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum NamedTypeIr {
    Object {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        interfaces: Vec<String>,
        fields: Vec<FieldIr>,
    },
    Interface {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        fields: Vec<FieldIr>,
    },
    Enum {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        values: Vec<EnumValueIr>,
    },
    Input {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        fields: Vec<InputValueIr>,
    },
    Scalar {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectiveIr {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub locations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<InputValueIr>,
    #[serde(default)]
    pub repeatable: bool,
}

/// gqlize `SchemaSnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaSnapshot {
    pub format_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphans: Vec<String>,
    /// Directive definitions beside the specified ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directives: Vec<DirectiveIr>,
    /// In the schema's type order (introspection types left out).
    pub types: Vec<NamedTypeIr>,
}

/// A resolver as data.
fn binding(r: &Resolve) -> Value {
    match r {
        Resolve::Container => json!({ "kind": "container" }),
        Resolve::Node => json!({ "kind": "node" }),
        Resolve::Connection {
            name,
            model,
            parent,
        } => {
            json!({ "kind": "connection", "name": name, "model": model, "parent": parent })
        }
        Resolve::ConnectionPart(p) => json!({ "kind": "connectionPart", "part": p }),
        Resolve::GlobalId { field, type_name } => {
            json!({ "kind": "globalId", "field": field, "typeName": type_name })
        }
        Resolve::Column { field } => json!({ "kind": "column", "field": field }),
        Resolve::Single {
            model,
            relationship,
        } => {
            json!({ "kind": "single", "model": model, "relationship": relationship })
        }
        Resolve::MutationModel { model } => json!({ "kind": "mutationModel", "model": model }),
        Resolve::Interface => json!({ "kind": "interface" }),
        Resolve::Introspection { type_name, field } => {
            json!({ "kind": "introspection", "typeName": type_name, "field": field })
        }
        Resolve::ClassMethod {
            model,
            target,
            method,
        } => {
            json!({ "kind": "classMethod", "model": model, "target": target, "method": method })
        }
        Resolve::InstanceMethod { model, method } => {
            json!({ "kind": "instanceMethod", "model": model, "method": method })
        }
        Resolve::Extend(_) => json!({ "kind": "extend" }),
        Resolve::OverrideOutput { model, field } => {
            json!({ "kind": "overrideOutput", "model": model, "field": field })
        }
        Resolve::ConnectionCsv => json!({ "kind": "connectionCsv" }),
        Resolve::CsvImport => json!({ "kind": "csvImport" }),
        Resolve::JsonField => json!({ "kind": "jsonField" }),
        Resolve::Subscription(_) => json!({ "kind": "subscription" }),
    }
}

/// `ConnectionPart` holds a `&'static str`: the parts there are.
fn connection_part(p: &str) -> Option<&'static str> {
    [
        "pageInfo",
        "total",
        "edges",
        "node",
        "cursor",
        "through",
        "hasNextPage",
        "hasPreviousPage",
        "startCursor",
        "endCursor",
    ]
    .into_iter()
    .find(|x| *x == p)
}

fn unbind(
    b: &Value,
    type_name: &str,
    field: &str,
    options: &SchemaOptions,
) -> Result<Resolve, String> {
    let s = |k: &str| {
        b.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    Ok(
        match b.get("kind").and_then(|k| k.as_str()).unwrap_or_default() {
            "container" => Resolve::Container,
            "node" => Resolve::Node,
            "connection" => Resolve::Connection {
                name: s("name"),
                model: s("model"),
                parent: serde_json::from_value(b.get("parent").cloned().unwrap_or(Value::Null))
                    .map_err(|e| e.to_string())?,
            },
            "connectionPart" => Resolve::ConnectionPart(
                connection_part(&s("part"))
                    .ok_or_else(|| format!("{type_name}.{field}: unknown part"))?,
            ),
            "globalId" => Resolve::GlobalId {
                field: s("field"),
                type_name: s("typeName"),
            },
            "column" => Resolve::Column { field: s("field") },
            "single" => Resolve::Single {
                model: s("model"),
                relationship: s("relationship"),
            },
            "mutationModel" => Resolve::MutationModel { model: s("model") },
            "interface" => Resolve::Interface,
            "introspection" => Resolve::Introspection {
                type_name: s("typeName"),
                field: s("field"),
            },
            "classMethod" => Resolve::ClassMethod {
                model: s("model"),
                target: s("target"),
                method: s("method"),
            },
            "instanceMethod" => Resolve::InstanceMethod {
                model: s("model"),
                method: s("method"),
            },
            "extend" => {
                // a replaced root's own field (`root_query` / `root_mutation`)
                let replaced = [&options.root_query, &options.root_mutation]
                    .into_iter()
                    .flatten()
                    .find(|t| t.name() == type_name)
                    .and_then(|t| match t {
                        TypeDef::Object { fields, .. } => fields.iter().find(|f| f.name == field),
                        _ => None,
                    })
                    .map(|f| f.resolve.clone());
                if let Some(r) = replaced {
                    return Ok(r);
                }
                let map = if type_name == "RootQuery" {
                    &options.extend_query
                } else {
                    &options.extend_mutation
                };
                let e = map.get(field).ok_or_else(|| {
                    format!("{type_name}.{field} is an `extend` field the options no longer have")
                })?;
                Resolve::Extend(e.resolve.clone())
            }
            "overrideOutput" => Resolve::OverrideOutput {
                model: s("model"),
                field: s("field"),
            },
            "connectionCsv" => Resolve::ConnectionCsv,
            "csvImport" => Resolve::CsvImport,
            "jsonField" => Resolve::JsonField,
            "subscription" => Resolve::Subscription(
                options
                    .extend_subscription
                    .get(field)
                    .ok_or_else(|| {
                        format!("{type_name}.{field} is a subscription the options no longer have")
                    })?
                    .subscribe
                    .clone(),
            ),
            other => return Err(format!("{type_name}.{field}: unknown binding \"{other}\"")),
        },
    )
}

fn input_ir(v: &InputValue) -> InputValueIr {
    InputValueIr {
        name: v.name.clone(),
        ty: v.ty.to_string(),
        description: v.description.clone(),
        deprecation_reason: v.deprecation.clone(),
        default_literal: v.default.clone(),
    }
}

fn input_of(v: &InputValueIr) -> InputValue {
    InputValue {
        name: v.name.clone(),
        description: v.description.clone(),
        ty: crate::gql::meta::parse_type_ref(&v.ty),
        deprecation: v.deprecation_reason.clone(),
        default: v.default_literal.clone(),
    }
}

fn field_ir(f: &Field<Resolve>) -> FieldIr {
    FieldIr {
        name: f.name.clone(),
        ty: f.ty.to_string(),
        description: f.description.clone(),
        deprecation_reason: f.deprecation.clone(),
        args: f.args.iter().map(input_ir).collect(),
        binding: binding(&f.resolve),
    }
}

/// gqlize `snapshotSchema`.
pub fn snapshot_schema(schema: &Schema, fingerprint: Option<Fingerprint>) -> SchemaSnapshot {
    let types = schema
        .types
        .values()
        .filter(|t| !t.name().starts_with("__"))
        .filter(|t| !matches!(t, TypeDef::Scalar { name, .. } if is_builtin_scalar(name)))
        .map(|t| match t {
            TypeDef::Object {
                name,
                description,
                interfaces,
                fields,
            } => NamedTypeIr::Object {
                name: name.clone(),
                description: description.clone(),
                interfaces: interfaces.clone(),
                fields: fields.iter().map(field_ir).collect(),
            },
            TypeDef::Interface {
                name,
                description,
                fields,
            } => NamedTypeIr::Interface {
                name: name.clone(),
                description: description.clone(),
                fields: fields.iter().map(field_ir).collect(),
            },
            TypeDef::Input {
                name,
                description,
                fields,
            } => NamedTypeIr::Input {
                name: name.clone(),
                description: description.clone(),
                fields: fields.iter().map(input_ir).collect(),
            },
            TypeDef::Enum {
                name,
                description,
                values,
            } => NamedTypeIr::Enum {
                name: name.clone(),
                description: description.clone(),
                values: values
                    .iter()
                    .map(|v| EnumValueIr {
                        name: v.name.clone(),
                        description: v.description.clone(),
                        deprecation_reason: v.deprecation.clone(),
                    })
                    .collect(),
            },
            TypeDef::Scalar { name, description } => NamedTypeIr::Scalar {
                name: name.clone(),
                description: description.clone(),
            },
        })
        .collect();
    SchemaSnapshot {
        format_version: SNAPSHOT_FORMAT_VERSION,
        fingerprint,
        description: schema.description.clone(),
        query: schema.query.clone(),
        mutation: schema.mutation.clone(),
        subscription: schema.subscription.clone(),
        orphans: schema.orphans.clone(),
        directives: schema
            .directives
            .iter()
            .filter(|d| !crate::ir::is_specified_directive(&d.name))
            .map(|d| DirectiveIr {
                name: d.name.clone(),
                description: d.description.clone(),
                locations: d.locations.clone(),
                args: d.args.iter().map(input_ir).collect(),
                repeatable: d.repeatable,
            })
            .collect(),
        types,
    }
}

fn is_builtin_scalar(name: &str) -> bool {
    matches!(name, "String" | "Int" | "Float" | "Boolean" | "ID")
}

/// gqlize `materializeSchema`, without the staleness check: the IR back as
/// an executable schema, `extend` resolvers re-attached from `options`.
pub fn materialize_schema(
    snapshot: &SchemaSnapshot,
    options: &SchemaOptions,
) -> Result<Schema, String> {
    if snapshot.format_version != SNAPSHOT_FORMAT_VERSION {
        return Err(format!(
            "gqlize: schema artifact format {} is not the supported {SNAPSHOT_FORMAT_VERSION}; rebuild it",
            snapshot.format_version
        ));
    }
    let fields = |type_name: &str, fs: &[FieldIr]| -> Result<Vec<Field<Resolve>>, String> {
        fs.iter()
            .map(|f| {
                Ok(Field {
                    name: f.name.clone(),
                    description: f.description.clone(),
                    args: f.args.iter().map(input_of).collect(),
                    ty: crate::gql::meta::parse_type_ref(&f.ty),
                    deprecation: f.deprecation_reason.clone(),
                    resolve: unbind(&f.binding, type_name, &f.name, options)?,
                })
            })
            .collect()
    };
    let mut types = indexmap::IndexMap::new();
    for t in &snapshot.types {
        let def = match t {
            NamedTypeIr::Object {
                name,
                description,
                interfaces,
                fields: fs,
            } => TypeDef::Object {
                name: name.clone(),
                description: description.clone(),
                interfaces: interfaces.clone(),
                fields: fields(name, fs)?,
            },
            NamedTypeIr::Interface {
                name,
                description,
                fields: fs,
            } => TypeDef::Interface {
                name: name.clone(),
                description: description.clone(),
                fields: fields(name, fs)?,
            },
            NamedTypeIr::Input {
                name,
                description,
                fields: fs,
            } => TypeDef::Input {
                name: name.clone(),
                description: description.clone(),
                fields: fs.iter().map(input_of).collect(),
            },
            NamedTypeIr::Enum {
                name,
                description,
                values,
            } => TypeDef::Enum {
                name: name.clone(),
                description: description.clone(),
                values: values
                    .iter()
                    .map(|v| EnumValue {
                        name: v.name.clone(),
                        description: v.description.clone(),
                        deprecation: v.deprecation_reason.clone(),
                    })
                    .collect(),
            },
            NamedTypeIr::Scalar { name, description } => TypeDef::Scalar {
                name: name.clone(),
                description: description.clone(),
            },
        };
        types.insert(def.name().to_string(), def);
    }
    // every type a field, argument or interface names must be in the artifact
    let known = |n: &str| types.contains_key(n) || is_builtin_scalar(n);
    for t in types.values() {
        let mut refs: Vec<(&str, &TypeRef)> = Vec::new();
        match t {
            TypeDef::Object { name, fields, .. } | TypeDef::Interface { name, fields, .. } => {
                for f in fields {
                    refs.push((name, &f.ty));
                    refs.extend(f.args.iter().map(|a| (name.as_str(), &a.ty)));
                }
            }
            TypeDef::Input { name, fields, .. } => {
                refs.extend(fields.iter().map(|a| (name.as_str(), &a.ty)))
            }
            _ => {}
        }
        for (owner, r) in refs {
            if !known(r.named_type()) {
                return Err(format!(
                    "gqlize: {owner} references unknown type \"{}\"",
                    r.named_type()
                ));
            }
        }
    }
    let mut schema = Schema {
        description: snapshot.description.clone(),
        query: snapshot.query.clone(),
        mutation: snapshot.mutation.clone(),
        subscription: snapshot.subscription.clone(),
        orphans: snapshot.orphans.clone(),
        types,
        directives: Vec::new(),
    };
    crate::gql::meta::install(&mut schema);
    schema
        .directives
        .extend(snapshot.directives.iter().map(|d| crate::ir::DirectiveDef {
            name: d.name.clone(),
            description: d.description.clone(),
            locations: d.locations.clone(),
            args: d.args.iter().map(input_of).collect(),
            repeatable: d.repeatable,
        }));
    if options.skip_validation {
        return Ok(schema);
    }
    crate::schema::check_schema(
        schema,
        "materialized",
        "The artifact and the definitions it is being materialized against have diverged. Rebuild it (`snapshot::build_artifact`), or set `skip_validation` to skip this check.",
    )
}

/// What to do when an artifact does not match the live definitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnMismatch {
    /// Refuse to load (the production default).
    #[default]
    Throw,
    /// Log and fall back to building the schema live.
    Rebuild,
    /// Log and load the artifact anyway.
    Warn,
}

#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    pub profiles: FingerprintOptions,
    pub on_mismatch: OnMismatch,
    /// Compare the artifact with the live definitions (default on).
    pub skip_staleness_check: bool,
}

/// Build options for [`build_artifact`].
#[derive(Debug, Clone, Default)]
pub struct BuildArtifactOptions {
    pub profiles: FingerprintOptions,
    /// Also write the printed SDL here.
    pub sdl: Option<std::path::PathBuf>,
    pub pretty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildArtifactResult {
    pub bytes: usize,
    pub gzip: bool,
    pub type_count: usize,
    pub field_count: usize,
    pub sdl_bytes: Option<usize>,
}

/// Write via a sibling temp file and a rename, so a reader never sees half
/// an artifact.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<usize> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(bytes.len())
}

/// gqlize `buildArtifact`: build the schema and write it as an artifact.
pub fn build_artifact(
    registry: &Registry,
    options: &SchemaOptions,
    out: &Path,
    opts: &BuildArtifactOptions,
) -> Result<BuildArtifactResult, String> {
    let schema = crate::build(registry, options);
    let snapshot = snapshot_schema(
        &schema,
        Some(fingerprint(registry, options, &opts.profiles)),
    );
    let json = if opts.pretty {
        serde_json::to_vec_pretty(&snapshot)
    } else {
        serde_json::to_vec(&snapshot)
    }
    .map_err(|e| e.to_string())?;
    // a `.gz` path gzips the artifact
    let gzip = out.extension().is_some_and(|e| e == "gz");
    let json = if gzip {
        use std::io::Write;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&json).map_err(|e| e.to_string())?;
        enc.finish().map_err(|e| e.to_string())?
    } else {
        json
    };
    let bytes = write_atomic(out, &json).map_err(|e| {
        format!(
            "gqlize: could not write schema artifact \"{}\": {e}",
            out.display()
        )
    })?;
    let field_count = snapshot
        .types
        .iter()
        .map(|t| match t {
            NamedTypeIr::Object { fields, .. } | NamedTypeIr::Interface { fields, .. } => {
                fields.len()
            }
            NamedTypeIr::Input { fields, .. } => fields.len(),
            _ => 0,
        })
        .sum();
    let sdl_bytes = match &opts.sdl {
        Some(p) => Some(
            write_atomic(p, schema.sdl().as_bytes())
                .map_err(|e| format!("gqlize: could not write \"{}\": {e}", p.display()))?,
        ),
        None => None,
    };
    Ok(BuildArtifactResult {
        bytes,
        gzip,
        type_count: snapshot.types.len(),
        field_count,
        sdl_bytes,
    })
}

/// gqlize `readSnapshot`.
pub fn read_snapshot(path: &Path) -> Result<SchemaSnapshot, String> {
    let mut bytes = std::fs::read(path).map_err(|e| {
        format!(
            "gqlize: could not read schema artifact \"{}\": {e}",
            path.display()
        )
    })?;
    // gzipped: by its magic bytes, so a renamed artifact still loads
    if bytes.starts_with(&[0x1f, 0x8b]) {
        use std::io::Read;
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&bytes[..])
            .read_to_end(&mut out)
            .map_err(|e| {
                format!(
                    "gqlize: schema artifact \"{}\" is not valid gzip: {e}",
                    path.display()
                )
            })?;
        bytes = out;
    }
    serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "gqlize: schema artifact \"{}\" is not valid JSON: {e}",
            path.display()
        )
    })
}

/// gqlize `loadSchema`: read an artifact and materialize it, checking it
/// against the live definitions first.
pub fn load_schema(
    path: &Path,
    registry: &Registry,
    options: &SchemaOptions,
    load: &LoadOptions,
) -> Result<Schema, String> {
    let snapshot = read_snapshot(path)?;
    if !load.skip_staleness_check {
        let live = fingerprint(registry, options, &load.profiles);
        let drift = compare_fingerprints(snapshot.fingerprint.as_ref(), Some(&live));
        if !drift.is_empty() {
            let message = format!(
                "gqlize: the schema artifact is stale — {} differ from the live definitions; rebuild it",
                describe_drift(&drift, snapshot.fingerprint.as_ref(), Some(&live))
            );
            match load.on_mismatch {
                OnMismatch::Throw => return Err(message),
                OnMismatch::Rebuild => {
                    tracing::warn!("{message}; building the schema live");
                    return Ok(crate::build(registry, options));
                }
                OnMismatch::Warn => tracing::warn!("{message}; loading it anyway"),
            }
        }
    }
    materialize_schema(&snapshot, options)
}

/// What [`check`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckReport {
    /// Fingerprint keys that differ.
    pub drift: Vec<String>,
    /// `strict`: the artifact's SDL is not the live one.
    pub sdl_differs: bool,
}

impl CheckReport {
    pub fn is_clean(&self) -> bool {
        self.drift.is_empty() && !self.sdl_differs
    }
}

/// gqlize `check`: the fingerprint compare, and with `strict` the artifact
/// materialized and its printed schema compared with a live build.
pub fn check(
    path: &Path,
    registry: &Registry,
    options: &SchemaOptions,
    profiles: &FingerprintOptions,
    strict: bool,
) -> Result<CheckReport, String> {
    let snapshot = read_snapshot(path)?;
    let live = fingerprint(registry, options, profiles);
    let mut report = CheckReport {
        drift: compare_fingerprints(snapshot.fingerprint.as_ref(), Some(&live)),
        sdl_differs: false,
    };
    if strict {
        let artifact = materialize_schema(&snapshot, options)?;
        report.sdl_differs =
            artifact.sorted().sdl() != crate::build(registry, options).sorted().sdl();
    }
    Ok(report)
}
