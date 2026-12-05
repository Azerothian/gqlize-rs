//! Builds the schema from the models, as gqlize's `createSchemaObjects` does:
//! the same type names, field and argument order, and descriptions.
//!
//! Each builder names the gqlize source it follows (gqlize `1da6332`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use indexmap::IndexMap;

use crate::ir::{EnumValue, Field, InputValue, SchemaIr, TypeDef, TypeRef};
use ormize::definition::{DataType, RelationshipKind};
use ormize::model::{capitalize, Association, Model, Registry};
use ormize::permission::{Gates, MutationKind, Permission};

/// What resolves a field. The executor reads it; the printer ignores it.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolve {
    /// `RootQuery.models`, `Mutation.models`: an object to hang fields off.
    Container,
    /// `RootQuery.node(id)`.
    Node,
    /// A model connection: the root list (`parent: None`) or a hasMany list.
    Connection {
        name: String,
        model: String,
        parent: Option<(String, String)>,
    },
    /// `pageInfo`, `total`, `edges` on a connection; `node`, `cursor` on an edge;
    /// the four `PageInfo` fields.
    ConnectionPart(&'static str),
    /// A primary or foreign key, as a global id of `type_name`.
    GlobalId { field: String, type_name: String },
    /// A plain column.
    Column { field: String },
    /// A `belongsTo` / `hasOne` relationship.
    Single { model: String, relationship: String },
    /// `MutationModels.<Model>`.
    MutationModel { model: String },
    /// `Node.id` (the interface field: never resolved itself).
    Interface,
    /// A field of an introspection type (`__Type.name`, ...).
    Introspection { type_name: String, field: String },
    /// An exposed class method (`target`: `query` / `mutations`).
    ClassMethod {
        model: String,
        target: String,
        method: String,
    },
    /// An exposed instance method on a model row.
    InstanceMethod { model: String, method: String },
    /// An `options.extend` field.
    Extend(ExtendFn),
    /// A field whose `override.output` produces the value.
    OverrideOutput { model: String, field: String },
    /// A root list connection's `csv`: the page as CSV text.
    ConnectionCsv,
    /// `Mutation.csvImport`.
    CsvImport,
    /// A field of a plain result object (`GQLTCsvImportResult.files`): the
    /// value under the field's name.
    JsonField,
    /// A `Subscription` root field: its source stream (see
    /// [`SubscriptionField`]); each event resolves it.
    Subscription(SubscribeFn),
}

pub type Schema = SchemaIr<Resolve>;
type F = Field<Resolve>;

/// Builder options (gqlize's `createSchema` options, the subset supported).
#[derive(Clone, Default)]
pub struct SchemaOptions {
    /// gqlize's `options.permission`: build-time gates decide which schema
    /// elements exist (see `ormize::permission`).
    pub permission: Option<Arc<dyn Permission>>,
    /// gqlize's `options.extend.query`: extra `RootQuery` fields.
    pub extend_query: IndexMap<String, ExtendField>,
    /// gqlize's `options.extend.mutation`: extra `Mutation` fields.
    pub extend_mutation: IndexMap<String, ExtendField>,
    /// gqlize's `options.root.subscription`: the `Subscription` root's
    /// fields (none: no subscription root).
    pub extend_subscription: IndexMap<String, SubscriptionField>,
    /// gqlize's `options.root.types`: extra named types the schema holds
    /// whether or not a field reaches them. An object type's fields read
    /// the plain JSON a resolver returns ([`Resolve::JsonField`]).
    pub types: Vec<crate::ir::TypeDef<Resolve>>,
    /// gqlize's `options.root.query` / `.mutation`: a root type of the
    /// caller's own in place of the generated one (its fields resolve with
    /// [`Resolve::Extend`], or read plain JSON with [`Resolve::JsonField`]).
    pub root_query: Option<crate::ir::TypeDef<Resolve>>,
    pub root_mutation: Option<crate::ir::TypeDef<Resolve>>,
    /// gqlize's `options.root.description`: the schema's description.
    pub description: Option<String>,
    /// gqlize's `options.root.directives`: directive definitions beside the
    /// specified ones (printed, introspected and validated; graphql-js gives
    /// a custom directive no execution behaviour, nor does this).
    pub directives: Vec<crate::ir::DirectiveDef>,
    /// gqlize's `options.id` (default: relay global ids).
    pub id: Option<Arc<dyn crate::codec::IdCodec>>,
    /// gqlize's `options.cursor` (default: relay cursors).
    pub cursor: Option<Arc<dyn crate::codec::CursorCodec>>,
    /// gqlize's `options.csv`: CSV export and uploads, under these limits
    /// (a model's own `csv` opts out or overrides them).
    pub csv: Option<ormize::csv::CsvLimits>,
    /// gqlize's `options.validate: false`: skip [`try_build`]'s check of the
    /// built schema.
    pub skip_validation: bool,
}

/// The part of a schema's [`SchemaOptions`] that matters at run time: the
/// permission bag (run-time gates and row scopes), the id and cursor codecs
/// and the CSV limits. Every schema carries the ones it was built with
/// ([`crate::ir::SchemaIr::runtime`]), and [`crate::exec::Executor::new`] runs
/// its engine under them, so an engine can never serve a schema under other
/// options than the schema's own.
#[derive(Clone, Default)]
pub struct Runtime {
    pub permission: Option<Arc<dyn Permission>>,
    pub id: Option<Arc<dyn crate::codec::IdCodec>>,
    pub cursor: Option<Arc<dyn crate::codec::CursorCodec>>,
    pub csv: Option<ormize::csv::CsvLimits>,
}

impl Runtime {
    /// The run-time part of `options`.
    pub fn of(options: &SchemaOptions) -> Self {
        Runtime {
            permission: options.permission.clone(),
            id: options.id.clone(),
            cursor: options.cursor.clone(),
            csv: options.csv,
        }
    }
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("permission", &self.permission.is_some())
            .field("id", &self.id.is_some())
            .field("cursor", &self.cursor.is_some())
            .field("csv", &self.csv)
            .finish()
    }
}

/// What an `extend` resolver is called with.
pub struct ExtendCall {
    pub args: serde_json::Map<String, serde_json::Value>,
    pub context: serde_json::Value,
    /// The engine's SeaORM connection, when it runs on one.
    pub conn: Option<sea_orm::DatabaseConnection>,
    /// The engine's ormize adapter connection (for ormize readers and writers).
    pub pool: ormize::adapter::Pool,
    pub registry: Arc<Registry>,
}

type ExtendFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value, String>> + Send>>;

/// An `extend` field's resolver (compared by identity).
#[derive(Clone)]
pub struct ExtendFn(pub Arc<dyn Fn(ExtendCall) -> ExtendFuture + Send + Sync>);

impl std::fmt::Debug for ExtendFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExtendFn")
    }
}

impl PartialEq for ExtendFn {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// One `options.extend` field: its type and arguments in SDL (`"[Task]"`,
/// `"Int!"`), and its resolver; an `Err` is a field error.
#[derive(Clone)]
pub struct ExtendField {
    pub ty: String,
    pub args: Vec<(String, String)>,
    pub description: Option<String>,
    pub resolve: ExtendFn,
    /// Types the field's signature names (a graphql-js type object the
    /// field carries): in the schema where traversal reaches them, unlike
    /// `options.types`, which come first.
    pub types: Vec<crate::ir::TypeDef<Resolve>>,
}

impl ExtendField {
    pub fn new<F, Fut>(ty: &str, resolve: F) -> Self
    where
        F: Fn(ExtendCall) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<serde_json::Value, String>> + Send + 'static,
    {
        ExtendField {
            ty: ty.to_string(),
            args: Vec::new(),
            description: None,
            resolve: ExtendFn(Arc::new(move |c| Box::pin(resolve(c)))),
            types: Vec::new(),
        }
    }
    /// A type the field's type or arguments name.
    pub fn with_type(mut self, t: crate::ir::TypeDef<Resolve>) -> Self {
        self.types.push(t);
        self
    }
    pub fn arg(mut self, name: &str, ty: &str) -> Self {
        self.args.push((name.to_string(), ty.to_string()));
        self
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
}

/// A subscription's source stream: each item is one event (or an error,
/// which ends the subscription).
pub type EventStream =
    std::pin::Pin<Box<dyn futures_core::Stream<Item = Result<serde_json::Value, String>> + Send>>;

type SubscribeFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<EventStream, String>> + Send>>;

/// A subscription field's `subscribe` (compared by identity).
#[derive(Clone)]
pub struct SubscribeFn(pub Arc<dyn Fn(ExtendCall) -> SubscribeFuture + Send + Sync>);

impl std::fmt::Debug for SubscribeFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SubscribeFn")
    }
}

impl PartialEq for SubscribeFn {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// One `Subscription` field: its type and arguments in SDL, and `subscribe`,
/// which opens the source stream. Each event is the root value the field is
/// resolved against, as graphql-js's default resolver does: the field's value
/// is the event's property of the field's name (`{"noteAdded": {...}}`).
#[derive(Clone)]
pub struct SubscriptionField {
    pub ty: String,
    pub args: Vec<(String, String)>,
    pub description: Option<String>,
    pub subscribe: SubscribeFn,
}

impl SubscriptionField {
    pub fn new<F, Fut>(ty: &str, subscribe: F) -> Self
    where
        F: Fn(ExtendCall) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<EventStream, String>> + Send + 'static,
    {
        SubscriptionField {
            ty: ty.to_string(),
            args: Vec::new(),
            description: None,
            subscribe: SubscribeFn(Arc::new(move |c| Box::pin(subscribe(c)))),
        }
    }
    pub fn arg(mut self, name: &str, ty: &str) -> Self {
        self.args.push((name.to_string(), ty.to_string()));
        self
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
}

/// An object type for `SchemaOptions::types` / an `extend` field's result:
/// its fields (name, SDL type) read the plain JSON object a resolver returns.
pub fn json_object_type(name: &str, fields: &[(&str, &str)]) -> crate::ir::TypeDef<Resolve> {
    crate::ir::TypeDef::Object {
        name: name.to_string(),
        description: None,
        interfaces: vec![],
        fields: fields
            .iter()
            .map(|(n, t)| field(n, crate::gql::meta::parse_type_ref(t), Resolve::JsonField))
            .collect(),
    }
}

impl std::fmt::Debug for SchemaOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SchemaOptions")
            .field("permission", &self.permission.is_some())
            .finish()
    }
}

