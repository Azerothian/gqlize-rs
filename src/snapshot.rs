//! Pre-built schema artifacts (gqlize `@azerothian/gqlize/snapshot`), in
//! gqlize's own format: an artifact `gqlize build` writes loads here, and one
//! this crate writes loads in gqlize.
//!
//! - [`snapshot_schema`] is gqlize `snapshotSchema`: the types the query and
//!   mutation roots reach (the relay `Node` interface and `options.extend`
//!   fields left out: both are rebuilt at load), each field's resolver as a
//!   binding by kind, enum internal values, scalar registry keys and the
//!   build ledger. [`materialize_schema`] is `materializeSchema`: the
//!   artifact's types back as an executable schema, with what an artifact
//!   never carries (`Node`, `extend` fields and the types only they reach,
//!   `options.root`) taken from the options, as gqlize takes them at load.
//! - [`fingerprint`] is gqlize `fingerprintDefinitions`, hash for hash, so a
//!   stale artifact can say *what* moved ([`compare_fingerprints`],
//!   [`describe_drift`]).
//! - [`build_artifact`] writes one to disk (atomically, optionally with an
//!   SDL sidecar), [`load_schema`] reads one and checks it against the live
//!   definitions (`on_mismatch`: throw / warn / rebuild), and [`check`] is
//!   `gqlize check`: the fingerprint compare, and with `strict` the printed
//!   schemas compared too (which also catches permission drift, the one
//!   thing a fingerprint cannot hash).

use std::path::Path;