/// What to do about an invalid schema, by where it came from.
pub(crate) const BUILD_ADVICE: &str = "Most often this is a type written into `options.extend` or a definition's `override` / `expose` block. Set `skip_validation` to skip this check.";

/// gqlize `createSchema` with `assertSchemaValid`: the schema, or why graphql
/// would refuse it, named at build time rather than on every request.
pub fn try_build(registry: &Registry, options: &SchemaOptions) -> Result<Schema, String> {
    let schema = build(registry, options);
    if options.skip_validation {
        return Ok(schema);
    }
    check_schema(schema, "generated", BUILD_ADVICE)
}

pub(crate) fn check_schema(schema: Schema, origin: &str, advice: &str) -> Result<Schema, String> {
    let errors = validate_schema(&schema);
    if errors.is_empty() {
        return Ok(schema);
    }
    let detail = errors
        .iter()
        .map(|e| format!("  - {e}"))
        .collect::<Vec<_>>()
        .join("\n");
    Err(format!(
        "gqlize: the {origin} schema is not a valid GraphQL schema:\n{detail}\n{advice}"
    ))
}

fn name_error(name: &str) -> Option<String> {
    if name.starts_with("__") {
        return Some(format!(
            "Name \"{name}\" must not begin with \"__\", which is reserved by GraphQL introspection."
        ));
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_ascii_alphabetic() => {}
        _ => {
            return Some(format!(
                "Names must start with [_a-zA-Z] but \"{name}\" does not."
            ))
        }
    }
    if !chars.all(|c| c == '_' || c.is_ascii_alphanumeric()) {
        return Some(format!(
            "Names must only contain [_a-zA-Z0-9] but \"{name}\" does not."
        ));
    }
    None
}

/// graphql-js `validateSchema`, for what this crate's schemas can get wrong:
/// root types, names, empty types, unknown types, and input / output
/// positions.
pub fn validate_schema(schema: &Schema) -> Vec<String> {
    let mut errors = Vec::new();
    let kind = |n: &str| schema.types.get(n);
    match kind(&schema.query) {
        None => errors.push("Query root type must be provided.".to_string()),
        Some(TypeDef::Object { .. }) => {}
        Some(_) => errors.push(format!(
            "Query root type must be Object type, it cannot be {}.",
            schema.query
        )),
    }
    if let Some(m) = &schema.mutation {
        if !matches!(kind(m), Some(TypeDef::Object { .. })) {
            errors.push(format!(
                "Mutation root type must be Object type if provided, it cannot be {m}."
            ));
        }
    }
    let is_input = |t: &TypeRef| {
        matches!(
            kind(t.named_type()),
            Some(TypeDef::Scalar { .. } | TypeDef::Enum { .. } | TypeDef::Input { .. })
        )
    };
    let is_output = |t: &TypeRef| {
        matches!(
            kind(t.named_type()),
            Some(
                TypeDef::Scalar { .. }
                    | TypeDef::Enum { .. }
                    | TypeDef::Object { .. }
                    | TypeDef::Interface { .. }
            )
        )
    };
    let check_ref = |errors: &mut Vec<String>, t: &TypeRef, ok: bool, what: String, want: &str| {
        if kind(t.named_type()).is_none() {
            errors.push(format!("Unknown type \"{}\" in {what}.", t.named_type()));
        } else if !ok {
            errors.push(format!(
                "The type of {what} must be {want} Type but got: {t}."
            ));
        }
    };
    for t in schema.types.values() {
        let name = t.name();
        if name.starts_with("__") {
            continue;
        }
        if let Some(e) = name_error(name) {
            errors.push(e);
        }
        match t {
            TypeDef::Object { fields, .. } | TypeDef::Interface { fields, .. } => {
                if fields.is_empty() {
                    errors.push(format!("Type {name} must define one or more fields."));
                }
                for f in fields {
                    if f.name.starts_with("__") {
                        continue;
                    }
                    if let Some(e) = name_error(&f.name) {
                        errors.push(e);
                    }
                    check_ref(
                        &mut errors,
                        &f.ty,
                        is_output(&f.ty),
                        format!("{name}.{}", f.name),
                        "Output",
                    );
                    for a in &f.args {
                        if let Some(e) = name_error(&a.name) {
                            errors.push(e);
                        }
                        check_ref(
                            &mut errors,
                            &a.ty,
                            is_input(&a.ty),
                            format!("{name}.{}({}:)", f.name, a.name),
                            "Input",
                        );
                    }
                }
            }
            TypeDef::Input { fields, one_of, .. } => {
                if fields.is_empty() {
                    errors.push(format!(
                        "Input Object type {name} must define one or more fields."
                    ));
                }
                for f in fields {
                    if let Some(e) = name_error(&f.name) {
                        errors.push(e);
                    }
                    check_ref(
                        &mut errors,
                        &f.ty,
                        is_input(&f.ty),
                        format!("{name}.{}", f.name),
                        "Input",
                    );
                    if *one_of {
                        if matches!(f.ty, TypeRef::NonNull(_)) {
                            errors.push(format!(
                                "OneOf input field {name}.{} must be nullable.",
                                f.name
                            ));
                        }
                        if f.default.is_some() {
                            errors.push(format!(
                                "OneOf input field {name}.{} cannot have a default value.",
                                f.name
                            ));
                        }
                    }
                }
            }
            TypeDef::Enum { values, .. } => {
                if values.is_empty() {
                    errors.push(format!("Enum type {name} must define one or more values."));
                }
            }
            TypeDef::Scalar { .. } => {}
        }
    }
    errors
}

pub fn build(registry: &Registry, options: &SchemaOptions) -> Schema {
    let gates = Gates(options.permission.as_deref());
    let visible = visible_models(registry, gates);
    let mut b = Builder {
        runtime: Runtime::of(options),
        csv: options.csv,
        carries_type: options.id.as_ref().is_none_or(|c| c.carries_type()),
        extend_query: options.extend_query.clone(),
        extend_mutation: options.extend_mutation.clone(),
        extend_subscription: options.extend_subscription.clone(),
        extra_types: options.types.clone(),
        description: options.description.clone(),
        custom_directives: options.directives.clone(),
        root_query: options.root_query.clone(),
        root_mutation: options.root_mutation.clone(),
        registry,
        types: Default::default(),
        gates,
        visible,
        mutable: HashSet::new(),
        plan: HashMap::new(),
    };
    b.build()
}

/// gqlize `computeVisibleModels`: the models with at least one visible output
/// field, as a fixpoint (a model whose only field is a relationship to a
/// dropped model is dropped too). It stands in for the `model` gate from here
/// on (`foldVisibleModels`).
pub fn visible_models(registry: &Registry, gates: Gates<'_>) -> HashSet<String> {
    let mut visible: HashSet<String> = registry
        .models
        .keys()
        .filter(|m| gates.model(m))
        .cloned()
        .collect();
    let has_basic: HashMap<String, bool> = visible
        .iter()
        .map(|name| {
            let m = registry.model(name).expect("model");
            let any = m.fields.keys().any(|f| {
                !m.definition.ignore_fields.contains(f)
                    && !m.definition.overrides.contains_key(f)
                    && gates.field(name, f)
            });
            (name.clone(), any)
        })
        .collect();
    loop {
        let drop: Vec<String> = visible
            .iter()
            .filter(|name| {
                if has_basic[*name] {
                    return false;
                }
                let m = registry.model(name).expect("model");
                !m.associations.iter().any(|(rel, a)| {
                    gates.relationship(name, rel, &a.target) && visible.contains(&a.target)
                })
            })
            .cloned()
            .collect();
        if drop.is_empty() {
            return visible;
        }
        for d in drop {
            visible.remove(&d);
        }
    }
}

struct Builder<'a> {
    /// The options' run-time part, handed to the built schema.
    runtime: Runtime,
    csv: Option<ormize::csv::CsvLimits>,
    /// The id codec names types (else `node(id:)` is left out).
    carries_type: bool,
    extend_query: IndexMap<String, ExtendField>,
    extend_mutation: IndexMap<String, ExtendField>,
    extend_subscription: IndexMap<String, SubscriptionField>,
    extra_types: Vec<TypeDef<Resolve>>,
    description: Option<String>,
    custom_directives: Vec<crate::ir::DirectiveDef>,
    root_query: Option<TypeDef<Resolve>>,
    root_mutation: Option<TypeDef<Resolve>>,
    registry: &'a Registry,
    types: crate::ir::TypeMap<Resolve>,
    gates: Gates<'a>,
    /// Models in the schema (the folded `model` gate).
    visible: HashSet<String>,
    /// Models that get mutation inputs (`mutableDefNames`).
    mutable: HashSet<String>,
    /// `createMutationInputPlan` answers: `(model, update)` → has the input.
    plan: HashMap<(String, bool), bool>,
}

fn field(name: &str, ty: TypeRef, resolve: Resolve) -> F {
    Field {
        name: name.into(),
        description: None,
        args: vec![],
        ty,
        deprecation: None,
        resolve,
    }
}

fn with_desc(mut f: F, d: impl Into<String>) -> F {
    f.description = Some(d.into());
    f
}

const DELETED_DESC: &str =
    "Whether soft-deleted rows are excluded (the default), included, or returned on their own";

const CORE_VALUE_FUNCS: &[&str] = &[
    "eq",
    "ne",
    "gt",
    "gte",
    "lte",
    "lt",
    "not",
    "is",
    "like",
    "notLike",
    "iLike",
    "notILike",
    "startsWith",
    "endsWith",
    "substring",
];
const SQL_ARRAY_FUNCS: &[&str] = &["or", "and"];
const SQL_ARRAY_VALUES: &[&str] = &[
    "in",
    "notIn",
    "contains",
    "contained",
    "between",
    "notBetween",
    "overlap",
    "adjacent",
    "strictLeft",
    "strictRight",
    "noExtendRight",
    "noExtendLeft",
];

impl Builder<'_> {
    fn add(&mut self, t: TypeDef<Resolve>) -> String {
        let name = t.name().to_string();
        self.types.entry(name.clone()).or_insert(t);
        name
    }

    fn has(&self, name: &str) -> bool {
        self.types.contains_key(name)
    }

    fn model(&self, name: &str) -> &Model {
        self.registry.model(name).expect("model exists")
    }

    /// graphql-types `GQLTDeletedFilter`, one shared enum.
    fn deleted_filter(&mut self) -> String {
        self.add(TypeDef::Enum {
            name: "GQLTDeletedFilter".into(),
            description: Some("How soft-deleted rows are treated by a read".into()),
            values: [
                ("EXCLUDE", "Only live rows (the default)"),
                ("INCLUDE", "Live and soft-deleted rows together"),
                ("ONLY", "Only soft-deleted rows \u{2014} a trash view"),
            ]
            .iter()
            .map(|(n, d)| EnumValue {
                name: n.to_string(),
                description: Some(d.to_string()),
                deprecation: None,
                value: None,
            })
            .collect(),
        })
    }

    /// The `deleted` argument, when `model` soft-deletes.
    fn deleted_arg(&mut self, model: &str) -> Option<InputValue> {
        if !self.model(model).soft_deletes() || !self.gates.query_deleted(model) {
            return None;
        }
        let ty = self.deleted_filter();
        Some(InputValue::new("deleted", TypeRef::named(ty)).desc(DELETED_DESC))
    }

    fn build(&mut self) -> Schema {
        // graphql/utils/create-node-interface.ts (graphql-relay nodeDefinitions)
        self.add(TypeDef::Interface {
            name: "Node".into(),
            description: Some("An object with an ID".into()),
            fields: vec![with_desc(
                field("id", TypeRef::named("ID").non_null(), Resolve::Interface),
                "The id of the object.",
            )],
        });

        let names: Vec<String> = self
            .registry
            .models
            .keys()
            .filter(|n| self.visible.contains(*n))
            .cloned()
            .collect();
        for name in &names {
            self.model_type(name);
        }

        // QueryModels: one root connection per model (graphql/index.ts createListObjects)
        let mut query_models = Vec::new();
        for name in &names {
            if self.gates.query(name) {
                let mut f = self.list_field(name, name, "", "", None);
                // CSV export rides on the root list
                if self.csv_limits(name).is_some() && self.gates.query_csv(name) {
                    self.add_csv_export(name);
                }
                f.deprecation = self.model(name).definition.model_deprecation();
                query_models.push(f);
            }
        }
        let mut node_args = vec![
            InputValue::new("id", TypeRef::named("ID").non_null()).desc("The ID of an object")
        ];
        let gates = self.gates;
        if self.carries_type
            && self
                .registry
                .models
                .iter()
                .any(|(n, m)| m.soft_deletes() && gates.query_deleted(n))
        {
            let ty = self.deleted_filter();
            node_args.push(InputValue::new("deleted", TypeRef::named(ty)).desc(DELETED_DESC));
        }
        // `node(id:)` needs ids that name their type (gqlize warns and
        // leaves it out otherwise)
        let mut root = Vec::new();
        if self.carries_type {
            root.push(Field {
                name: "node".into(),
                description: Some("Fetches an object given its ID".into()),
                args: node_args,
                ty: TypeRef::named("Node"),
                deprecation: None,
                resolve: Resolve::Node,
            });
        } else {
            tracing::warn!("gqlize: the configured id codec sets `carriesType: false`, so a global id cannot be resolved back to a type - the root `node(id:)` field has been omitted from the schema.");
        }
        if !query_models.is_empty() {
            self.add(TypeDef::Object {
                name: "QueryModels".into(),
                description: None,
                interfaces: vec![],
                fields: query_models,
            });
            root.push(field(
                "models",
                TypeRef::named("QueryModels"),
                Resolve::Container,
            ));
        }
        if let Some(cm) = self.class_methods(&names, "query") {
            root.push(field(
                "classMethods",
                TypeRef::named(cm),
                Resolve::Container,
            ));
        }
        let extend = std::mem::take(&mut self.extend_query);
        root.extend(self.extend_fields(&extend, false));
        self.add(TypeDef::Object {
            name: "RootQuery".into(),
            description: None,
            interfaces: vec![],
            fields: root,
        });

        // mutation inputs, then MutationModels (graphql/index.ts)
        self.mutable = names
            .iter()
            .filter(|n| self.gates.mutation(n))
            .cloned()
            .collect();
        for name in &names {
            if self.mutable.contains(name) {
                self.mutation_inputs(name);
            }
        }
        let mut mutation_models = Vec::new();
        for name in &names {
            if self.mutable.contains(name) {
                mutation_models.extend(self.mutation_model(name));
            }
        }
        let mut mutation = None;
        let mut mutation_root = Vec::new();
        if !mutation_models.is_empty() {
            self.add(TypeDef::Object {
                name: "MutationModels".into(),
                description: None,
                interfaces: vec![],
                fields: mutation_models.clone(),
            });
            mutation_root.push(field(
                "models",
                TypeRef::named("MutationModels"),
                Resolve::Container,
            ));
        }
        let csv_models: Vec<String> = mutation_models
            .iter()
            .filter(|f| {
                f.args
                    .iter()
                    .any(|a| a.name == "createCsv" || a.name == "updateCsv")
            })
            .map(|f| f.name.clone())
            .collect();
        if let Some(f) = self.csv_import_field(&csv_models) {
            mutation_root.push(f);
        }
        if let Some(cm) = self.class_methods(&names, "mutations") {
            mutation_root.push(field(
                "classMethods",
                TypeRef::named(cm),
                Resolve::Container,
            ));
        }
        let extend = std::mem::take(&mut self.extend_mutation);
        mutation_root.extend(self.extend_fields(&extend, true));
        if !mutation_root.is_empty() {
            self.add(TypeDef::Object {
                name: "Mutation".into(),
                description: None,
                interfaces: vec![],
                fields: mutation_root,
            });
            mutation = Some("Mutation".to_string());
        }

        // `options.root`: a subscription root and extra types
        let mut orphans = Vec::new();
        for t in std::mem::take(&mut self.extra_types) {
            orphans.push(t.name().to_string());
            self.types.insert(t.name().to_string(), t);
        }
        let mut subscription = None;
        let extend = std::mem::take(&mut self.extend_subscription);
        if !extend.is_empty() {
            let fields = extend
                .iter()
                .map(|(k, f)| Field {
                    name: k.clone(),
                    description: f.description.clone(),
                    args: f
                        .args
                        .iter()
                        .map(|(n, t)| InputValue::new(n.clone(), self.declared_type(t)))
                        .collect(),
                    ty: self.declared_type(&f.ty),
                    deprecation: None,
                    resolve: Resolve::Subscription(f.subscribe.clone()),
                })
                .collect();
            self.add(TypeDef::Object {
                name: "Subscription".into(),
                description: None,
                interfaces: vec![],
                fields,
            });
            subscription = Some("Subscription".to_string());
        }

        let mut schema = Schema {
            runtime: std::mem::take(&mut self.runtime),
            description: self.description.take(),
            query: "RootQuery".into(),
            mutation,
            subscription,
            orphans,
            types: std::mem::take(&mut self.types),
            directives: Vec::new(),
        };
        crate::gql::meta::install(&mut schema);
        schema
            .directives
            .extend(std::mem::take(&mut self.custom_directives));
        // `Object.assign(rootSchema, root)`: the caller's roots win
        if let Some(t) = self.root_query.take() {
            schema.types.shift_remove(&schema.query);
            schema.query = t.name().to_string();
            schema.types.insert(t.name().to_string(), t);
        }
        if let Some(t) = self.root_mutation.take() {
            if let Some(m) = &schema.mutation {
                schema.types.shift_remove(m);
            }
            schema.mutation = Some(t.name().to_string());
            schema.types.insert(t.name().to_string(), t);
        }
        schema
    }

    // ----- output types --------------------------------------------------------

    /// graphql/create-model-type.ts + create-basic-fields.ts + create-related-fields.ts
    fn model_type(&mut self, name: &str) {
        let model = self.model(name).clone();
        let def = &model.definition;
        let mut fields = Vec::new();
        for (key, f) in &model.fields {
            if def.ignore_fields.contains(key)
                || def.overrides.contains_key(key)
                || !self.gates.field(name, key)
            {
                continue;
            }
            if f.primary_key || f.foreign_key {
                let type_name = f.foreign_target.clone().unwrap_or_else(|| name.to_string());
                let ty = TypeRef::named("ID");
                fields.push(with_desc(
                    field(
                        key,
                        if f.allow_null { ty } else { ty.non_null() },
                        Resolve::GlobalId {
                            field: key.clone(),
                            type_name,
                        },
                    ),
                    "The ID of an object",
                ));
                fields.last_mut().expect("pushed").deprecation = model.field_deprecation(key);
            } else {
                let ty = TypeRef::named(self.map_type(&f.data_type, name, key));
                let mut fl = field(
                    key,
                    if f.allow_null { ty } else { ty.non_null() },
                    Resolve::Column { field: key.clone() },
                );
                fl.description = def
                    .comments
                    .fields
                    .get(key)
                    .cloned()
                    .or_else(|| f.description.clone());
                fl.deprecation = model.field_deprecation(key);
                fields.push(fl);
            }
        }
        // create-basic-fields.ts: overrides after the other basic fields
        // (none when no other basic field is left)
        if !fields.is_empty() {
            for (key, o) in &def.overrides {
                let Some(f) = model.fields.get(key) else {
                    continue;
                };
                if !self.gates.field(name, key) {
                    continue;
                }
                let Some(t) = &o.type_ else { continue };
                let ty = self.declared_type(&t.sdl);
                fields.push(Field {
                    name: key.clone(),
                    description: def
                        .comments
                        .fields
                        .get(key)
                        .cloned()
                        .or_else(|| o.description.clone())
                        .or_else(|| f.description.clone()),
                    args: vec![],
                    ty: if f.allow_null { ty } else { ty.non_null() },
                    deprecation: model.field_deprecation(key),
                    resolve: if model.methods.override_output.contains_key(key) {
                        Resolve::OverrideOutput {
                            model: name.to_string(),
                            field: key.clone(),
                        }
                    } else {
                        Resolve::Column { field: key.clone() }
                    },
                });
            }
        }
        for (rel_name, assoc) in &model.associations {
            if !self.gates.relationship(name, rel_name, &assoc.target)
                || !self.visible.contains(&assoc.target)
            {
                continue;
            }
            match assoc.kind {
                RelationshipKind::BelongsTo | RelationshipKind::HasOne => {
                    let mut args = vec![InputValue::new("required", TypeRef::named("Boolean")).desc(
                            "When true, the relation is eager-loaded as an INNER JOIN so parents without a matching related row are excluded.",
                        )];
                    args.extend(self.deleted_arg(&assoc.target));
                    fields.push(Field {
                        name: rel_name.clone(),
                        description: def.comments.fields.get(rel_name).cloned(),
                        args,
                        ty: TypeRef::named(&assoc.target),
                        deprecation: model.field_deprecation(rel_name),
                        resolve: Resolve::Single {
                            model: name.to_string(),
                            relationship: rel_name.clone(),
                        },
                    });
                }
                _ => {
                    let suffix = format!("{}{}", assoc.kind.as_str(), capitalize(rel_name));
                    // a through-mode belongsToMany's connection is the
                    // source's own: its edges carry the join row
                    let through = self
                        .through_mode(assoc)
                        .then(|| assoc.through.clone().expect("through"));
                    let prefix = if through.is_some() { name } else { "" };
                    let mut f = self.list_field(
                        rel_name,
                        &assoc.target,
                        prefix,
                        &suffix,
                        Some((name.to_string(), rel_name.clone())),
                    );
                    if let Some(join) = through {
                        self.through_extras(&mut f, prefix, &assoc.target, &suffix, &join);
                    }
                    f.description = def.comments.fields.get(rel_name).cloned();
                    f.deprecation = model.field_deprecation(rel_name);
                    fields.push(f);
                }
            }
        }
        // create-complex-fields.ts: exposed instance methods
        for (method, decl) in &def.expose.instance_methods.query {
            let Some(ty) = self.method_type(decl.type_.as_ref()) else {
                continue;
            };
            if !self.gates.query_instance_method(name, method) {
                continue;
            }
            fields.push(Field {
                name: method.clone(),
                description: def.comments.fields.get(method).cloned(),
                args: self.method_args(decl),
                ty,
                deprecation: def.method_field_deprecation(method, decl.deprecated.as_ref()),
                resolve: Resolve::InstanceMethod {
                    model: name.to_string(),
                    method: method.clone(),
                },
            });
        }
        let interfaces = if fields.iter().any(|f| f.name == "id") {
            vec!["Node".to_string()]
        } else {
            vec![]
        };
        self.types.insert(
            name.to_string(),
            TypeDef::Object {
                name: name.to_string(),
                description: def.comment.clone(),
                interfaces,
                fields,
            },
        );
    }

    /// extend.ts `applyExtendFields`: the fields the extension gates allow.
    fn extend_fields(&mut self, fields: &IndexMap<String, ExtendField>, mutation: bool) -> Vec<F> {
        let mut out = Vec::new();
        for (k, f) in fields {
            let allowed = if mutation {
                self.gates.mutation_extension(k)
            } else {
                self.gates.query_extension(k)
            };
            if !allowed {
                continue;
            }
            for t in &f.types {
                if !self.types.contains_key(t.name()) {
                    self.add(t.clone());
                }
            }
            let args = f
                .args
                .iter()
                .map(|(n, t)| InputValue::new(n.clone(), self.declared_type(t)))
                .collect();
            out.push(Field {
                name: k.clone(),
                description: f.description.clone(),
                args,
                ty: self.declared_type(&f.ty),
                deprecation: None,
                resolve: Resolve::Extend(f.resolve.clone()),
            });
        }
        out
    }

    /// An exposed method's type: a model's type by name (`Task`, `Task[]`),
    /// or a GraphQL type over the built-in scalars.
    fn method_type(&mut self, t: Option<&ormize::definition::MethodType>) -> Option<TypeRef> {
        use ormize::definition::MethodType;
        match t? {
            MethodType::Model(name) => match name.strip_suffix("[]") {
                Some(m) => self.visible.contains(m).then(|| TypeRef::named(m).list()),
                None => self
                    .visible
                    .contains(name)
                    .then(|| TypeRef::named(name.clone())),
            },
            MethodType::Gql(g) => Some(self.declared_type(&g.sdl)),
        }
    }

    fn method_args(&mut self, decl: &ormize::definition::ExposedMethod) -> Vec<InputValue> {
        use ormize::definition::MethodType;
        decl.args
            .iter()
            .filter_map(|(n, a)| match &a.type_ {
                MethodType::Gql(g) => Some(
                    InputValue::new(n.clone(), self.declared_type(&g.sdl))
                        .maybe_desc(a.description.clone()),
                ),
                // a named input type: not supported (gqlize's mutation input refs)
                MethodType::Model(_) => None,
            })
            .collect()
    }

    /// create-class-methods.ts: `QueryClassMethods` / `MutationClassMethods`
    /// with a `<Model><Target>ClassMethods` object per model.
    fn class_methods(&mut self, names: &[String], target: &str) -> Option<String> {
        let mut per_model = Vec::new();
        for name in names {
            let def = self.model(name).definition.clone();
            let methods = if target == "query" {
                &def.expose.class_methods.query
            } else {
                &def.expose.class_methods.mutations
            };
            let mut fields = Vec::new();
            for (method, decl) in methods {
                let allowed = if target == "query" {
                    self.gates.query_class_method(name, method)
                } else {
                    self.gates.mutation_class_method(name, method)
                };
                if !allowed {
                    continue;
                }
                let Some(ty) = self.method_type(decl.type_.as_ref()) else {
                    continue;
                };
                fields.push(Field {
                    name: method.clone(),
                    description: def.comments.class_methods.get(method).cloned(),
                    args: self.method_args(decl),
                    ty,
                    deprecation: def.class_method_deprecation(method, decl.deprecated.as_ref()),
                    resolve: Resolve::ClassMethod {
                        model: name.clone(),
                        target: target.to_string(),
                        method: method.clone(),
                    },
                });
            }
            if fields.is_empty() {
                continue;
            }
            let type_name = format!("{name}{}ClassMethods", capitalize(target));
            self.add(TypeDef::Object {
                name: type_name.clone(),
                description: None,
                interfaces: vec![],
                fields,
            });
            per_model.push(field(name, TypeRef::named(type_name), Resolve::Container));
        }
        if per_model.is_empty() {
            return None;
        }
        let container = if target == "query" {
            "QueryClassMethods"
        } else {
            "MutationClassMethods"
        };
        self.add(TypeDef::Object {
            name: container.into(),
            description: None,
            interfaces: vec![],
            fields: per_model,
        });
        Some(container.to_string())
    }

    /// ormize `csvLimits`: the model's CSV limits, `None` without CSV.
    fn csv_limits(&self, model: &str) -> Option<ormize::csv::CsvLimits> {
        ormize::csv::resolve_limits(self.csv.as_ref(), self.model(model).definition.csv.as_ref())
    }

    /// objects/csv-export.ts: `<Model>List.csv`.
    fn add_csv_export(&mut self, model: &str) {
        let list = format!("{model}List");
        let Some(TypeDef::Object { fields, .. }) = self.types.get_mut(&list) else {
            return;
        };
        if fields.iter().any(|f| f.name == "csv") {
            return;
        }
        fields.push(Field {
            name: "csv".into(),
            description: Some(format!(
                "This page of {model} rows as CSV text: a header line of column names, then one line per row. Ids are the same global ids the rows carry, `\\N` is NULL, and the file can be uploaded back through `updateCsv`."
            )),
            args: vec![
                InputValue::new("columns", TypeRef::named("String").non_null().list()).desc(format!(
                    "Which of {model}'s columns to write, in this order. Default: every column the caller may read."
                )),
                InputValue::new("delimiter", TypeRef::named("String"))
                    .desc("The field separator, one character. Default `,`."),
                InputValue::new("header", TypeRef::named("Boolean"))
                    .desc("Whether to write the header line. Default `true`."),
            ],
            ty: TypeRef::named("String").non_null(),
            deprecation: None,
            resolve: Resolve::ConnectionCsv,
        });
    }

    /// objects/csv-options.ts.
    fn csv_options(&mut self) -> String {
        self.add(TypeDef::Input {
            one_of: false,
            name: "GQLTCsvOptions".into(),
            description: Some("How a CSV upload is read".into()),
            fields: vec![
                InputValue::new("keys", TypeRef::named("String").non_null().list()).desc(
                    "The columns an `updateCsv` or `deleteCsv` row is matched on. Default: the primary key",
                ),
                InputValue::new("delimiter", TypeRef::named("String"))
                    .desc("The field separator. Default: a comma"),
            ],
        })
    }

    /// objects/csv-import.ts: `Mutation.csvImport` over the models whose
    /// mutation field takes a `createCsv` or `updateCsv`.
    fn csv_import_field(&mut self, models: &[String]) -> Option<F> {
        if models.is_empty() {
            return None;
        }
        let upload = self.scalar(
            "GQLTUpload",
            gqlize_scalar("GQLTUpload").unwrap_or_default(),
        );
        let operation = self.add(TypeDef::Enum {
            name: "GQLTCsvImportOperation".into(),
            description: Some("What one file of a CSV import does to its rows".into()),
            values: vec![
                EnumValue {
                    name: "create".into(),
                    description: Some("Create one row per line".into()),
                    deprecation: None,
                    value: None,
                },
                EnumValue {
                    name: "update".into(),
                    description: Some("Update the rows each line's key columns match".into()),
                    deprecation: None,
                    value: None,
                },
            ],
        });
        let json = self.scalar("GQLTJson", gqlize_scalar("GQLTJson").unwrap_or_default());
        let jf = |name: &str, ty: TypeRef, desc: Option<&str>| {
            let f = field(name, ty, Resolve::JsonField);
            match desc {
                Some(d) => with_desc(f, d),
                None => f,
            }
        };
        let file_result = self.add(TypeDef::Object {
            name: "GQLTCsvImportFileResult".into(),
            description: Some("What one file of a CSV import wrote".into()),
            interfaces: vec![],
            fields: vec![
                jf(
                    "name",
                    TypeRef::named("String").non_null(),
                    Some("The file's name, as given or defaulted"),
                ),
                jf("model", TypeRef::named("String").non_null(), None),
                jf("operation", TypeRef::named(&operation).non_null(), None),
                jf(
                    "count",
                    TypeRef::named("Int").non_null(),
                    Some("Rows written"),
                ),
                jf(
                    "ids",
                    TypeRef::named("ID").non_null().list().non_null(),
                    Some("The written rows' ids, in file order"),
                ),
            ],
        });
        let result = self.add(TypeDef::Object {
            name: "GQLTCsvImportResult".into(),
            description: None,
            interfaces: vec![],
            fields: vec![
                jf(
                    "files",
                    TypeRef::named(file_result).non_null().list().non_null(),
                    Some("One entry per file, in the order given"),
                ),
                jf(
                    "refs",
                    TypeRef::named(&json).non_null(),
                    Some("Each `@ref` label and the id of the row it labelled"),
                ),
            ],
        });
        let model_enum = self.add(TypeDef::Enum {
            name: "CsvImportModel".into(),
            description: Some("A model that takes CSV rows in a `csvImport`".into()),
            values: models
                .iter()
                .map(|m| EnumValue {
                    name: m.clone(),
                    description: None,
                    deprecation: None,
                    value: None,
                })
                .collect(),
        });
        let file = self.add(TypeDef::Input {
            one_of: false,
            name: "CsvImportFile".into(),
            description: Some("One file of a `csvImport`".into()),
            fields: vec![
                InputValue::new("model", TypeRef::named(model_enum).non_null()),
                InputValue::new("operation", TypeRef::named(operation).non_null()),
                InputValue::new("file", TypeRef::named(upload).non_null()),
                InputValue::new("name", TypeRef::named("String")).desc(
                    "How errors and results name this file. Default: `<model>.<operation>`, numbered if repeated",
                ),
                InputValue::new("keys", TypeRef::named("String").non_null().list()).desc(
                    "The columns an `update` row is matched on, beside any `where.…` columns. Default: the primary key",
                ),
                InputValue::new("delimiter", TypeRef::named("String"))
                    .desc("The field separator. Default: a comma"),
                InputValue::new("apply", TypeRef::named(json)).desc(
                    "Instance-method transforms to run on each row, as the model field's own `apply` argument takes them. Checked against that argument's type, so only the transforms it offers are accepted",
                ),
            ],
        });
        let mut f = with_desc(
            field("csvImport", TypeRef::named(result).non_null(), Resolve::CsvImport),
            "Create or update rows of several models from CSV files in one all-or-nothing unit. A file's `@ref` column labels its rows; a `<relationship>.@ref` or `<foreignKey>.@ref` column in any file points at them",
        );
        f.args = vec![InputValue::new(
            "files",
            TypeRef::named(file).non_null().list().non_null(),
        )];
        Some(f)
    }

    /// utilize `isThroughMode`: a belongsToMany over a registered join model
    /// the schema shows.
    fn through_mode(&self, assoc: &Association) -> bool {
        assoc.is_btm()
            && assoc.through_model
            && assoc
                .through
                .as_ref()
                .is_some_and(|t| self.visible.contains(t))
    }

    /// create-related-fields.ts `throughExtras`: the edge's `through` field,
    /// and `throughWhere` / `throughOrderBy` on the connection field.
    fn through_extras(&mut self, f: &mut F, prefix: &str, target: &str, suffix: &str, join: &str) {
        let edge_name = format!(
            "{}{}{}Edge",
            capitalize(prefix),
            capitalize(target),
            capitalize(suffix)
        );
        if let Some(TypeDef::Object { fields, .. }) = self.types.get_mut(&edge_name) {
            if !fields.iter().any(|x| x.name == "through") {
                fields.push(with_desc(
                    field(
                        "through",
                        TypeRef::named(join),
                        Resolve::ConnectionPart("through"),
                    ),
                    format!("The {join} row behind this link"),
                ));
            }
        }
        let filter = self.filter_type(join);
        f.args.push(
            InputValue::new("throughWhere", TypeRef::named(filter))
                .desc(format!("Only links whose {join} row matches")),
        );
        if let Some(order) = self.order_by_type(join) {
            f.args.push(
                InputValue::new("throughOrderBy", TypeRef::named(order).list()).desc(format!(
                    "Order the links by {join} columns, before `orderBy`"
                )),
            );
        }
    }

    /// graphql/create-list-object.ts: a connection field named `field_name`
    /// over `target`, its type `<prefix><Target><Suffix>List`.
    fn list_field(
        &mut self,
        field_name: &str,
        target: &str,
        prefix: &str,
        suffix: &str,
        parent: Option<(String, String)>,
    ) -> F {
        let name = format!(
            "{}{}{}",
            capitalize(prefix),
            capitalize(target),
            capitalize(suffix)
        );
        let list_name = format!("{name}List");
        let edge_name = format!("{name}Edge");
        if !self.has("PageInfo") {
            self.add(TypeDef::Object {
                name: "PageInfo".into(),
                description: None,
                interfaces: vec![],
                fields: vec![
                    field(
                        "hasNextPage",
                        TypeRef::named("Boolean").non_null(),
                        Resolve::ConnectionPart("hasNextPage"),
                    ),
                    field(
                        "hasPreviousPage",
                        TypeRef::named("Boolean").non_null(),
                        Resolve::ConnectionPart("hasPreviousPage"),
                    ),
                    field(
                        "startCursor",
                        TypeRef::named("String"),
                        Resolve::ConnectionPart("startCursor"),
                    ),
                    field(
                        "endCursor",
                        TypeRef::named("String"),
                        Resolve::ConnectionPart("endCursor"),
                    ),
                ],
            });
        }
        if !self.has(&list_name) {
            self.add(TypeDef::Object {
                name: edge_name.clone(),
                description: Some(format!("{name} edge")),
                interfaces: vec![],
                fields: vec![
                    field(
                        "node",
                        TypeRef::named(target),
                        Resolve::ConnectionPart("node"),
                    ),
                    field(
                        "cursor",
                        TypeRef::named("String").non_null(),
                        Resolve::ConnectionPart("cursor"),
                    ),
                ],
            });
            self.add(TypeDef::Object {
                name: list_name.clone(),
                description: None,
                interfaces: vec![],
                fields: vec![
                    with_desc(
                        field(
                            "pageInfo",
                            TypeRef::named("PageInfo").non_null(),
                            Resolve::ConnectionPart("pageInfo"),
                        ),
                        "Pager object for cursor based operations",
                    ),
                    with_desc(
                        field(
                            "total",
                            TypeRef::named("Int"),
                            Resolve::ConnectionPart("total"),
                        ),
                        "Total amount of records available",
                    ),
                    with_desc(
                        field(
                            "edges",
                            TypeRef::named(&edge_name).non_null().list().non_null(),
                            Resolve::ConnectionPart("edges"),
                        ),
                        format!("List of edges for {name}"),
                    ),
                ],
            });
        }
        let mut args = vec![
            InputValue::new("after", TypeRef::named("String"))
                .desc("If provided it will return results after the provided cursor"),
            InputValue::new("first", TypeRef::named("Int")).desc(
                "If provided the results will be the first ${amount} of records from provided cursor, if a cursor is not provided the results will be the first ${amount} of records.",
            ),
            InputValue::new("before", TypeRef::named("String"))
                .desc("If provided it will return results before the provided cursor"),
            InputValue::new("last", TypeRef::named("Int")).desc(
                "If provided the results will be the first ${amount} of records from provided cursor, if a cursor is not provided  the results will be the last ${amount} of records.",
            ),
            InputValue::new("required", TypeRef::named("Boolean")).desc(
                "When true and this is a nested relationship, the relation is eager-loaded as an INNER JOIN so parents without a matching related row are excluded.",
            ),
        ];
        if let Some(order) = self.order_by_type(target) {
            args.push(
                InputValue::new("orderBy", TypeRef::named(order).list()).desc(
                    "If provided this will sort the results by the supplied column and direction",
                ),
            );
        }
        args.extend(self.default_list_args(target));
        Field {
            name: field_name.to_string(),
            description: None,
            args,
            ty: TypeRef::named(list_name),
            deprecation: None,
            resolve: Resolve::Connection {
                name,
                model: target.to_string(),
                parent,
            },
        }
    }

    // ----- filter / order / include (graphql-types adapter-args.ts, query.ts) ----

    /// graphql-types `getDefaultListArgs`: `where`, then `include`.
    fn default_list_args(&mut self, model: &str) -> Vec<InputValue> {
        let mut args = vec![InputValue::new(
            "where",
            TypeRef::named(self.filter_type(model)),
        )];
        if let Some(include) = self.include_type(model) {
            args.push(InputValue::new("include", TypeRef::named(include).list()));
        }
        args.extend(self.deleted_arg(model));
        args
    }

    /// `GQLTQuery<Model>Where` (sequelize adapter `queryConfigFor` + `createQueryType`).
    fn filter_type(&mut self, model: &str) -> String {
        let main = format!("GQLTQuery{model}Where");
        if self.has(&main) {
            return main;
        }
        // reserve the name first: the type refers to itself through and/or
        self.types.insert(
            main.clone(),
            TypeDef::Input {
                one_of: false,
                name: main.clone(),
                description: None,
                fields: vec![],
            },
        );
        let m = self.model(model).clone();
        let mut fields = Vec::new();
        let mut filterable: IndexMap<String, String> = IndexMap::new();
        // PostGIS geometry fields (and methods filtering one) also take
        // `withinDistance` (ormize's `ST_DWithin` operator)
        let mut geometry: Vec<String> = Vec::new();
        for (key, f) in &m.fields {
            // `isFieldExposed`: ignored or denied fields are neither filterable
            // nor sortable
            if !self
                .gates
                .field_exposed(&m.definition.ignore_fields, model, key)
            {
                continue;
            }
            if f.data_type.name == "GEOMETRY" {
                geometry.push(key.clone());
            }
            let ty = if f.primary_key || f.foreign_key {
                "ID".to_string()
            } else {
                self.map_type(&f.data_type, &format!("GQLTWhere{model}"), key)
            };
            filterable.insert(key.clone(), ty);
        }
        // withComputedFilters: an exposed method's `where` is a field too,
        // borrowing its column's type (dropped when the column is not
        // filterable) or declaring one (default `String`), with an operator
        // allow-list
        let mut allowed: IndexMap<String, Vec<String>> = IndexMap::new();
        for (method, decl) in &m.definition.expose.instance_methods.query {
            let Some(w) = &decl.where_ else { continue };
            if !self.gates.query_instance_method(model, method) {
                continue;
            }
            match w {
                serde_json::Value::String(col) => {
                    if let Some(t) = filterable.get(col).cloned() {
                        filterable.insert(method.clone(), t);
                        if geometry.contains(col) {
                            geometry.push(method.clone());
                        }
                    }
                }
                other => {
                    let t = other
                        .get("type")
                        .and_then(|t| t.get("$type"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("String")
                        .to_string();
                    filterable.insert(method.clone(), t);
                    if let Some(serde_json::Value::Array(ops)) = other.get("operators") {
                        allowed.insert(
                            method.clone(),
                            ops.iter()
                                .filter_map(|o| o.as_str().map(str::to_string))
                                .collect(),
                        );
                    }
                }
            }
        }
        for (key, ty) in &filterable {
            let inner_name = format!("{main}{key}");
            if !self.has(&inner_name) {
                let ok = |op: &str| allowed.get(key).is_none_or(|a| a.iter().any(|x| x == op));
                let mut inner = Vec::new();
                for op in CORE_VALUE_FUNCS.iter().filter(|o| ok(o)) {
                    inner.push(InputValue::new(*op, TypeRef::named(ty)));
                }
                for op in SQL_ARRAY_VALUES.iter().filter(|o| ok(o)) {
                    inner.push(InputValue::new(*op, TypeRef::named(ty).list()));
                }
                if geometry.contains(key) && ok("withinDistance") {
                    inner.push(
                        InputValue::new("withinDistance", TypeRef::named(ty)).desc(
                            "Rows within `distance` of `geometry` (PostGIS `ST_DWithin`): an object with a GeoJSON `geometry` and a `distance` in the column's SRID units",
                        ),
                    );
                }
                self.add(TypeDef::Input {
                    one_of: false,
                    name: inner_name.clone(),
                    description: None,
                    fields: inner,
                });
            }
            fields.push(InputValue::new(key.clone(), TypeRef::named(inner_name)));
        }
        for op in SQL_ARRAY_FUNCS {
            fields.push(InputValue::new(*op, TypeRef::named(&main).list()));
        }
        // whereOperators: isolated fields, `Boolean` unless typed
        for op in m.definition.where_operators.keys() {
            let ty = match m.definition.where_operator_types.get(op) {
                Some(t) => self.declared_type(&t.sdl),
                None => TypeRef::named("Boolean"),
            };
            fields.push(InputValue::new(op.clone(), ty));
        }
        self.types.insert(
            main.clone(),
            TypeDef::Input {
                one_of: false,
                name: main.clone(),
                description: None,
                fields,
            },
        );
        main
    }

    /// `<Model>OrderBy` (graphql-types `getOrderByGraphQLType`).
    fn order_by_type(&mut self, model: &str) -> Option<String> {
        let name = format!("{model}OrderBy");
        if !self.has(&name) {
            let m = self.model(model);
            let mut values = Vec::new();
            for key in m.fields.keys() {
                if !self
                    .gates
                    .field_exposed(&m.definition.ignore_fields, model, key)
                {
                    continue;
                }
                let deprecation = m.field_deprecation(key);
                for dir in ["ASC", "DESC"] {
                    values.push(EnumValue {
                        name: format!("{key}{dir}"),
                        description: None,
                        deprecation: deprecation.clone(),
                        value: Some(serde_json::json!([key, dir])),
                    });
                }
            }
            // computedOrderableFields
            for (method, decl) in &m.definition.expose.instance_methods.query {
                if decl.order_by.is_none() || !self.gates.query_instance_method(model, method) {
                    continue;
                }
                let deprecation = m
                    .definition
                    .method_field_deprecation(method, decl.deprecated.as_ref());
                for dir in ["ASC", "DESC"] {
                    values.push(EnumValue {
                        name: format!("{method}{dir}"),
                        description: None,
                        deprecation: deprecation.clone(),
                        value: Some(serde_json::json!([method, dir])),
                    });
                }
            }
            if values.is_empty() {
                return None;
            }
            self.add(TypeDef::Enum {
                name: name.clone(),
                description: None,
                values,
            });
        }
        Some(name)
    }

    /// `GQLT<Model>IncludeObject` (graphql-types `getIncludeGraphQLType`), or
    /// `None` when the model declares no relationship.
    fn include_type(&mut self, model: &str) -> Option<String> {
        let name = format!("GQLT{model}IncludeObject");
        if self.has(&name) {
            return Some(name);
        }
        let m = self.model(model).clone();
        let rels: Vec<_> = m
            .definition
            .relationships
            .iter()
            .filter(|r| {
                self.gates.relationship(model, &r.name, &r.model) && self.visible.contains(&r.model)
            })
            .collect();
        if rels.is_empty() {
            return None;
        }
        // reserve: include types recurse through their targets
        self.types.insert(
            name.clone(),
            TypeDef::Input {
                one_of: false,
                name: name.clone(),
                description: None,
                fields: vec![],
            },
        );
        let mut fields = Vec::new();
        for rel in &rels {
            let rel_type = format!("GQLT{model}Include{}Object", rel.name);
            if !self.has(&rel_type) {
                self.types.insert(
                    rel_type.clone(),
                    TypeDef::Input {
                        one_of: false,
                        name: rel_type.clone(),
                        description: None,
                        fields: vec![],
                    },
                );
                let mut inner = vec![
                    InputValue::new("required", TypeRef::named("Boolean")),
                    InputValue::new("separate", TypeRef::named("Boolean")),
                    InputValue::new("where", TypeRef::named(self.filter_type(&rel.model))),
                ];
                inner.extend(self.deleted_arg(&rel.model));
                if let Some(order) = self.order_by_type(&rel.model) {
                    inner.push(InputValue::new("orderBy", TypeRef::named(order).list()));
                }
                if let Some(nested) = self.include_type(&rel.model) {
                    inner.push(InputValue::new("include", TypeRef::named(nested).list()));
                }
                self.types.insert(
                    rel_type.clone(),
                    TypeDef::Input {
                        one_of: false,
                        name: rel_type.clone(),
                        description: None,
                        fields: inner,
                    },
                );
            }
            fields.push(InputValue::new(rel.name.clone(), TypeRef::named(rel_type)));
        }
        self.types.insert(
            name.clone(),
            TypeDef::Input {
                one_of: false,
                name: name.clone(),
                description: None,
                fields,
            },
        );
        Some(name)
    }

    // ----- mutations (create-mutation-input.ts, create-mutation-model.ts) -------

    /// `isColumnInput`: not ignored, structurally writable, and permitted.
    fn column_input(&self, m: &Model, model: &str, key: &str, update: bool) -> bool {
        let Some(f) = m.fields.get(key) else {
            return false;
        };
        let structurally_writable = f.writable == Some(true) || !(f.primary_key || f.foreign_key);
        !m.definition.ignore_fields.iter().any(|x| x == key)
            && structurally_writable
            && self.gates.input_field(model, key, update)
    }

    /// `isRelationshipInputAllowed`.
    fn relationship_input_allowed(&self, model: &str, rel: &str, update: bool) -> bool {
        self.gates.input_field(model, rel, update)
    }

    /// `relationshipGates`: the add/set/remove/delete/restore verbs the
    /// target's permissions allow (`isRelationshipVerbAllowed`).
    fn verb_gates(&self, assoc: &Association) -> [bool; 5] {
        let t = &assoc.target;
        let rewrites_target = matches!(
            assoc.kind,
            RelationshipKind::HasMany | RelationshipKind::HasOne
        );
        let link = !rewrites_target || self.gates.mutation_kind(t, MutationKind::Update);
        // isThroughLinkAllowed: through mode writes the join model's rows
        let (add, set, remove) = if self.through_mode(assoc) {
            let j = assoc.through.as_deref().expect("through");
            let create = self.gates.mutation_kind(j, MutationKind::Create);
            let delete = self.gates.mutation_kind(j, MutationKind::Delete);
            (link && create, link && create && delete, link && delete)
        } else {
            (link, link, link)
        };
        [
            add,
            set,
            remove,
            self.gates.mutation_kind(t, MutationKind::Delete),
            self.gates.mutation_kind(t, MutationKind::Restore),
        ]
    }

    /// `createMutationInputPlan`: whether `model` gets its create (`update:
    /// false`) or update input. A model being decided counts as having none,
    /// so cycles settle.
    fn has_input(&mut self, model: &str, update: bool) -> bool {
        let key = (model.to_string(), update);
        if let Some(known) = self.plan.get(&key) {
            return *known;
        }
        self.plan.insert(key.clone(), false);
        let kind = if update {
            MutationKind::Update
        } else {
            MutationKind::Create
        };
        let answer = self.mutable.contains(model) && self.gates.mutation_kind(model, kind) && {
            let m = self.model(model).clone();
            m.fields
                .keys()
                .any(|k| self.column_input(&m, model, k, update))
                || m.associations.iter().any(|(rel, a)| {
                    self.relationship_input_allowed(model, rel, update)
                        && self.mutable.contains(&a.target)
                        && (self.verb_gates(a).iter().any(|g| *g)
                            || self.has_input(&a.target, false)
                            || self.has_input(&a.target, true))
                })
        };
        self.plan.insert(key, answer);
        answer
    }

    fn mutation_inputs(&mut self, model: &str) {
        // `<Model>RequiredInput` / `<Model>OptionalInput`; the relationship
        // inputs they refer to are built with them
        let wanted: Vec<bool> = [false, true]
            .into_iter()
            .filter(|u| self.has_input(model, *u))
            .collect();
        for optional in &wanted {
            let name = format!(
                "{model}{}",
                if *optional {
                    "OptionalInput"
                } else {
                    "RequiredInput"
                }
            );
            if self.has(&name) {
                continue;
            }
            self.types.insert(
                name.clone(),
                TypeDef::Input {
                    one_of: false,
                    name: name.clone(),
                    description: Some(String::new()),
                    fields: vec![],
                },
            );
        }
        for optional in wanted.clone() {
            let name = format!(
                "{model}{}",
                if optional {
                    "OptionalInput"
                } else {
                    "RequiredInput"
                }
            );
            let fields = self.input_fields(model, optional);
            self.types.insert(
                name.clone(),
                TypeDef::Input {
                    one_of: false,
                    name,
                    description: Some(String::new()),
                    fields,
                },
            );
        }
        if !wanted.contains(&true) {
            return;
        }
        let filter = self.filter_type(model);
        for (suffix, where_d, limit_d, input_d) in [
            (
                "UpdateInput",
                "If provided this will restrict to changes to only the elements that match",
                "If provided this will restrict the changes to only the first amount of ${limit}",
                "This is the input for the data",
            ),
            (
                "SelectInput",
                "Filter used to find the existing elements to run relationship mutations on",
                "If provided this will restrict the selection to only the first amount of ${limit}",
                "Relationship mutations to run on the selected elements. Scalar fields are ignored — the selected elements are not modified",
            ),
        ] {
            self.add(TypeDef::Input {
                one_of: false,
                name: format!("{model}{suffix}"),
                description: Some(String::new()),
                fields: vec![
                    InputValue::new("where", TypeRef::named(&filter)).desc(where_d),
                    InputValue::new("limit", TypeRef::named("Int")).desc(limit_d),
                    InputValue::new("input", TypeRef::named(format!("{model}OptionalInput")))
                        .desc(input_d),
                ],
            });
        }
    }

    /// `generateInputFields`: writable columns, then relationship inputs.
    fn input_fields(&mut self, model: &str, optional: bool) -> Vec<InputValue> {
        let m = self.model(model).clone();
        let mut fields = Vec::new();
        for (key, f) in &m.fields {
            if !self.column_input(&m, model, key, optional) {
                continue;
            }
            let comment = m
                .definition
                .comments
                .fields
                .get(key)
                .cloned()
                .or_else(|| f.description.clone());
            let deprecation = m.field_deprecation(key);
            if f.primary_key || f.foreign_key {
                let mut iv = InputValue::new(key.clone(), TypeRef::named("ID"))
                    .desc(comment.unwrap_or_else(|| format!("This a primary key for {model}")));
                iv.deprecation = deprecation;
                fields.push(iv);
                continue;
            }
            let suffix = if optional { "Optional" } else { "Required" };
            let override_ty = m
                .definition
                .overrides
                .get(key)
                .and_then(|o| o.input_type.clone().or_else(|| o.type_.clone()));
            let ty = match override_ty {
                Some(t) => self.declared_type(&t.sdl),
                None => TypeRef::named(self.map_type(
                    &f.data_type,
                    model,
                    &format!("{key}{suffix}Input"),
                )),
            };
            let required = !(f.allow_null || f.auto_populated || optional);
            let mut iv = InputValue::new(key.clone(), if required { ty.non_null() } else { ty })
                .maybe_desc(comment);
            // graphql rejects @deprecated on a required input field
            iv.deprecation = if required { None } else { deprecation };
            fields.push(iv);
        }
        for (rel_name, assoc) in &m.associations {
            if !self.relationship_input_allowed(model, rel_name, optional) {
                continue;
            }
            if let Some(f) = self.relationship_input(model, rel_name, assoc) {
                fields.push(f);
            }
        }
        fields
    }

    /// The input object a relationship field takes in a create/update input.
    fn relationship_input(
        &mut self,
        model: &str,
        rel_name: &str,
        assoc: &Association,
    ) -> Option<InputValue> {
        let target = &assoc.target;
        if !self.mutable.contains(target) {
            return None;
        }
        let has_create = self.has_input(target, false);
        let has_optional = self.has_input(target, true);
        let [add, set, remove, delete, restore] = self.verb_gates(assoc);
        let filter = self.filter_type(target);
        let create_input = format!("{target}RequiredInput");
        let optional_input = format!("{target}OptionalInput");
        let update_name = format!("{model}{}Update", capitalize(rel_name));
        let select_name = format!("{model}{}Select", capitalize(rel_name));
        if has_optional {
            self.add(TypeDef::Input {
                one_of: false,
                name: update_name.clone(),
                description: Some(String::new()),
                fields: vec![
                    InputValue::new("where", TypeRef::named(&filter)).desc("This will apply a filter to your mutation"),
                    InputValue::new("input", TypeRef::named(&optional_input))
                        .desc("This will update the items that you targeted with the filter in the where element"),
                ],
            });
            self.add(TypeDef::Input {
                one_of: false,
                name: select_name.clone(),
                description: Some(String::new()),
                fields: vec![
                    InputValue::new("where", TypeRef::named(&filter))
                        .desc("Filter used to find the existing related elements to run relationship mutations on"),
                    InputValue::new("input", TypeRef::named(&optional_input)).desc(
                        "Relationship mutations to run on the selected elements. Scalar fields are ignored — the selected elements are not modified",
                    ),
                ],
            });
        }
        let collection = assoc.kind.is_collection();
        // through mode: add / set entries are `{ where, through }`
        let add_through = if self.through_mode(assoc) {
            Some(self.add_through_input(model, rel_name, assoc, &filter))
        } else {
            None
        };
        let list = |t: &str| TypeRef::named(t).list();
        let one = |t: &str| TypeRef::named(t);
        let mut verbs = Vec::new();
        let verb = |name: &str, ty: TypeRef, d: String| InputValue::new(name, ty).desc(d);
        if collection {
            if has_create {
                verbs.push(verb(
                    "create",
                    list(&create_input),
                    format!(
                        "This will create a new element with a relationship to the current {model}"
                    ),
                ));
            }
            if has_optional {
                verbs.push(verb("update", list(&update_name), format!("This will update any matching elements that have a relationship to the current {model}")));
            }
            let add_set = add_through.clone().unwrap_or_else(|| filter.clone());
            if add {
                verbs.push(verb(
                    "add",
                    list(&add_set),
                    if add_through.is_some() {
                        format!("This will add any matching existing elements (with optional through attributes) to the current {model}")
                    } else {
                        format!("This will add any matching elements with a relationship to the current {model}")
                    },
                ));
            }
            if set {
                verbs.push(verb(
                    "set",
                    list(&add_set),
                    if add_through.is_some() {
                        format!("This will replace the entire {rel_name} set with the matching existing elements (with optional through attributes)")
                    } else {
                        format!("This will replace the entire {rel_name} set with the matching existing elements")
                    },
                ));
            }
            if remove {
                verbs.push(verb("remove", list(&filter), format!("This will remove the relationship from any matching elements from the current {model}")));
            }
            if delete {
                verbs.push(verb("delete", list(&filter), format!("This will delete any matching elements that have a relationship with the current {model}")));
            }
            if restore {
                verbs.push(verb("restore", list(&filter), format!("This will restore any soft-deleted matching elements related to the current {model}")));
            }
            if has_optional {
                verbs.push(verb("select", list(&select_name), "This will find matching related elements and run relationship mutations on them without modifying the elements themselves".to_string()));
            }
        } else {
            if has_create {
                verbs.push(verb(
                    "create",
                    one(&create_input),
                    format!(
                        "This will create a new element with a relationship to the current {model}"
                    ),
                ));
            }
            if has_optional {
                verbs.push(verb("update", one(&update_name), format!("This will update any matching elements that have a relationship to the current {model}")));
            }
            if set {
                verbs.push(verb(
                    "set",
                    one(&filter),
                    format!(
                        "This will associate an existing matching element with the current {model}"
                    ),
                ));
            }
            if remove {
                verbs.push(verb(
                    "remove",
                    one("Boolean"),
                    format!(
                        "When true, this will disassociate the current {rel_name} from the {model}"
                    ),
                ));
            }
            if delete {
                verbs.push(verb("delete", one(&filter), format!("This will delete any matching elements that have a relationship with the current {model}")));
            }
            if restore {
                verbs.push(verb("restore", one(&filter), format!("This will restore the soft-deleted {rel_name} related to the current {model}")));
            }
            if has_optional {
                verbs.push(verb("select", one(&select_name), format!("This will find the matching related {rel_name} and run relationship mutations on it without modifying the element itself")));
            }
        }
        if verbs.is_empty() {
            return None;
        }
        let object = format!(
            "{model}{}{}",
            capitalize(rel_name),
            capitalize(assoc.kind.as_str())
        );
        let input_name = format!("{object}Input");
        self.add(TypeDef::Input {
            one_of: false,
            name: input_name.clone(),
            description: Some(String::new()),
            fields: verbs,
        });
        Some(
            InputValue::new(rel_name, TypeRef::named(input_name))
                .desc(format!("This is the mutation object for {object}")),
        )
    }

    /// `GQLT<Model>InstanceMutations`: one field per allowed transform
    /// (`Boolean`, or `GQLT<Model>Apply<Method>` of its arguments).
    fn instance_mutations_input(&mut self, model: &str) -> Option<String> {
        let def = self.model(model).definition.clone();
        let mut fields = Vec::new();
        for (method, decl) in &def.expose.instance_methods.mutations {
            if !self.gates.mutation_instance_method(model, method) {
                continue;
            }
            let description = def.comments.instance_methods.get(method).cloned();
            let deprecation = def
                .deprecations
                .instance_methods
                .get(method)
                .filter(|r| !r.is_empty())
                .or(decl.deprecated.as_ref())
                .cloned()
                .filter(|r| !r.is_empty());
            let ty = if decl.args.is_empty() {
                TypeRef::named("Boolean")
            } else {
                let name = format!("GQLT{model}Apply{}", capitalize(method));
                let fields = self.method_args(decl);
                self.add(TypeDef::Input {
                    one_of: false,
                    name: name.clone(),
                    description: None,
                    fields,
                });
                TypeRef::named(name)
            };
            let mut iv = InputValue::new(method.clone(), ty).maybe_desc(description);
            iv.deprecation = deprecation;
            fields.push(iv);
        }
        if fields.is_empty() {
            return None;
        }
        let name = format!("GQLT{model}InstanceMutations");
        self.add(TypeDef::Input {
            one_of: false,
            name: name.clone(),
            description: None,
            fields,
        });
        Some(name)
    }

    /// `<Model><Rel>AddThrough` (and its `<Model><Rel>ThroughInput`, when a
    /// join column may be written: `isThroughInputField`).
    fn add_through_input(
        &mut self,
        model: &str,
        rel_name: &str,
        assoc: &Association,
        filter: &str,
    ) -> String {
        let join = assoc.through.clone().expect("through");
        let jm = self.model(&join).clone();
        let join_keys = [
            assoc.foreign_key.clone(),
            assoc.other_key.clone().unwrap_or_default(),
        ];
        let mut through_fields = Vec::new();
        for (key, f) in &jm.fields {
            if join_keys.contains(key)
                || jm.definition.ignore_fields.contains(key)
                || f.primary_key
                || f.foreign_key
                || !self.gates.input_field(&join, key, false)
            {
                continue;
            }
            let ty = self.map_type(&f.data_type, &join, &format!("{key}Optional"));
            let mut iv = InputValue::new(key.clone(), TypeRef::named(ty)).maybe_desc(
                jm.definition
                    .comments
                    .fields
                    .get(key)
                    .cloned()
                    .or_else(|| f.description.clone()),
            );
            iv.deprecation = jm.field_deprecation(key);
            through_fields.push(iv);
        }
        let mut fields = vec![InputValue::new("where", TypeRef::named(filter))
            .desc("Filter used to find the existing elements to associate")];
        if !through_fields.is_empty() {
            let through_name = format!("{model}{}ThroughInput", capitalize(rel_name));
            self.add(TypeDef::Input {
                one_of: false,
                name: through_name.clone(),
                description: Some(format!("Column values written on the {join} join row")),
                fields: through_fields,
            });
            fields.push(
                InputValue::new("through", TypeRef::named(through_name)).desc(
                    "Attribute values to write on the join table for the associated elements",
                ),
            );
        }
        let name = format!("{model}{}AddThrough", capitalize(rel_name));
        self.add(TypeDef::Input {
            one_of: false,
            name: name.clone(),
            description: Some(String::new()),
            fields,
        });
        name
    }

    /// `createMutationModel`: the arguments the gates leave, or `None` when
    /// none are left.
    fn mutation_model(&mut self, model: &str) -> Option<F> {
        let filter = self.filter_type(model);
        let g = self.gates;
        let create = g.mutation_kind(model, MutationKind::Create) && self.has_input(model, false);
        let update_gate = g.mutation_kind(model, MutationKind::Update);
        let has_update_input = self.has_input(model, true);
        let delete = g.mutation_kind(model, MutationKind::Delete);
        let restore =
            g.mutation_kind(model, MutationKind::Restore) && self.model(model).soft_deletes();
        let mut args = Vec::new();
        if create {
            args.push(
                InputValue::new(
                    "create",
                    TypeRef::named(format!("{model}RequiredInput")).list(),
                )
                .desc(format!("This will create a new element for {model}")),
            );
        }
        if update_gate && has_update_input {
            args.push(
                InputValue::new(
                    "update",
                    TypeRef::named(format!("{model}UpdateInput")).list(),
                )
                .desc(format!("This will update a new element for {model}")),
            );
            args.push(InputValue::new("select", TypeRef::named(format!("{model}SelectInput")).list()).desc(format!(
                "This will find elements for {model} and run relationship mutations on them without modifying the elements themselves"
            )));
        }
        if delete {
            args.push(
                InputValue::new("delete", TypeRef::named(&filter).list())
                    .desc(format!("This will delete a new element for {model}")),
            );
        }
        if restore {
            args.push(
                InputValue::new("restore", TypeRef::named(filter).list()).desc(format!(
                    "This will restore soft-deleted elements for {model}"
                )),
            );
        }
        // CSV uploads beside the JSON lists they stand in for
        // (create-mutation-model.ts), where that list is present
        if self.csv_limits(model).is_some() && g.mutation_csv(model) {
            let uploads = [
                ("createCsv", "create", format!("A CSV file of {model} rows to create, one per line, with field names as the header")),
                ("updateCsv", "update", format!("A CSV file of {model} rows to update, matched on the `csv.keys` columns (default: the primary key)")),
                ("deleteCsv", "delete", format!("A CSV file of {model} rows to delete, holding only the `csv.keys` columns (default: the primary key)")),
            ];
            let mut any = false;
            for (name, base, desc) in uploads {
                if args.iter().any(|a| a.name == base) {
                    let upload = self.scalar(
                        "GQLTUpload",
                        gqlize_scalar("GQLTUpload").unwrap_or_default(),
                    );
                    args.push(InputValue::new(name, TypeRef::named(upload)).desc(desc));
                    any = true;
                }
            }
            if any {
                let options = self.csv_options();
                args.push(
                    InputValue::new("csv", TypeRef::named(options))
                        .desc("How the CSV uploads are read"),
                );
            }
        }
        // the `apply` argument (create-mutation-model.ts
        // `createInstanceMutationsInput`)
        let has_create_or_update = args
            .iter()
            .any(|a| a.name == "create" || a.name == "update");
        if has_create_or_update {
            if let Some(apply) = self.instance_mutations_input(model) {
                args.push(InputValue::new("apply", TypeRef::named(apply)).desc(format!(
                    "Instance-method transforms to run against each {model} being created or updated, before it is committed"
                )));
            }
        }
        if args.is_empty() {
            return None;
        }
        Some(Field {
            name: model.to_string(),
            description: None,
            args,
            ty: TypeRef::named(model).list(),
            deprecation: self.model(model).definition.model_deprecation(),
            resolve: Resolve::MutationModel {
                model: model.to_string(),
            },
        })
    }

    // ----- the data type mapper (sequelize adapter type-mapper.ts) --------------

    /// The GraphQL type of a column, as the Sequelize adapter maps it.
    /// `model` and `field` name a generated enum: `<Model><Field>Enum`.
    fn map_type(&mut self, t: &DataType, model: &str, field: &str) -> String {
        match t.name.as_str() {
            "BOOLEAN" => "Boolean".into(),
            "FLOAT" | "REAL" | "DOUBLE" => "Float".into(),
            "DATE" | "NOW" => self.scalar(
                "GQLTDate",
                "A special custom Scalar type for Dates that converts to a ISO formatted string ",
            ),
            "CHAR" | "STRING" | "TEXT" | "CITEXT" | "UUID" | "UUIDV4" | "UUIDV1" | "DATEONLY" | "TIME"
            | "BIGINT" | "DECIMAL" | "MACADDR" | "CIDR" | "INET" => "String".into(),
            "INTEGER" | "TINYINT" | "SMALLINT" | "MEDIUMINT" => "Int".into(),
            "JSON" | "JSONB" | "GEOMETRY" => {
                self.scalar("GQLTJson", "The `JSON` scalar type represents raw JSON as values.")
            }
            "BLOB" => self.scalar(
                "GQLTUpload",
                "The `Upload` scalar type represents a file upload promise that resolves an object containing `stream`, `filename`, `mimetype` and `encoding`.",
            ),
            "ENUM" => {
                let name = format!("{}{}Enum", capitalize(model), capitalize(field));
                let values = t
                    .args
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(|v| {
                        let name = sanitize_enum_value(v);
                        EnumValue {
                            value: (name != v).then(|| serde_json::Value::from(v)),
                            name,
                            description: None,
                            deprecation: None,
                        }
                    })
                    .collect();
                self.add(TypeDef::Enum {
                    name,
                    description: None,
                    values,
                })
            }
            other => {
                tracing::warn!(data_type = other, "gqlize: unknown data type; mapping it to String");
                "String".into()
            }
        }
    }

    /// A type a declaration names (`"[GQLTBigInt!]"`), with any of gqlize's
    /// own scalars it uses added to the schema.
    fn declared_type(&mut self, sdl: &str) -> TypeRef {
        let t = crate::gql::meta::parse_type_ref(sdl);
        if let Some(desc) = gqlize_scalar(t.named_type()) {
            let name = t.named_type().to_string();
            self.scalar(&name, desc);
        }
        t
    }

    fn scalar(&mut self, name: &str, description: &str) -> String {
        self.add(TypeDef::Scalar {
            name: name.into(),
            description: Some(description.into()),
        })
    }
}

/// gqlize's own scalars (graphql-types), by name: their descriptions.
pub fn gqlize_scalar(name: &str) -> Option<&'static str> {
    Some(match name {
        "GQLTBigInt" => "BigInt",
        "IP" => "A field whose value is a IPv4 or IPv6 address: https://en.wikipedia.org/wiki/IP_address",
        "GQLTJson" => "The `JSON` scalar type represents raw JSON as values.",
        "GQLTDate" => "A special custom Scalar type for Dates that converts to a ISO formatted string ",
        "GQLTUpload" => "The `Upload` scalar type represents a file upload promise that resolves an object containing `stream`, `filename`, `mimetype` and `encoding`.",
        _ => return None,
    })
}

/// graphql-types `sanitizeEnumValue`.
pub(crate) fn sanitize_enum_value(value: &str) -> String {
    let replaced: String = value
        .trim()
        .chars()
        .map(|c| match c {
            '¼' => "frac14".to_string(),
            '½' => "frac12".to_string(),
            '¾' => "frac34".to_string(),
            c if c == '_' || c.is_ascii_alphanumeric() => c.to_string(),
            _ => " ".to_string(),
        })
        .collect();
    let mut out = String::new();
    for (i, part) in replaced.split(' ').enumerate() {
        if i == 0 {
            out.push_str(part);
        } else {
            out.push_str(&capitalize(part));
        }
    }
    if out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}