use ormize::definition::{GqlType, MethodType};
use ormize::model::{capitalize, FieldMeta, Model, Registry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::ir::{EnumValue, Field, InputValue, TypeDef, TypeRef};
use crate::schema::{Resolve, Schema, SchemaOptions};

pub const SNAPSHOT_FORMAT_VERSION: u64 = 2;
pub const LEDGER_FORMAT_VERSION: u64 = 2;
pub const FINGERPRINT_FORMAT_VERSION: u32 = 1;
/// The gqlize release whose schema this crate generates (the pinned
/// reference), as artifacts record it.
pub const GQLIZE_VERSION: &str = "6.0.0";
/// The GraphQL semantics this crate implements (graphql-js).
pub const GRAPHQL_VERSION: &str = "17.0.2";
/// The adapter every model runs on, as gqlize names it in a fingerprint:
/// this crate implements gqlize's Sequelize adapter semantics.
pub const ADAPTER_NAME: &str = "SequelizeAdapter";

/// A digest of what shapes the schema, by bucket (gqlize `Fingerprint`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fingerprint {
    pub format_version: u32,
    pub gqlize_version: String,
    pub graphql_version: String,
    /// Which adapter serves each model.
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

/// gqlize `stableStringify`: JSON with object keys sorted and `null`-free
/// objects (an absent key and a `null` one hash alike).
pub fn stable_stringify(v: &Value) -> String {
    match v {
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(stable_stringify).collect::<Vec<_>>().join(",")
        ),
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().filter(|k| !o[*k].is_null()).collect();
            keys.sort();
            format!(
                "{{{}}}",
                keys.iter()
                    .map(|k| format!(
                        "{}:{}",
                        Value::String((*k).clone()),
                        stable_stringify(&o[*k])
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        other => other.to_string(),
    }
}

fn hash(v: &Value) -> String {
    let mut h = Sha256::new();
    h.update(stable_stringify(v).as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A map as JSON, or `null` (absent) when empty.
fn non_empty(m: &indexmap::IndexMap<String, String>) -> Value {
    if m.is_empty() {
        Value::Null
    } else {
        json!(m)
    }
}

/// gqlize `typeShape`: a type a declaration names, as its fingerprint sees
/// it. A model name is text; a GraphQL type is `{name}` when it is a named
/// type, and `{}` when wrapped (`Int!`, `[Task]`).
fn type_shape(t: Option<&MethodType>) -> Value {
    match t {
        None => Value::Null,
        Some(MethodType::Model(name)) => Value::String(name.clone()),
        Some(MethodType::Gql(g)) => gql_shape(g),
    }
}

fn gql_shape(g: &GqlType) -> Value {
    match crate::gql::meta::parse_type_ref(&g.sdl) {
        TypeRef::Named(n) => json!({ "name": n }),
        _ => json!({}),
    }
}

/// The GraphQL type gqlize's Sequelize adapter maps a column to, as a
/// fingerprint prints it (an enum with its values).
fn fingerprint_type(model: &str, f: &FieldMeta) -> String {
    let t = &f.data_type;
    match t.name.as_str() {
        "BOOLEAN" => "Boolean".into(),
        "FLOAT" | "REAL" | "DOUBLE" => "Float".into(),
        "DATE" | "NOW" => "GQLTDate".into(),
        "INTEGER" | "TINYINT" | "SMALLINT" | "MEDIUMINT" => "Int".into(),
        "JSON" | "JSONB" | "GEOMETRY" => "GQLTJson".into(),
        "BLOB" => "GQLTUpload".into(),
        "ENUM" => format!(
            "{}{}Enum<{}>",
            capitalize(model),
            capitalize(&f.name),
            t.args
                .iter()
                .filter_map(|v| v.as_str())
                .map(crate::schema::sanitize_enum_value)
                .collect::<Vec<_>>()
                .join(",")
        ),
        _ => "String".into(),
    }
}

#[doc(hidden)]
pub fn model_projection(registry: &Registry, options: &SchemaOptions) -> Value {
    let mut names: Vec<&String> = registry.models.keys().collect();
    names.sort();
    Value::Array(
        names
            .into_iter()
            .map(|name| model_entry(&registry.models[name], registry, options))
            .collect(),
    )
}

fn model_entry(m: &Model, registry: &Registry, options: &SchemaOptions) -> Value {
    let def = &m.definition;
    let mut fields: Vec<&FieldMeta> = m.fields.values().collect();
    fields.sort_by(|a, b| a.name.cmp(&b.name));
    let mut assocs: Vec<_> = m.associations.values().collect();
    assocs.sort_by(|a, b| a.name.cmp(&b.name));
    let mut ignore = def.ignore_fields.clone();
    ignore.sort();
    let comments = json!({
        "fields": non_empty(&def.comments.fields),
        "classMethods": non_empty(&def.comments.class_methods),
        "instanceMethods": non_empty(&def.comments.instance_methods),
    });
    let deprecations = json!({
        "fields": non_empty(&def.deprecations.fields),
        "classMethods": non_empty(&def.deprecations.class_methods),
        "instanceMethods": non_empty(&def.deprecations.instance_methods),
    });
    let present = |v: Value| {
        if v.as_object()
            .is_some_and(|o| o.values().any(|x| !x.is_null()))
        {
            v
        } else {
            Value::Null
        }
    };
    let mut overrides: Vec<(&String, _)> = def.overrides.iter().collect();
    overrides.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = json!({
        "name": m.name,
        "comment": def.comment,
        "comments": present(comments),
        "deprecated": def.deprecated,
        "deprecations": present(deprecations),
        "ignoreFields": ignore,
        "fields": fields.iter().map(|f| json!({
            "name": f.name,
            "type": fingerprint_type(&m.name, f),
            "allowNull": f.allow_null,
            "primaryKey": f.primary_key,
            "foreignKey": f.foreign_key,
            "foreignTarget": f.foreign_target,
            "description": f.description,
            "deprecated": f.deprecated,
            "hasResolve": false,
        })).collect::<Vec<_>>(),
        "associations": assocs.iter().map(|a| {
            let target = registry.model(&a.target);
            let target_pk = target.map(|t| t.primary_key.clone());
            let (source_key, target_key) = match a.kind {
                ormize::definition::RelationshipKind::BelongsTo => {
                    (Some(m.primary_key.clone()), Some(a.source_key.clone()))
                }
                ormize::definition::RelationshipKind::BelongsToMany => {
                    (Some(a.source_key.clone()), a.target_key.clone().or(target_pk))
                }
                _ => (Some(a.source_key.clone()), target_pk),
            };
            json!({
                "name": a.name,
                "target": a.target,
                "source": a.source,
                "associationType": a.kind.as_str(),
                "foreignKey": a.foreign_key,
                "targetKey": target_key,
                "sourceKey": source_key,
            })
        }).collect::<Vec<_>>(),
        "override": overrides.iter().map(|(field, o)| json!({
            "fieldName": field,
            "description": o.description,
            "type": o.type_.as_ref().map(gql_shape),
            "inputType": o.input_type.as_ref().map(gql_shape),
            "hasInput": m.methods.override_input.contains_key(*field),
            "hasOutput": m.methods.override_output.contains_key(*field),
        })).collect::<Vec<_>>(),
    });
    let mut expose = Map::new();
    for (group, targets) in [
        ("classMethods", &def.expose.class_methods),
        ("instanceMethods", &def.expose.instance_methods),
    ] {
        for (target, methods) in [("query", &targets.query), ("mutations", &targets.mutations)] {
            if methods.is_empty() {
                continue;
            }
            let mut names: Vec<&String> = methods.keys().collect();
            names.sort();
            expose.insert(
                format!("{group}.{target}"),
                Value::Array(
                    names
                        .into_iter()
                        .map(|n| {
                            let decl = &methods[n];
                            let mut args: Vec<_> = decl.args.iter().collect();
                            args.sort_by(|a, b| a.0.cmp(b.0));
                            json!({
                                "name": n,
                                "type": type_shape(decl.type_.as_ref()),
                                "args": args.iter().map(|(an, a)| json!({
                                    "name": an,
                                    "type": type_shape(Some(&a.type_)),
                                })).collect::<Vec<_>>(),
                            })
                        })
                        .collect(),
                ),
            );
        }
    }
    if !expose.is_empty() {
        out["expose"] = Value::Object(expose);
    }
    if ormize::csv::resolve_limits(options.csv.as_ref(), def.csv.as_ref()).is_some() {
        out["csv"] = Value::Bool(true);
    }
    out
}

/// gqlize `fingerprintDefinitions`.
pub fn fingerprint(
    registry: &Registry,
    options: &SchemaOptions,
    profiles: &FingerprintOptions,
) -> Fingerprint {
    let adapters: Map<String, Value> = registry
        .models
        .keys()
        .map(|n| (n.clone(), Value::from(ADAPTER_NAME)))
        .collect();
    let shape = json!({
        "subscriptions": !options.extend_subscription.is_empty(),
        "id": options.id.is_some(),
        "idCarriesType": options.id.as_ref().is_none_or(|c| c.carries_type()),
        "cursor": options.cursor.is_some(),
    });
    Fingerprint {
        format_version: FINGERPRINT_FORMAT_VERSION,
        gqlize_version: GQLIZE_VERSION.to_string(),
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

// ----- the artifact -----------------------------------------------------------

/// A gqlize `SchemaSnapshot`, as JSON (gqlize's key order kept, so it
/// serializes byte for byte as gqlize writes it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SchemaSnapshot(pub Value);

impl SchemaSnapshot {
    pub fn format_version(&self) -> u64 {
        self.0["formatVersion"].as_u64().unwrap_or(0)
    }
    pub fn fingerprint(&self) -> Option<Fingerprint> {
        self.0
            .get("fingerprint")
            .and_then(|f| serde_json::from_value(f.clone()).ok())
    }
    /// The named types, in the schema's type-map order.
    pub fn types(&self) -> &[Value] {
        self.0["types"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or(&[])
    }
}

/// gqlize's scalar registry: the scalars an artifact may name, by key.
const SCALAR_KEYS: &[&str] = &["GQLTBigInt", "GQLTDate", "IP", "GQLTJson", "GQLTUpload"];

fn is_builtin_scalar(name: &str) -> bool {
    matches!(name, "String" | "Int" | "Float" | "Boolean" | "ID")
}

/// A resolver as gqlize's binding descriptor (`None`: graphql's default
/// property resolver, or a binding gqlize never serializes).
fn binding(owner: &str, f: &Field<Resolve>, registry: &Registry) -> Option<Value> {
    Some(match &f.resolve {
        Resolve::Container => json!({ "kind": "container" }),
        Resolve::Node => json!({ "kind": "nodeField" }),
        Resolve::Connection {
            name,
            model,
            parent,
        } => {
            let data = match parent {
                None => json!({ "source": "findAll", "defName": model }),
                Some((parent, rel)) => json!({
                    "source": "manyRelationship",
                    "defName": model,
                    "parentDefName": parent,
                    "relName": rel,
                }),
            };
            json!({ "kind": "connection", "connectionName": name, "targetDefName": model, "data": data })
        }
        Resolve::GlobalId { field, type_name } => {
            let mut b = json!({ "kind": "globalId", "defName": owner, "fieldName": field });
            if !type_name.is_empty() {
                b["typeName"] = json!(type_name);
            }
            b["nullable"] = json!(!matches!(f.ty, TypeRef::NonNull(_)));
            b
        }
        Resolve::Single {
            model,
            relationship,
        } => {
            let target = registry
                .model(model)
                .and_then(|m| m.associations.get(relationship))
                .map(|a| a.target.clone())
                .unwrap_or_default();
            json!({ "kind": "singleRelationship", "defName": model, "relName": relationship, "targetDefName": target })
        }
        Resolve::MutationModel { model } => json!({ "kind": "mutationModel", "defName": model }),
        Resolve::ClassMethod {
            model,
            target,
            method,
        } => {
            json!({ "kind": "classMethod", "defName": model, "methodName": method, "target": target })
        }
        Resolve::InstanceMethod { model, method } => {
            json!({ "kind": "instanceMethod", "defName": model, "methodName": method })
        }
        Resolve::OverrideOutput { model, field } => {
            json!({ "kind": "overrideOutput", "defName": model, "fieldName": field })
        }
        Resolve::ConnectionCsv => {
            let model = owner.strip_suffix("List").unwrap_or(owner);
            json!({ "kind": "connectionCsv", "defName": model })
        }
        Resolve::CsvImport => json!({ "kind": "csvImport" }),
        Resolve::ConnectionPart(_)
        | Resolve::Column { .. }
        | Resolve::Interface
        | Resolve::Introspection { .. }
        | Resolve::JsonField
        | Resolve::Extend(_)
        | Resolve::Subscription(_) => return None,
    })
}

/// Fields an artifact leaves out: `options.extend` (and a subscription's).
fn unserialized(r: &Resolve) -> bool {
    matches!(r, Resolve::Extend(_) | Resolve::Subscription(_))
}

/// The relay `Node` interface's name: what the query root's `node` field
/// returns.
fn node_interface(schema: &Schema) -> Option<String> {
    match schema.types.get(&schema.query) {
        Some(TypeDef::Object { fields, .. }) => fields
            .iter()
            .find(|f| matches!(f.resolve, Resolve::Node))
            .map(|f| f.ty.named_type().to_string()),
        _ => None,
    }
    .or_else(|| schema.types.contains_key("Node").then(|| "Node".into()))
}

/// gqlize `collectSnapshotTypes`: the named types the query and mutation
/// roots reach (not through `extend` fields), in the schema's type-map
/// order; introspection types, the built-in scalars and `Node` are left out.
fn snapshot_types<'s>(schema: &'s Schema) -> Vec<&'s TypeDef<Resolve>> {
    let node = node_interface(schema);
    let boundary = |name: &str| {
        name.starts_with("__") || is_builtin_scalar(name) || Some(name) == node.as_deref()
    };
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut pending: Vec<&str> = Vec::new();
    for root in [Some(&schema.query), schema.mutation.as_ref()]
        .into_iter()
        .flatten()
    {
        if seen.insert(root.clone()) {
            pending.push(root);
        }
    }
    while let Some(name) = pending.pop() {
        let mut queue: Vec<&str> = Vec::new();
        let mut visit = |t: &'s str, queue: &mut Vec<&'s str>| {
            if !boundary(t) && seen.insert(t.to_string()) {
                queue.push(t);
            }
        };
        match schema.types.get(name) {
            Some(TypeDef::Object {
                interfaces, fields, ..
            }) => {
                for i in interfaces {
                    visit(i, &mut queue);
                }
                for f in fields {
                    if unserialized(&f.resolve) {
                        continue;
                    }
                    visit(f.ty.named_type(), &mut queue);
                    for a in &f.args {
                        visit(a.ty.named_type(), &mut queue);
                    }
                }
            }
            Some(TypeDef::Interface { fields, .. }) => {
                for f in fields {
                    visit(f.ty.named_type(), &mut queue);
                    for a in &f.args {
                        visit(a.ty.named_type(), &mut queue);
                    }
                }
            }
            Some(TypeDef::Input { fields, .. }) => {
                for f in fields {
                    visit(f.ty.named_type(), &mut queue);
                }
            }
            _ => {}
        }
        pending.extend(queue.into_iter().rev());
    }
    crate::gql::introspection::type_map(schema)
        .into_iter()
        .filter(|n| seen.contains(*n))
        .filter_map(|n| schema.types.get(n))
        .collect()
}

fn input_value_ir(v: &InputValue) -> Value {
    let mut o = json!({ "name": v.name, "type": v.ty.to_string() });
    if let Some(d) = &v.description {
        o["description"] = json!(d);
    }
    if let Some(d) = &v.deprecation {
        o["deprecationReason"] = json!(d);
    }
    if let Some(d) = &v.default {
        o["defaultLiteral"] = json!(d);
    }
    o
}

fn fields_ir(owner: &str, fields: &[Field<Resolve>], registry: &Registry) -> Value {
    Value::Array(
        fields
            .iter()
            .filter(|f| !unserialized(&f.resolve))
            .map(|f| {
                let mut o = json!({ "name": f.name, "type": f.ty.to_string() });
                if let Some(d) = &f.description {
                    o["description"] = json!(d);
                }
                if let Some(d) = &f.deprecation {
                    o["deprecationReason"] = json!(d);
                }
                if !f.args.is_empty() {
                    o["args"] = Value::Array(f.args.iter().map(input_value_ir).collect());
                }
                if let Some(b) = binding(owner, f, registry) {
                    o["binding"] = b;
                }
                o
            })
            .collect(),
    )
}

/// gqlize `snapshotSchema`. `registry` is what the schema was built from
/// (the ledger's relay model map follows its order).
pub fn snapshot_schema(
    schema: &Schema,
    registry: &Registry,
    fingerprint: Option<Fingerprint>,
) -> Result<SchemaSnapshot, String> {
    let types = snapshot_types(schema);
    let present: std::collections::HashSet<&str> = types.iter().map(|t| t.name()).collect();
    let mut model_types: Vec<String> = Vec::new();
    for name in registry.models.keys() {
        if present.contains(name.as_str()) {
            model_types.push(name.clone());
            model_types.push(format!("{name}[]"));
        }
    }
    let mut scalars = Map::new();
    let mut ir = Vec::with_capacity(types.len());
    for t in types {
        let mut o = Map::new();
        let desc = |o: &mut Map<String, Value>, d: &Option<String>| {
            if let Some(d) = d {
                o.insert("description".into(), json!(d));
            }
        };
        match t {
            TypeDef::Object {
                name,
                description,
                interfaces,
                fields,
            } => {
                o.insert("kind".into(), json!("object"));
                o.insert("name".into(), json!(name));
                desc(&mut o, description);
                if !interfaces.is_empty() {
                    o.insert("interfaces".into(), json!(interfaces));
                }
                o.insert("fields".into(), fields_ir(name, fields, registry));
                if model_types.contains(name) {
                    o.insert("model".into(), json!({ "defName": name }));
                }
            }
            TypeDef::Interface {
                name,
                description,
                fields,
            } => {
                o.insert("kind".into(), json!("interface"));
                o.insert("name".into(), json!(name));
                desc(&mut o, description);
                o.insert("fields".into(), fields_ir(name, fields, registry));
            }
            TypeDef::Enum {
                name,
                description,
                values,
            } => {
                o.insert("kind".into(), json!("enum"));
                o.insert("name".into(), json!(name));
                desc(&mut o, description);
                o.insert(
                    "values".into(),
                    Value::Array(
                        values
                            .iter()
                            .map(|v| {
                                let mut e = json!({ "name": v.name });
                                if let Some(d) = &v.description {
                                    e["description"] = json!(d);
                                }
                                if let Some(d) = &v.deprecation {
                                    e["deprecationReason"] = json!(d);
                                }
                                if let Some(x) = &v.value {
                                    e["value"] = x.clone();
                                }
                                e
                            })
                            .collect(),
                    ),
                );
            }
            TypeDef::Input {
                name,
                description,
                fields,
                one_of,
            } => {
                o.insert("kind".into(), json!("input"));
                o.insert("name".into(), json!(name));
                desc(&mut o, description);
                o.insert(
                    "fields".into(),
                    Value::Array(fields.iter().map(input_value_ir).collect()),
                );
                if *one_of {
                    o.insert("isOneOf".into(), json!(true));
                }
            }
            TypeDef::Scalar { name, description } => {
                if !SCALAR_KEYS.contains(&name.as_str()) {
                    return Err(format!(
                        "gqlize: scalar \"{name}\" is not in the scalar registry. Scalar coercion is code and cannot be serialised — pass it via `scalars` to both snapshotSchema and materializeSchema (snapshotSchema is the end that failed)."
                    ));
                }
                scalars.insert(name.clone(), json!(name));
                o.insert("kind".into(), json!("scalar"));
                o.insert("name".into(), json!(name));
                desc(&mut o, description);
                o.insert("registryKey".into(), json!(name));
            }
        }
        ir.push(Value::Object(o));
    }
    let mut out = Map::new();
    out.insert("formatVersion".into(), json!(SNAPSHOT_FORMAT_VERSION));
    if let Some(fp) = fingerprint {
        out.insert(
            "fingerprint".into(),
            serde_json::to_value(fp).map_err(|e| e.to_string())?,
        );
    }
    if let Some(d) = &schema.description {
        out.insert("description".into(), json!(d));
    }
    out.insert("query".into(), json!(schema.query));
    if let Some(m) = &schema.mutation {
        out.insert("mutation".into(), json!(m));
    }
    out.insert("types".into(), Value::Array(ir));
    out.insert(
        "ledger".into(),
        json!({
            "formatVersion": LEDGER_FORMAT_VERSION,
            "modelTypes": model_types,
            "externalTypes": {},
            "extendFields": {
                "query": extend_field_names(schema, Some(&schema.query)),
                "mutation": extend_field_names(schema, schema.mutation.as_ref()),
            },
            "scalars": scalars,
        }),
    );
    Ok(SchemaSnapshot(Value::Object(out)))
}

/// The `extend` fields a root holds (those that survived the permission
/// gate), in order.
fn extend_field_names(schema: &Schema, root: Option<&String>) -> Vec<String> {
    match root.and_then(|r| schema.types.get(r)) {
        Some(TypeDef::Object { fields, .. }) => fields
            .iter()
            .filter(|f| matches!(f.resolve, Resolve::Extend(_)))
            .map(|f| f.name.clone())
            .collect(),
        _ => vec![],
    }
}

fn input_of(v: &Value) -> Result<InputValue, String> {
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    Ok(InputValue {
        name: s("name").ok_or("gqlize: artifact input value without a name")?,
        description: s("description"),
        ty: crate::gql::meta::parse_type_ref(&s("type").unwrap_or_default()),
        deprecation: s("deprecationReason"),
        default: s("defaultLiteral"),
    })
}

/// A binding back as a resolver (`None`: no binding).
fn unbind(b: &Value) -> Result<Option<Resolve>, String> {
    let s = |k: &str| {
        b.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let kind = match b.get("kind").and_then(|k| k.as_str()) {
        None => return Ok(None),
        Some(k) => k,
    };
    Ok(Some(match kind {
        "container" => Resolve::Container,
        "nodeField" => Resolve::Node,
        "connection" => {
            let data = &b["data"];
            let d = |k: &str| {
                data.get(k)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            Resolve::Connection {
                name: s("connectionName"),
                model: s("targetDefName"),
                parent: match data.get("source").and_then(|v| v.as_str()) {
                    Some("manyRelationship") => Some((d("parentDefName"), d("relName"))),
                    _ => None,
                },
            }
        }
        "globalId" => Resolve::GlobalId {
            field: s("fieldName"),
            type_name: s("typeName"),
        },
        "singleRelationship" => Resolve::Single {
            model: s("defName"),
            relationship: s("relName"),
        },
        "mutationModel" => Resolve::MutationModel {
            model: s("defName"),
        },
        "classMethod" => Resolve::ClassMethod {
            model: s("defName"),
            target: s("target"),
            method: s("methodName"),
        },
        "instanceMethod" => Resolve::InstanceMethod {
            model: s("defName"),
            method: s("methodName"),
        },
        "overrideOutput" => Resolve::OverrideOutput {
            model: s("defName"),
            field: s("fieldName"),
        },
        "connectionCsv" => Resolve::ConnectionCsv,
        "csvImport" => Resolve::CsvImport,
        other => return Err(format!("gqlize: unknown binding kind \"{other}\"")),
    }))
}

/// gqlize `requireExtendFields`: every `extend` field the build recorded
/// must be supplied again at load (they carry live resolvers).
fn require_extend_fields(ledger: &Value, options: &SchemaOptions) -> Result<(), String> {
    let mut missing = Vec::new();
    for (target, map, root) in [
        ("query", &options.extend_query, &options.root_query),
        ("mutation", &options.extend_mutation, &options.root_mutation),
    ] {
        // a replaced root's own fields come with it
        let replaced = |key: &str| match root {
            Some(TypeDef::Object { fields, .. }) => fields.iter().any(|f| f.name == key),
            _ => false,
        };
        for key in ledger["extendFields"][target]
            .as_array()
            .into_iter()
            .flatten()
        {
            let key = key.as_str().unwrap_or_default();
            if !map.contains_key(key) && !replaced(key) {
                missing.push(format!("extend.{target}.{key}"));
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let supplied: Vec<String> = options
        .extend_query
        .keys()
        .map(|k| format!("extend.query.{k}"))
        .chain(
            options
                .extend_mutation
                .keys()
                .map(|k| format!("extend.mutation.{k}")),
        )
        .collect();
    Err(format!(
        "gqlize: the artifact was built with {}, which the load-time options do not supply ({}). `extend` fields carry live resolvers and are never serialized — pass the same `extend` to `loadSchema`/`materializeSchema` as you passed to `createSchema`, or supply them from `extendFactory`.",
        missing.join(", "),
        if supplied.is_empty() {
            "no extend fields were passed".to_string()
        } else {
            format!("got {}", supplied.join(", "))
        }
    ))
}

/// gqlize `materializeSchema`: the artifact's types as an executable schema.
/// What an artifact never carries comes from `registry` and `options`, as
/// gqlize rebuilds it at load: the relay `Node` interface, `options.extend`
/// fields (and the types only they reach), and `options.root`. A field
/// without a binding resolves as graphql's default resolver does (a
/// column, a connection's part).
pub fn materialize_schema(
    snapshot: &SchemaSnapshot,
    registry: &Registry,
    options: &SchemaOptions,
) -> Result<Schema, String> {
    if snapshot.format_version() != SNAPSHOT_FORMAT_VERSION {
        return Err(format!(
            "gqlize: schema artifact format {} is not the supported {SNAPSHOT_FORMAT_VERSION}; rebuild it",
            snapshot.format_version()
        ));
    }
    require_extend_fields(&snapshot.0["ledger"], options)?;
    let live = crate::build(registry, options);
    let live_field = |t: &str, f: &str| -> Option<Resolve> {
        match live.types.get(t) {
            Some(TypeDef::Object { fields, .. }) | Some(TypeDef::Interface { fields, .. }) => {
                fields
                    .iter()
                    .find(|x| x.name == f)
                    .map(|x| x.resolve.clone())
            }
            _ => None,
        }
    };
    let mut types = crate::ir::TypeMap::default();
    for t in snapshot.types() {
        let s = |k: &str| t.get(k).and_then(|x| x.as_str()).map(str::to_string);
        let name = s("name").ok_or("gqlize: artifact type without a name")?;
        let description = s("description");
        let fields = |owner: &str| -> Result<Vec<Field<Resolve>>, String> {
            let mut out = Vec::new();
            for f in t["fields"].as_array().into_iter().flatten() {
                let fname = f["name"].as_str().unwrap_or_default().to_string();
                let resolve = match unbind(&f["binding"])? {
                    Some(r) => r,
                    None => live_field(owner, &fname).unwrap_or(Resolve::Column {
                        field: fname.clone(),
                    }),
                };
                out.push(Field {
                    name: fname,
                    description: f["description"].as_str().map(str::to_string),
                    args: f["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(input_of)
                        .collect::<Result<_, _>>()?,
                    ty: crate::gql::meta::parse_type_ref(f["type"].as_str().unwrap_or_default()),
                    deprecation: f["deprecationReason"].as_str().map(str::to_string),
                    resolve,
                });
            }
            // the fields an artifact leaves out (`extend`), as the live
            // build has them
            if let Some(TypeDef::Object { fields: lf, .. }) = live.types.get(owner) {
                out.extend(lf.iter().filter(|x| unserialized(&x.resolve)).cloned());
            }
            Ok(out)
        };
        let def = match t["kind"].as_str().unwrap_or_default() {
            "object" => TypeDef::Object {
                description,
                interfaces: t["interfaces"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i.as_str().map(str::to_string))
                    .collect(),
                fields: fields(&name)?,
                name,
            },
            "interface" => TypeDef::Interface {
                description,
                fields: fields(&name)?,
                name,
            },
            "input" => TypeDef::Input {
                one_of: t["isOneOf"].as_bool().unwrap_or(false),
                description,
                fields: t["fields"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(input_of)
                    .collect::<Result<_, _>>()?,
                name,
            },
            "enum" => TypeDef::Enum {
                description,
                values: t["values"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| EnumValue {
                        name: v["name"].as_str().unwrap_or_default().to_string(),
                        description: v["description"].as_str().map(str::to_string),
                        deprecation: v["deprecationReason"].as_str().map(str::to_string),
                        value: v.get("value").cloned(),
                    })
                    .collect(),
                name,
            },
            "scalar" => {
                let key = s("registryKey").unwrap_or_default();
                if !SCALAR_KEYS.contains(&key.as_str()) {
                    return Err(format!(
                        "gqlize: scalar \"{name}\" is not in the scalar registry. Scalar coercion is code and cannot be serialised — pass it via `scalars` to both snapshotSchema and materializeSchema (materializeSchema is the end that failed)."
                    ));
                }
                TypeDef::Scalar { name, description }
            }
            other => return Err(format!("gqlize: cannot materialize a \"{other}\" type")),
        };
        types.insert(def.name().to_string(), def);
    }
    // what the artifact leaves out: `Node`, the types only `extend` fields
    // reach, `options.root`'s types (from the live build)
    for (name, def) in &live.types {
        if !types.contains_key(name) {
            types.insert(name.clone(), def.clone());
        }
    }
    // every type a field, argument or interface names must be there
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
    let schema = Schema {
        runtime: live.runtime.clone(),
        description: snapshot.0["description"]
            .as_str()
            .map(str::to_string)
            .or(live.description.clone()),
        query: snapshot.0["query"]
            .as_str()
            .map(str::to_string)
            .unwrap_or(live.query.clone()),
        mutation: snapshot.0["mutation"].as_str().map(str::to_string),
        subscription: live.subscription.clone(),
        orphans: live.orphans.clone(),
        types,
        directives: live.directives.clone(),
    };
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
    // gqlize `createSchema`, validation included (unless `skip_validation`)
    let schema = crate::try_build(registry, options)?;
    let snapshot = snapshot_schema(
        &schema,
        registry,
        Some(fingerprint(registry, options, &opts.profiles)),
    )?;
    // `JSON.stringify(artifact, null, pretty ? 2 : undefined)`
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
    // gqlize `countFields`: fields, else enum values
    let field_count = snapshot
        .types()
        .iter()
        .map(|t| {
            t["fields"]
                .as_array()
                .map(|f| f.len())
                .filter(|n| *n > 0)
                .or_else(|| t["values"].as_array().map(|v| v.len()))
                .unwrap_or(0)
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
        type_count: snapshot.types().len(),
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
        let artifact = snapshot.fingerprint();
        let drift = compare_fingerprints(artifact.as_ref(), Some(&live));
        if !drift.is_empty() {
            let message = format!(
                "gqlize: the schema artifact is stale — {} differ from the live definitions; rebuild it",
                describe_drift(&drift, artifact.as_ref(), Some(&live))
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
    materialize_schema(&snapshot, registry, options)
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
        drift: compare_fingerprints(snapshot.fingerprint().as_ref(), Some(&live)),
        sdl_differs: false,
    };
    if strict {
        let artifact = materialize_schema(&snapshot, registry, options)?;
        report.sdl_differs =
            artifact.sorted().sdl() != crate::build(registry, options).sorted().sdl();
    }
    Ok(report)
}
