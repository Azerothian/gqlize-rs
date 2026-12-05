//! The GraphQL projection of the model layer: connections, `pageInfo`,
//! cursors, `required` / `include` planning, `node`, and mutations, over
//! ormize's reader and writer. Rules cite
//! `docs/gqlize-spec/reads.md`.

use std::collections::HashMap;
use std::sync::Arc;

use ormize::definition::RelationshipKind;
use ormize::entity::Db;
use ormize::model::Event;
use ormize::model::{Model, Registry};
use ormize::permission::{Gates, Permission, ScopeOperation};
use ormize::read::{Deleted, JoinCount, ListQuery, Reader, Required};
use ormize::scope::{self as orm_scope, ScopeCx};
use ormize::write::{KeyTranslator, MutationArgs, Writer};
use ormize::OrmError;
use sea_orm::DatabaseConnection;
use serde_json::{Map, Value};

use crate::ids::GlobalIds;

/// A row: gqlize field name → value.
pub type Row = Map<String, Value>;

/// How a relationship below a root-list row was asked for (`include`
/// argument entries, merged per relationship).
#[derive(Debug, Clone, Default)]
pub struct IncludeDesc {
    /// `None`: not given (an explicit include defaults to required).
    pub required: Option<bool>,
    pub separate: bool,
    pub where_: Option<Value>,
    pub deleted: Option<Deleted>,
}

/// A row of a model, with how it was loaded.
#[derive(Debug, Clone)]
pub struct RowObj {
    pub model: String,
    pub row: Row,
    /// Loaded by a root list (gqlize eager-loads relationships below it).
    pub eager: bool,
    /// The root `include` argument, by relationship.
    pub includes: HashMap<String, IncludeDesc>,
    /// The relationships a root list's eager JOIN loaded below this row.
    pub preload: Option<Arc<Preload>>,
}

/// What an eager find JOINed below a row, by relationship: the related
/// rows in the JOIN's own order (what orders a JOINed collection in gqlize),
/// each with what was JOINed below it.
#[derive(Debug, Default)]
pub struct Preload(pub HashMap<String, Vec<(Row, Arc<Preload>)>>);

impl RowObj {
    pub fn plain(model: &str, row: Row) -> Self {
        RowObj {
            model: model.to_string(),
            row,
            eager: false,
            includes: HashMap::new(),
            preload: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Edge {
    pub node: RowObj,
    pub cursor: String,
    /// The join row behind a through-mode belongsToMany link.
    pub through: Option<RowObj>,
}

#[derive(Debug, Clone)]
pub struct ConnPage {
    pub edges: Vec<Edge>,
    pub total: Option<i64>,
    pub has_next: bool,
    pub has_previous: bool,
}

/// The engine behind one schema.
#[derive(Clone)]
pub struct Engine {
    pub registry: Arc<Registry>,
    /// The SeaORM connection, when the engine was built on one
    /// ([`Engine::new`]).
    pub conn: Option<DatabaseConnection>,
    /// The ormize adapter connection every read and write runs on (SeaORM's,
    /// or any other: [`Engine::with_pool`]).
    pub pool: ormize::adapter::Pool,
    /// gqlize's `options.permission` (gates re-checked per request, `scope`).
    pub permission: Option<Arc<dyn Permission>>,
    /// The models the schema publishes (the folded `model` gate).
    visible: std::collections::HashSet<String>,
    /// gqlize `onScopeMiss`.
    pub on_scope_miss: orm_scope::ScopeMiss,
    /// Postgres row-level security: how a request's role and settings are
    /// found.
    pub rls: Option<ormize::rls::runtime::RlsConfig>,
    /// gqlize `options.id`.
    pub id_codec: Arc<dyn crate::codec::IdCodec>,
    /// gqlize `options.cursor`.
    pub cursor_codec: Arc<dyn crate::codec::CursorCodec>,
    /// gqlize `options.csv`: CSV on, and its instance-wide limits.
    pub csv: Option<ormize::csv::CsvLimits>,
    /// Write directly to models a registered mutation plugin claims
    /// (`ScopeCx::direct`), instead of handing the writes to the plugin.
    /// `false` (the default) for an engine serving clients; `true` only for
    /// the trusted executor that runs the writes a plugin handed off (a
    /// system or worker process). [`crate::exec::Request::direct`] overrides
    /// it per request.
    pub direct: bool,
}

/// A resolver's error: a message and optional `extensions` (the executor
/// adds locations and the path).
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub message: String,
    pub extensions: Option<Map<String, Value>>,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Error {
            message: message.into(),
            extensions: None,
        }
    }
}

pub fn gql_error(message: impl Into<String>, extensions: &[(&str, Value)]) -> Error {
    let mut e = Error::new(message);
    if !extensions.is_empty() {
        e.extensions = Some(
            extensions
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        );
    }
    e
}

/// An [`OrmError`] as a GraphQL error (message + extensions).
pub fn orm_error(e: OrmError) -> Error {
    Error {
        message: e.message,
        extensions: e.extensions.filter(|x| !x.is_empty()),
    }
}

/// What the executor tells a resolver about the selection below its field
/// (a look-ahead): fields by name with their coerced arguments, fragments
/// merged.
#[derive(Debug, Clone, Default)]
pub struct Sel {
    pub name: String,
    pub args: Map<String, Value>,
    pub children: Vec<Sel>,
}

impl Sel {
    pub fn selection_set(&self) -> impl Iterator<Item = &Sel> {
        self.children.iter()
    }
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// gqlize `clampPageSize`.
pub fn clamp_page_size(v: Option<&Value>) -> u64 {
    match v.and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    }) {
        Some(n) if n > 0 => (n as u64).min(1000),
        _ => 100,
    }
}

fn arg<'a>(args: &'a Map<String, Value>, k: &str) -> Option<&'a Value> {
    args.get(k).filter(|v| !v.is_null())
}

/// `orderBy` enum names → `(field, descending)`.
fn order_by(args: &Map<String, Value>) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    if let Some(Value::Array(list)) = arg(args, "orderBy") {
        for v in list {
            if let Some(s) = v.as_str() {
                if let Some(f) = s.strip_suffix("DESC") {
                    out.push((f.to_string(), true));
                } else if let Some(f) = s.strip_suffix("ASC") {
                    out.push((f.to_string(), false));
                }
            }
        }
    }
    out
}

/// The decoded cursor index of `after` / `before`, checked against `name`.
fn cursor_index(
    codec: &dyn crate::codec::CursorCodec,
    name: &str,
    args: &Map<String, Value>,
    which: &str,
) -> Result<Option<i64>, Error> {
    let Some(v) = arg(args, which) else {
        return Ok(None);
    };
    let s = v.as_str().unwrap_or_default();
    match codec.decode(s) {
        None => Err(Error::new("Invalid cursor")),
        Some((conn, idx)) => {
            // only the cursor in `after || before` is checked for its connection
            let checked = if arg(args, "after").is_some() {
                "after"
            } else {
                "before"
            };
            if which == checked && conn != name {
                return Err(Error::new(format!(
                    "Cursor does not belong to the {name} connection"
                )));
            }
            Ok(Some(idx))
        }
    }
}

/// Paging decided from the args: `(limit, offset)`.
struct Paging {
    limit: u64,
    offset: u64,
    after: Option<i64>,
    before: Option<i64>,
}

fn paging(
    codec: &dyn crate::codec::CursorCodec,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Paging, Error> {
    let after = cursor_index(codec, name, args, "after")?;
    let before = cursor_index(codec, name, args, "before")?;
    let mut limit = clamp_page_size(arg(args, "first").or(arg(args, "last")));
    let mut offset = 0u64;
    if let Some(a) = after {
        offset = (a + 1).max(0) as u64;
    } else if let Some(b) = before {
        offset = (b - limit as i64).max(0) as u64;
        limit = limit.min(b.max(0) as u64);
    }
    Ok(Paging {
        limit,
        offset,
        after,
        before,
    })
}

/// R1.15–R1.18: edges, cursors and flags for a page starting at `rows`.
fn page(
    codec: &dyn crate::codec::CursorCodec,
    name: &str,
    args: &Map<String, Value>,
    p: &Paging,
    rows: Vec<RowObj>,
    total: i64,
) -> ConnPage {
    let first_last = clamp_page_size(arg(args, "first").or(arg(args, "last"))) as i64;
    let page_offset: i64 = if let Some(a) = p.after {
        a + 1
    } else if let Some(b) = p.before {
        (b - first_last.min(b)).max(0)
    } else if arg(args, "last").is_some() {
        (total - clamp_page_size(arg(args, "last")) as i64).max(0)
    } else {
        0
    };
    let edges: Vec<Edge> = rows
        .into_iter()
        .enumerate()
        .map(|(i, node)| Edge {
            cursor: codec.encode(name, i as i64 + page_offset),
            node,
            through: None,
        })
        .collect();
    let (has_previous, has_next) = if edges.is_empty() {
        (false, false)
    } else {
        let first_index = page_offset;
        let last_index = page_offset + edges.len() as i64 - 1;
        (first_index > 0, last_index < total - 1)
    };
    ConnPage {
        edges,
        total: Some(total),
        has_next,
        has_previous,
    }
}

/// The child selection named `name`, if selected.
fn child<'a>(field: &'a Sel, name: &str) -> Option<&'a Sel> {
    field.children.iter().find(|f| f.name == name)
}

fn sel_args(f: &Sel) -> Map<String, Value> {
    f.args.clone()
}

/// The node selection below a connection field (`edges { node { ... } }`).
fn node_sel(field: &Sel) -> Option<&Sel> {
    child(field, "edges").and_then(|e| child(e, "node"))
}

/// The sequelize adapter's `selectedAttributes`: every primary key, the
/// selected columns, the keys selected relationships resolve through, the
/// sort columns, and what selected exposed methods declare in `fields`
/// (`"*"`: no narrowing). `None` (no selection) loads every column.
/// Sequelize `selectedAttributes`: the primary key first, then the kept
/// fields in reverse declaration order (each was `unshift`ed); every field
/// when the selection does not narrow.
fn sequelize_attributes(
    m: &Model,
    kept: &Option<std::collections::HashSet<String>>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for f in m.fields.values() {
        if f.primary_key || kept.as_ref().is_some_and(|k| !k.contains(&f.name)) {
            continue;
        }
        out.insert(0, f.name.clone());
    }
    for pk in m.primary_keys.iter().rev() {
        out.insert(0, pk.clone());
    }
    out
}

/// A key as a map key (`1` and `"1"` alike).
fn key_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

/// What was JOINed below `row` (one of `pre`'s rows, found by key).
fn preload_of(pre: &[(Row, Arc<Preload>)], m: &Model, row: &Row) -> Option<Arc<Preload>> {
    let key = key_of(row.get(&m.primary_key));
    pre.iter()
        .find(|(r, _)| key_of(r.get(&m.primary_key)) == key)
        .map(|(_, p)| p.clone())
}

fn projection(
    m: &Model,
    node: Option<&Sel>,
    order: &[(String, bool)],
) -> Option<std::collections::HashSet<String>> {
    let node = node?;
    let mut set: std::collections::HashSet<String> = m.primary_keys.iter().cloned().collect();
    for c in &node.children {
        let n = c.name.as_str();
        if m.fields.contains_key(n) {
            set.insert(n.to_string());
        }
        if let Some(a) = m.associations.get(n) {
            set.insert(if a.kind == RelationshipKind::BelongsTo {
                a.foreign_key.clone()
            } else {
                a.source_key.clone()
            });
        }
        if let Some(d) = m.definition.expose.instance_methods.query.get(n) {
            match &d.fields {
                Some(Value::String(s)) if s == "*" => return None,
                Some(Value::Array(cols)) => {
                    set.extend(cols.iter().filter_map(|c| c.as_str().map(str::to_string)))
                }
                _ => {}
            }
        }
    }
    for (f, _) in ormize::read::expand_order(m, order) {
        set.insert(f);
    }
    Some(set)
}

/// A row narrowed to a projection.
fn narrow(mut row: Row, proj: &Option<std::collections::HashSet<String>>) -> Row {
    if let Some(p) = proj {
        row.retain(|k, _| p.contains(k));
    }
    row
}

/// `throughOrderBy` enum names → `(field, descending)`.
fn through_order_by(args: &Map<String, Value>) -> Vec<(String, bool)> {
    let mut a = Map::new();
    if let Some(v) = args.get("throughOrderBy") {
        a.insert("orderBy".into(), v.clone());
    }
    order_by(&a)
}

/// ormize `compareValues`: absent values last.
fn compare_values(a: Option<&Value>, b: Option<&Value>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let absent = |v: Option<&Value>| v.is_none_or(|x| x.is_null());
    match (absent(a), absent(b)) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => {
            let (a, b) = (a.expect("present"), b.expect("present"));
            match (a.as_f64(), b.as_f64()) {
                (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
                _ => a
                    .as_str()
                    .unwrap_or_default()
                    .cmp(b.as_str().unwrap_or_default()),
            }
        }
    }
}

fn child_of<'a>(field: &'a Sel, name: &str) -> Option<&'a Sel> {
    child(field, name)
}

/// The `deleted` argument (`GQLTDeletedFilter`).
fn deleted_of(v: Option<&Value>) -> Option<Deleted> {
    match v.and_then(|v| v.as_str()) {
        Some("INCLUDE") => Some(Deleted::Include),
        Some("ONLY") => Some(Deleted::Only),
        Some("EXCLUDE") => Some(Deleted::Exclude),
        _ => None,
    }
}

fn truthy(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Bool(true)))
}

impl Engine {
    /// An engine on a SeaORM connection.
    pub fn new(registry: Arc<Registry>, conn: DatabaseConnection) -> Self {
        let mut e = Self::with_pool(registry, ormize::adapter::sea_orm::pool(conn.clone()));
        e.conn = Some(conn);
        e
    }

    /// Send reads outside a transaction to `replicas` (round robin), and
    /// everything else to the engine's connection, as Sequelize's
    /// `replication` option ([`ormize::adapter::replicas::ReadReplicas`]).
    pub fn with_read_replicas(mut self, replicas: Vec<ormize::adapter::Pool>) -> Self {
        if !replicas.is_empty() {
            self.pool = ormize::adapter::replicas::ReadReplicas::new(self.pool, replicas);
        }
        self
    }

    /// An engine on any ormize adapter connection (Diesel's, say). Models
    /// built from SeaORM entities need SeaORM's ([`Engine::new`]).
    pub fn with_pool(registry: Arc<Registry>, pool: ormize::adapter::Pool) -> Self {
        let visible = registry.models.keys().cloned().collect();
        Engine {
            registry,
            pool,
            conn: None,
            permission: None,
            visible,
            on_scope_miss: Default::default(),
            rls: None,
            id_codec: Arc::new(crate::codec::RelayIdCodec),
            cursor_codec: Arc::new(crate::codec::RelayCursorCodec),
            csv: None,
            direct: false,
        }
    }

    /// The engine under a schema's options: its permission bag, codecs and
    /// CSV limits. [`crate::exec::Executor::new`] does this itself with the
    /// options the schema was built with; call it only to use an engine
    /// without an executor.
    pub fn with_options(self, options: &crate::SchemaOptions) -> Self {
        self.with_runtime(&crate::schema::Runtime::of(options))
    }

    /// The engine under a schema's run-time options
    /// ([`crate::ir::SchemaIr::runtime`]); unset codecs are relay's.
    pub fn with_runtime(self, runtime: &crate::schema::Runtime) -> Self {
        let mut e = self.with_permission(runtime.permission.clone());
        e.id_codec = runtime
            .id
            .clone()
            .unwrap_or_else(|| Arc::new(crate::codec::RelayIdCodec));
        e.cursor_codec = runtime
            .cursor
            .clone()
            .unwrap_or_else(|| Arc::new(crate::codec::RelayCursorCodec));
        e.csv = runtime.csv;
        e
    }

    /// Write directly to models a mutation plugin claims (see
    /// [`Engine::direct`]). For the plugin's own, trusted executor only.
    pub fn with_direct(mut self, direct: bool) -> Self {
        self.direct = direct;
        self
    }

    /// The engine under a permission bag (the one the schema was built with).
    pub fn with_permission(mut self, permission: Option<Arc<dyn Permission>>) -> Self {
        self.visible = crate::schema::visible_models(&self.registry, Gates(permission.as_deref()));
        self.permission = permission;
        self
    }

    /// The scope inputs of one request.
    pub fn scope_cx(&self, context: Value) -> ScopeCx {
        ScopeCx {
            permission: self.permission.clone(),
            context,
            on_miss: self.on_scope_miss,
            filters: self
                .registry
                .models
                .values()
                .any(|m| !m.definition.options.filters.is_empty()),
            bypass: Default::default(),
            txn: None,
            batches: Default::default(),
            read_wrap: false,
            rls_identity: None,
            after_commit: Default::default(),
            queries: Default::default(),
            trace: None,
            // an engine serving requests hands claimed writes to the
            // registry's mutation plugin; a plugin's own executor writes them
            direct: self.direct,
        }
    }

    fn gates(&self) -> Gates<'_> {
        Gates(self.permission.as_deref())
    }

    /// A request's reader: the read cache's `vary` worked out from its
    /// context.
    fn reader_for(&self, sc: &ScopeCx) -> Reader<'_> {
        let mut r = self.reader();
        r.read_wrap = sc.read_wrap;
        r.rls_identity = sc.rls_identity.clone();
        r.queries = Some(sc.queries.clone());
        if let Some(vary) = self
            .registry
            .cache
            .as_ref()
            .and_then(|c| c.options.vary.clone())
        {
            r.vary = Some(vary(&sc.context));
        }
        r
    }

    fn reader(&self) -> Reader<'_> {
        Reader::new(&self.registry, self.pool.backend())
    }

    fn ids(&self, report_as: Option<&str>) -> GlobalIds<'_> {
        GlobalIds {
            registry: &self.registry,
            report_as: report_as.map(str::to_string),
            codec: &*self.id_codec,
        }
    }

    fn model(&self, name: &str) -> Result<&Model, Error> {
        self.registry
            .model(name)
            .ok_or_else(|| Error::new(format!("unknown model {name}")))
    }

    /// The connection a request reads through: its RLS transaction, if any.
    fn db_for<'a>(&'a self, sc: &'a ScopeCx) -> Db<'a> {
        match &sc.txn {
            Some(t) => t.connection(),
            None => &*self.pool,
        }
    }

    /// Whether requests run under Postgres row-level security: an
    /// [`RlsConfig`](ormize::rls::runtime::RlsConfig) is set and the backend
    /// is Postgres. Setting `rls` is the switch: every request then runs in
    /// one transaction with its role and settings, whichever models declare
    /// policies (a model's `options.rls` decides only the policies and DDL
    /// `rls:sql` prints for its table).
    pub fn rls_active(&self) -> bool {
        self.rls.is_some() && self.pool.backend() == ormize::adapter::Backend::Postgres
    }

    /// A primary or foreign key as a global id; `None` for null / `""`.
    pub fn global_id(&self, obj: &RowObj, field: &str, type_name: &str) -> Option<String> {
        match obj.row.get(field)? {
            Value::Null => None,
            Value::String(s) if s.is_empty() => None,
            Value::String(s) => self.id_codec.encode(type_name, s).ok(),
            other => self.id_codec.encode(type_name, &other.to_string()).ok(),
        }
    }

    pub fn output_value(&self, obj: &RowObj, field: &str) -> Value {
        let v = obj.row.get(field).cloned().unwrap_or(Value::Null);
        match self.registry.model(&obj.model).and_then(|m| m.field(field)) {
            Some(meta) => crate::values::serialize(&meta.data_type, v),
            None => v,
        }
    }

    /// gqlize `definition.before` with `Events.QUERY`: the hook sees
    /// `{where, limit, offset}` and its answer is the query, with the scope
    /// re-asserted (`reassertRowScope`).
    fn before_query(
        &self,
        m: &Model,
        q: &mut ListQuery,
        args: &Map<String, Value>,
        sc: &ScopeCx,
        scope_where: Option<&Value>,
    ) -> Result<(), Error> {
        if m.methods.before.is_none() {
            return Ok(());
        }
        let params = serde_json::json!({ "where": q.where_, "limit": q.limit, "offset": q.offset });
        let out = m
            .before(
                Event::Query,
                params,
                &Value::Object(args.clone()),
                &sc.context,
            )
            .map_err(orm_error)?;
        q.where_ = out.get("where").cloned().filter(|w| !w.is_null());
        q.limit = out.get("limit").and_then(|v| v.as_u64()).or(q.limit);
        q.offset = out.get("offset").and_then(|v| v.as_u64()).or(q.offset);
        if let Some(w) = scope_where {
            q.where_ = orm_scope::merge_where(q.where_.take(), Some(w));
        }
        Ok(())
    }

    /// gqlize `processAfter` on every edge (`Events.OUTPUT`), and the join
    /// model's on each edge's `through` row.
    pub fn after_page(
        &self,
        model: &str,
        page: &mut ConnPage,
        args: &Map<String, Value>,
        sc: &ScopeCx,
    ) -> Result<(), Error> {
        let m = self.model(model)?;
        let a = Value::Object(args.clone());
        for e in page.edges.iter_mut() {
            if m.methods.after.is_some() {
                if let Value::Object(o) = m
                    .after(
                        Event::Output,
                        Value::Object(e.node.row.clone()),
                        &a,
                        &sc.context,
                    )
                    .map_err(orm_error)?
                {
                    e.node.row = o;
                }
            }
            if let Some(t) = e.through.as_mut() {
                let jm = self.model(&t.model)?;
                if jm.methods.after.is_some() {
                    if let Value::Object(o) = jm
                        .after(Event::Output, Value::Object(t.row.clone()), &a, &sc.context)
                        .map_err(orm_error)?
                    {
                        t.row = o;
                    }
                }
            }
        }
        Ok(())
    }

    /// `processAfter` on one row.
    fn after_row(
        &self,
        obj: RowObj,
        event: Event,
        args: &Map<String, Value>,
        sc: &ScopeCx,
    ) -> Result<RowObj, Error> {
        let m = self.model(&obj.model)?;
        if m.methods.after.is_none() {
            return Ok(obj);
        }
        let out = m
            .after(
                event,
                Value::Object(obj.row.clone()),
                &Value::Object(args.clone()),
                &sc.context,
            )
            .map_err(orm_error)?;
        Ok(match out {
            Value::Object(o) => RowObj { row: o, ..obj },
            _ => obj,
        })
    }

    /// The model's read scope: `Err(())` when denied, `Ok(None)` unscoped.
    fn read_scope(&self, sc: &ScopeCx, model: &str) -> Result<Result<Option<Value>, ()>, Error> {
        if !sc.active() {
            return Ok(Ok(None));
        }
        sc.where_for(&self.registry, model, ScopeOperation::Read)
            .map_err(orm_error)
    }

    /// `{<pk>: {in: []}}`: "no rows" in the model's own vocabulary.
    fn match_nothing(&self, model: &str) -> Option<Value> {
        let pk = &self.registry.model(model)?.primary_key;
        Some(serde_json::json!({ pk: { "in": [] } }))
    }

    fn decode_where(&self, model: &str, w: Option<&Value>) -> Result<Option<Value>, Error> {
        match w {
            Some(w) if !w.is_null() => {
                Ok(Some(self.ids(None).where_(model, w).map_err(orm_error)?))
            }
            _ => Ok(None),
        }
    }

    /// The root `include` argument as descriptors, plus the required filters
    /// it and the selection imply (R4.2–R4.4).
    /// The relationships gqlize's root find JOINs (its Sequelize `include`
    /// tree: `include` entries that are not `separate`, and the relations the
    /// selection eager-loads), for counting join rows as Sequelize's `count`
    /// does. `required_only`: just the required top-level ones (ormize's
    /// `countableFrom`, the count an inline-count backend falls back to).
    fn join_plan(
        &self,
        sc: &ScopeCx,
        m: &Model,
        field: &Sel,
        includes: &HashMap<String, IncludeDesc>,
        required: &[Required],
        required_only: bool,
    ) -> Result<Vec<JoinCount>, Error> {
        let node = child(field, "edges").and_then(|e| child(e, "node"));
        let mut out: Vec<JoinCount> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for (rel, d) in includes {
            if !d.separate && !names.contains(rel) {
                names.push(rel.clone());
            }
        }
        if let Some(node) = &node {
            for sel in node.selection_set() {
                if m.associations.contains_key(sel.name()) && !names.iter().any(|n| n == sel.name())
                {
                    names.push(sel.name().to_string());
                }
            }
        }
        // in the include tree's order: `include` entries, then the selection
        names.sort_by_key(|n| m.associations.get_index_of(n.as_str()));
        for rel in names {
            let assoc = &m.associations[&rel];
            let req = required.iter().find(|r| r.relationship == rel);
            if required_only && req.is_none() {
                continue;
            }
            let sel = node
                .as_ref()
                .and_then(|n| n.selection_set().find(|s| s.name() == rel));
            let from_include = includes.get(&rel).filter(|d| !d.separate);
            let selected = sel.filter(|s| {
                if !assoc.kind.is_collection() {
                    return true;
                }
                let a = sel_args(s);
                let req = truthy(a.get("required"));
                let paginated = ["first", "last", "after", "before"]
                    .iter()
                    .any(|k| arg(&a, k).is_some());
                child(s, "edges").is_some() && !(paginated && !req)
            });
            if from_include.is_none() && selected.is_none() && req.is_none() {
                continue;
            }
            let (where_, deleted) = match req {
                Some(r) => (r.where_.clone(), r.deleted),
                None => {
                    let a = selected.map(sel_args).unwrap_or_default();
                    let w = merge_where(
                        from_include.and_then(|d| d.where_.clone()),
                        self.decode_where(&assoc.target, a.get("where"))?,
                    );
                    let w = match self.read_scope(sc, &assoc.target)? {
                        Err(()) => merge_where(w, self.match_nothing(&assoc.target)),
                        Ok(Some(s)) => orm_scope::merge_where(w, Some(&s)),
                        Ok(None) => w,
                    };
                    let deleted = deleted_of(a.get("deleted"))
                        .or(from_include.and_then(|d| d.deleted))
                        .unwrap_or_default();
                    (w, deleted)
                }
            };
            let children = match selected {
                Some(s) if !required_only => {
                    let target = self.model(&assoc.target)?;
                    // a single relation's selection is the target itself
                    let wrapped;
                    let below = if assoc.kind.is_collection() {
                        s
                    } else {
                        wrapped = Sel {
                            name: s.name.clone(),
                            args: Map::new(),
                            children: vec![Sel {
                                name: "edges".into(),
                                args: Map::new(),
                                children: vec![Sel {
                                    name: "node".into(),
                                    args: Map::new(),
                                    children: s.children.clone(),
                                }],
                            }],
                        };
                        &wrapped
                    };
                    let nested_required: Vec<Required> =
                        self.plan_required_below(sc, target, below)?;
                    self.join_plan(sc, target, below, &HashMap::new(), &nested_required, false)?
                }
                _ => vec![],
            };
            out.push(JoinCount {
                rel,
                required: req.is_some(),
                where_,
                deleted,
                children,
            });
        }
        Ok(out)
    }

    /// The required relations a nested selection asks for (`required: true`).
    fn plan_required_below(
        &self,
        sc: &ScopeCx,
        m: &Model,
        field: &Sel,
    ) -> Result<Vec<Required>, Error> {
        let mut out = Vec::new();
        let Some(node) = child(field, "edges").and_then(|e| child(e, "node")) else {
            return Ok(out);
        };
        for sel in node.selection_set() {
            let Some(assoc) = m.associations.get(sel.name()) else {
                continue;
            };
            let a = sel_args(sel);
            if !truthy(a.get("required")) {
                continue;
            }
            let w = self.decode_where(&assoc.target, a.get("where"))?;
            let w = match self.read_scope(sc, &assoc.target)? {
                Err(()) => merge_where(w, self.match_nothing(&assoc.target)),
                Ok(Some(s)) => orm_scope::merge_where(w, Some(&s)),
                Ok(None) => w,
            };
            out.push(Required {
                relationship: sel.name().to_string(),
                where_: w,
                nested: vec![],
                deleted: deleted_of(a.get("deleted")).unwrap_or_default(),
            });
        }
        Ok(out)
    }

    fn plan_root(
        &self,
        sc: &ScopeCx,
        m: &Model,
        args: &Map<String, Value>,
        field: &Sel,
    ) -> Result<(HashMap<String, IncludeDesc>, Vec<Required>), Error> {
        let mut includes: HashMap<String, IncludeDesc> = HashMap::new();
        if let Some(Value::Array(list)) = arg(args, "include") {
            for entry in list {
                let Some(o) = entry.as_object() else { continue };
                for (rel, desc) in o {
                    let Some(assoc) = m.associations.get(rel) else {
                        continue;
                    };
                    let d = desc.as_object().cloned().unwrap_or_default();
                    let w = self.decode_where(&assoc.target, d.get("where"))?;
                    let e = includes.entry(rel.clone()).or_default();
                    if let Some(Value::Bool(b)) = d.get("required") {
                        e.required = Some(e.required.unwrap_or(false) || *b);
                    }
                    e.separate |= truthy(d.get("separate"));
                    if let Some(del) = deleted_of(d.get("deleted")) {
                        e.deleted = Some(del);
                    }
                    e.where_ = merge_where(e.where_.take(), w);
                }
            }
        }
        // scopeIncludePlan: an include whose target is denied outright drops
        // out (a required one keeps filtering, matching nothing); a scoped one
        // is required only when it said so
        let mut denied: Vec<String> = Vec::new();
        for (rel, d) in includes.iter_mut() {
            let target = &m.associations[rel].target;
            match self.read_scope(sc, target)? {
                Err(()) => denied.push(rel.clone()),
                Ok(Some(_)) => d.required = Some(d.required == Some(true)),
                Ok(None) => {}
            }
        }
        for rel in &denied {
            if includes.get(rel).is_some_and(|d| d.required != Some(true)) {
                includes.remove(rel);
            }
        }
        // the selection below `edges { node { ... } }`
        let node = child(field, "edges").and_then(|e| child(e, "node"));
        let mut required = Vec::new();
        let mut selected_with_edges: Vec<String> = Vec::new();
        if let Some(node) = &node {
            for sel in node.selection_set() {
                let Some(assoc) = m.associations.get(sel.name()) else {
                    continue;
                };
                let a = sel_args(sel);
                let req = truthy(a.get("required"));
                if assoc.kind.is_collection() {
                    let paginated = ["first", "last", "after", "before"]
                        .iter()
                        .any(|k| arg(&a, k).is_some());
                    let has_edges = child(sel, "edges").is_some();
                    let planned = !(!has_edges && !req) && !(paginated && !req);
                    if has_edges && planned {
                        selected_with_edges.push(sel.name().to_string());
                    }
                    if req {
                        let w = self.decode_where(&assoc.target, a.get("where"))?;
                        let w =
                            merge_where(includes.get(sel.name()).and_then(|i| i.where_.clone()), w);
                        required.push(Required {
                            relationship: sel.name().to_string(),
                            where_: w,
                            nested: vec![],
                            deleted: deleted_of(a.get("deleted")).unwrap_or_default(),
                        });
                    }
                } else if req {
                    let w = includes.get(sel.name()).and_then(|i| i.where_.clone());
                    required.push(Required {
                        relationship: sel.name().to_string(),
                        where_: w,
                        nested: vec![],
                        deleted: deleted_of(a.get("deleted")).unwrap_or_default(),
                    });
                }
            }
        }
        // explicit includes: required unless `required: false`, or selected
        // with edges (the selection plan makes it a LEFT JOIN)
        for (rel, d) in &includes {
            if required.iter().any(|r| &r.relationship == rel) || d.separate {
                continue;
            }
            let effective = if selected_with_edges.contains(rel) {
                d.required.unwrap_or(false)
            } else {
                d.required.unwrap_or(true)
            };
            if effective {
                required.push(Required {
                    relationship: rel.clone(),
                    where_: d.where_.clone(),
                    nested: vec![],
                    deleted: d.deleted.unwrap_or_default(),
                });
            }
        }
        // every required relation filters through its target's read scope
        for r in required.iter_mut() {
            let target = m.associations[&r.relationship].target.clone();
            match self.read_scope(sc, &target)? {
                Err(()) => r.where_ = merge_where(r.where_.take(), self.match_nothing(&target)),
                Ok(Some(w)) => r.where_ = orm_scope::merge_where(r.where_.take(), Some(&w)),
                Ok(None) => {}
            }
        }
        Ok((includes, required))
    }

    pub async fn root_list(
        &self,
        sc: &ScopeCx,
        name: &str,
        model: &str,
        args: &Map<String, Value>,
        field: &Sel,
    ) -> Result<ConnPage, Error> {
        let m = self.model(model)?;
        let mut where_ = self.decode_where(model, arg(args, "where"))?;
        let p = paging(&*self.cursor_codec, name, args)?;
        let mut scope_where = None;
        match self.read_scope(sc, model)? {
            // denied outright: an empty page, as a caller with no rows sees
            Err(()) => return Ok(page(&*self.cursor_codec, name, args, &p, vec![], 0)),
            Ok(Some(w)) => {
                where_ = orm_scope::merge_where(where_, Some(&w));
                scope_where = Some(w);
            }
            Ok(None) => {}
        }
        let (includes, required) = self.plan_root(sc, m, args, field)?;
        // a backend without an inline count (MySQL) answers `total` with a
        // separate COUNT over the find's whole include tree (join rows); the
        // others fall back to one over its required includes
        let inline_count = self.pool.backend() != ormize::adapter::Backend::MySql;
        let joins_all = self.join_plan(sc, m, field, &includes, &required, false)?;
        let joins_required = self.join_plan(sc, m, field, &includes, &required, true)?;
        let count_joins = if inline_count {
            &joins_required
        } else {
            &joins_all
        };
        let mut q = ListQuery {
            where_,
            order: order_by(args),
            limit: Some(p.limit),
            offset: Some(p.offset),
            required,
            deleted: deleted_of(arg(args, "deleted")).unwrap_or_default(),
            ..Default::default()
        };
        let reader = self.reader_for(sc);
        let count_q = ListQuery {
            limit: None,
            offset: None,
            order: vec![],
            ..q.clone()
        };
        let count = || async {
            reader
                .count_join_rows(self.db_for(sc), model, &count_q, count_joins)
                .await
                .map(|n| n as i64)
                .map_err(orm_error)
        };
        // selecting `csv` counts as selecting rows
        if child(field, "edges").is_none() && child(field, "csv").is_none() {
            // count only (R1.11)
            let total = count().await?;
            return Ok(ConnPage {
                edges: vec![],
                total: Some(total),
                has_next: false,
                has_previous: false,
            });
        }
        if arg(args, "last").is_some() && p.after.is_none() && p.before.is_none() {
            // R1.10: count first, then take the end
            let pre = count().await?;
            q.offset = Some((pre - p.limit as i64).max(0) as u64);
        }
        // `definition.before` (QUERY) reshapes the fetch, not the count
        self.before_query(m, &mut q, args, sc, scope_where.as_ref())?;
        // a selected exposed method's `input`, once per occurrence, after
        // `before`; what it narrows the count narrows too
        let methods: Vec<&Sel> = node_sel(field)
            .map(|n| {
                n.children
                    .iter()
                    .filter(|c| {
                        m.definition
                            .expose
                            .instance_methods
                            .query
                            .contains_key(&c.name)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut reshaped = false;
        for c in &methods {
            let Some(input) = m.methods.inputs.get(&c.name) else {
                continue;
            };
            let params =
                serde_json::json!({ "where": q.where_, "limit": q.limit, "offset": q.offset });
            let out = input(ormize::model::MethodInputCall {
                params,
                args: Value::Object(c.args.clone()),
                context: sc.context.clone(),
            })
            .map_err(orm_error)?;
            q.where_ = out.get("where").cloned().filter(|w| !w.is_null());
            q.limit = out.get("limit").and_then(|v| v.as_u64()).or(q.limit);
            q.offset = out.get("offset").and_then(|v| v.as_u64()).or(q.offset);
            reshaped = true;
        }
        let count_q = if reshaped {
            ListQuery {
                where_: q.where_.clone(),
                ..count_q.clone()
            }
        } else {
            count_q.clone()
        };
        let count = || async {
            reader
                .count_join_rows(self.db_for(sc), model, &count_q, count_joins)
                .await
                .map(|n| n as i64)
                .map_err(orm_error)
        };
        // Sequelize's `beforeFind` runs inside the find, after both; the
        // window count rides on that same query
        reader.before_find(m, &mut q).map_err(orm_error)?;
        q.no_before_find = true;
        let rows = if q.limit == Some(0) {
            Vec::new()
        } else {
            reader
                .list(self.db_for(sc), model, &q)
                .await
                .map_err(orm_error)?
        };
        // R1.12: the window count of the page, or a COUNT when an empty page
        // has an offset; an empty page at offset 0 has total 0
        // the window count runs with the fetch (after `before`); only the
        // separate COUNT of an empty page uses the count options
        let total = if !inline_count {
            count().await?
        } else if !rows.is_empty() {
            let after_q = ListQuery {
                limit: None,
                offset: None,
                order: vec![],
                no_count_hooks: true,
                ..q.clone()
            };
            reader
                .count(self.db_for(sc), model, &after_q)
                .await
                .map(|n| n as i64)
                .map_err(orm_error)?
        } else if q.offset.unwrap_or(0) > 0 {
            count().await?
        } else {
            0
        };
        // the relations gqlize's eager find JOINs below these rows: one
        // Sequelize-shaped query, whose row order orders them
        let preloads = match node_sel(field) {
            // a scope's filters are SQL of gqlize's own shape: the JOIN
            // would not be the one it runs
            Some(node) if !rows.is_empty() && !sc.active() => {
                let names: Vec<&str> = q.required.iter().map(|r| r.relationship.as_str()).collect();
                match self.eager_tree(sc, m, node, &includes, &names)? {
                    Some(tree) if !tree.is_empty() => {
                        let attrs =
                            sequelize_attributes(m, &projection(m, Some(node), &order_by(args)));
                        let eager = reader
                            .list_eager(self.db_for(sc), model, &q, &attrs, &tree)
                            .await
                            .map_err(orm_error)?;
                        Some(self.preloads(m, eager)?)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        // `csv` widens the read to every column
        let proj = if child(field, "csv").is_some() {
            None
        } else {
            projection(m, node_sel(field), &order_by(args))
        };
        // the relations selected methods declare in `include`, loaded onto
        // each row under the relation's name
        let mut wanted: Vec<String> = Vec::new();
        for c in &methods {
            if let Some(Value::Object(inc)) = m
                .definition
                .expose
                .instance_methods
                .query
                .get(&c.name)
                .and_then(|d| d.include.as_ref())
            {
                for rel in inc.keys() {
                    if m.associations.contains_key(rel) && !wanted.contains(rel) {
                        wanted.push(rel.clone());
                    }
                }
            }
        }
        let mut objs = Vec::with_capacity(rows.len());
        for row in rows {
            let mut loaded = Map::new();
            for rel in &wanted {
                loaded.insert(rel.clone(), self.included(m, rel, &row, sc).await?);
            }
            let mut row = narrow(row, &proj);
            row.extend(loaded);
            let preload = preloads
                .as_ref()
                .and_then(|p| p.get(&key_of(row.get(&m.primary_key))))
                .cloned();
            objs.push(RowObj {
                model: model.to_string(),
                row,
                eager: true,
                includes: includes.clone(),
                preload,
            });
        }
        Ok(page(&*self.cursor_codec, name, args, &p, objs, total))
    }

    /// gqlize's eager include tree below a root list's rows (the relations
    /// it JOINs, with their `where`, scope and `required`), or `None` when it
    /// hoists a nested `orderBy` into the find (those keep their own order)
    /// or JOINs through a table this does not.
    fn eager_tree(
        &self,
        sc: &ScopeCx,
        m: &Model,
        node: &Sel,
        includes: &HashMap<String, IncludeDesc>,
        required: &[&str],
    ) -> Result<Option<Vec<ormize::read::EagerInclude>>, Error> {
        let mut out = Vec::new();
        for sel in node.selection_set() {
            let Some(assoc) = m.associations.get(sel.name()) else {
                continue;
            };
            let a = sel_args(sel);
            if arg(&a, "orderBy").is_some() || assoc.is_btm() {
                return Ok(None);
            }
            let rel = sel.name();
            let inc = includes.get(rel);
            let target = self.model(&assoc.target)?;
            let req = truthy(a.get("required")) || required.contains(&rel);
            let below: Sel;
            let next = if assoc.kind.is_collection() {
                let has_edges = child(sel, "edges").is_some();
                let paginated = ["first", "last", "after", "before"]
                    .iter()
                    .any(|k| arg(&a, k).is_some());
                let last_only = arg(&a, "last").is_some()
                    && ["first", "after", "before"]
                        .iter()
                        .all(|k| arg(&a, k).is_none());
                let separate =
                    !req && ((paginated && !last_only) || inc.is_some_and(|i| i.separate));
                let joined = (has_edges || req) && !separate && !(paginated && !req);
                if !joined {
                    continue;
                }
                match child(sel, "edges").and_then(|e| child(e, "node")) {
                    Some(n) => n,
                    None => {
                        below = Sel::default();
                        &below
                    }
                }
            } else {
                sel
            };
            let mut where_ = merge_where(
                inc.and_then(|i| i.where_.clone()),
                if assoc.kind.is_collection() {
                    self.decode_where(&assoc.target, a.get("where"))?
                } else {
                    None
                },
            );
            match self.read_scope(sc, &assoc.target)? {
                Err(()) => where_ = merge_where(where_, self.match_nothing(&assoc.target)),
                Ok(Some(w)) => where_ = orm_scope::merge_where(where_, Some(&w)),
                Ok(None) => {}
            }
            let Some(children) = self.eager_tree(sc, target, next, &HashMap::new(), &[])? else {
                return Ok(None);
            };
            out.push(ormize::read::EagerInclude {
                rel: rel.to_string(),
                required: req,
                where_,
                deleted: deleted_of(a.get("deleted"))
                    .or(inc.and_then(|i| i.deleted))
                    .unwrap_or_default(),
                children,
            });
        }
        Ok(Some(out))
    }

    /// An eager find's rows as each root row's [`Preload`] (by its key): a
    /// related row once per parent, in the order the JOIN first returned it.
    fn preloads(
        &self,
        root: &Model,
        rows: Vec<ormize::read::EagerRow>,
    ) -> Result<HashMap<String, Arc<Preload>>, Error> {
        struct Node {
            row: Row,
            children: indexmap::IndexMap<String, Vec<usize>>,
        }
        let mut arena: Vec<Node> = Vec::new();
        let mut roots: indexmap::IndexMap<String, usize> = indexmap::IndexMap::new();
        let mut index: HashMap<(usize, String, String), usize> = HashMap::new();
        // the model at each include path
        let mut models: HashMap<String, &Model> = HashMap::new();
        models.insert(String::new(), root);
        for er in rows {
            let root_idx = *roots.entry(key_of(Some(&er.root_key))).or_insert_with(|| {
                arena.push(Node {
                    row: Row::new(),
                    children: Default::default(),
                });
                arena.len() - 1
            });
            let mut at: HashMap<String, Option<usize>> = HashMap::new();
            at.insert(String::new(), Some(root_idx));
            for (path, row) in er.rows {
                let (parent_path, rel) = match path.rsplit_once("->") {
                    Some((p, r)) => (p.to_string(), r.to_string()),
                    None => (String::new(), path.clone()),
                };
                let Some(Some(parent)) = at.get(&parent_path).copied() else {
                    at.insert(path, None);
                    continue;
                };
                if !models.contains_key(&path) {
                    let pm = models[&parent_path];
                    let target = self.model(&pm.associations[&rel].target)?;
                    models.insert(path.clone(), target);
                }
                arena[parent].children.entry(rel.clone()).or_default();
                let Some(row) = row else {
                    at.insert(path, None);
                    continue;
                };
                let key = key_of(row.get(&models[&path].primary_key));
                let idx = match index.get(&(parent, rel.clone(), key.clone())) {
                    Some(i) => *i,
                    None => {
                        arena.push(Node {
                            row,
                            children: Default::default(),
                        });
                        let i = arena.len() - 1;
                        arena[parent].children.get_mut(&rel).expect("entry").push(i);
                        index.insert((parent, rel.clone(), key), i);
                        i
                    }
                };
                at.insert(path, Some(idx));
            }
        }
        fn build(arena: &[Node], i: usize) -> Arc<Preload> {
            Arc::new(Preload(
                arena[i]
                    .children
                    .iter()
                    .map(|(rel, kids)| {
                        (
                            rel.clone(),
                            kids.iter()
                                .map(|k| (arena[*k].row.clone(), build(arena, *k)))
                                .collect(),
                        )
                    })
                    .collect(),
            ))
        }
        Ok(roots
            .into_iter()
            .map(|(k, i)| (k, build(&arena, i)))
            .collect())
    }

    /// A relation an exposed method `include`s: the related row (or null)
    /// for a singular relation, the related rows for a collection.
    async fn included(
        &self,
        m: &Model,
        rel: &str,
        row: &Row,
        sc: &ScopeCx,
    ) -> Result<Value, Error> {
        let assoc = &m.associations[rel];
        let reader = self.reader_for(sc);
        let singular = matches!(
            assoc.kind,
            RelationshipKind::BelongsTo | RelationshipKind::HasOne
        );
        let Some(link) = reader.related_condition(m, rel, row).map_err(orm_error)? else {
            return Ok(if singular {
                Value::Null
            } else {
                Value::Array(vec![])
            });
        };
        let mut where_ = None;
        match self.read_scope(sc, &assoc.target)? {
            Err(()) => {
                return Ok(if singular {
                    Value::Null
                } else {
                    Value::Array(vec![])
                })
            }
            Ok(Some(w)) => where_ = Some(w),
            Ok(None) => {}
        }
        let rows = reader
            .list(
                self.db_for(sc),
                &assoc.target,
                &ListQuery {
                    where_,
                    extra: Some(link),
                    limit: singular.then_some(1),
                    no_before_find: true,
                    ..Default::default()
                },
            )
            .await
            .map_err(orm_error)?;
        Ok(if singular {
            rows.into_iter()
                .next()
                .map(Value::Object)
                .unwrap_or(Value::Null)
        } else {
            Value::Array(rows.into_iter().map(Value::Object).collect())
        })
    }

    // the connection, its parent row, the field's arguments and look-ahead,
    // and the request scope
    #[allow(clippy::too_many_arguments)]
    pub async fn many(
        &self,
        name: &str,
        parent_model: &str,
        rel: &str,
        parent: &RowObj,
        args: &Map<String, Value>,
        field: &Sel,
        sc: &ScopeCx,
    ) -> Result<ConnPage, Error> {
        sc.traced(None);
        let pm = self.model(parent_model)?;
        let assoc = pm
            .associations
            .get(rel)
            .ok_or_else(|| Error::new(format!("no relationship {rel}")))?;
        let target = assoc.target.clone();
        if assoc.is_btm() && assoc.through_model {
            return self
                .many_through(name, assoc, parent, args, field, sc)
                .await;
        }
        let reader = self.reader_for(sc);
        let Some(link) = reader
            .related_condition(pm, rel, &parent.row)
            .map_err(orm_error)?
        else {
            return Ok(page(
                &*self.cursor_codec,
                name,
                args,
                &paging(&*self.cursor_codec, name, args)?,
                vec![],
                0,
            ));
        };
        let include = parent.includes.get(rel).cloned().unwrap_or_default();
        let mut where_ = merge_where(
            include.where_.clone(),
            self.decode_where(&target, arg(args, "where"))?,
        );
        let p = paging(&*self.cursor_codec, name, args)?;
        match self.read_scope(sc, &target)? {
            Err(()) => return Ok(page(&*self.cursor_codec, name, args, &p, vec![], 0)),
            Ok(Some(w)) => where_ = orm_scope::merge_where(where_, Some(&w)),
            Ok(None) => {}
        }
        let base = ListQuery {
            where_,
            order: order_by(args),
            extra: Some(link),
            deleted: deleted_of(arg(args, "deleted"))
                .or(include.deleted)
                .unwrap_or_default(),
            ..Default::default()
        };
        let count = || async {
            reader
                .count(self.db_for(sc), &target, &base)
                .await
                .map(|n| n as i64)
                .map_err(orm_error)
        };
        let has_edges = child(field, "edges").is_some();
        let required = truthy(arg(args, "required"));
        let paginated = ["first", "last", "after", "before"]
            .iter()
            .any(|k| arg(args, k).is_some());
        let last_only = arg(args, "last").is_some()
            && ["first", "after", "before"]
                .iter()
                .all(|k| arg(args, k).is_none());
        let first_or_last = arg(args, "first").is_some() || arg(args, "last").is_some();
        // a nested list loads every column (gqlize narrows root reads only)
        let proj: Option<std::collections::HashSet<String>> = None;
        let child_obj = |row: Row, eager: bool| RowObj {
            model: target.clone(),
            row: narrow(row, &proj),
            eager,
            includes: HashMap::new(),
            preload: None,
        };

        // eager loading JOINs a hasMany or a plain belongsToMany (a
        // through-mode one is never JOINed)
        if parent.eager
            && matches!(
                assoc.kind,
                RelationshipKind::HasMany | RelationshipKind::BelongsToMany
            )
        {
            if !has_edges && !required {
                let total = count().await?;
                return Ok(ConnPage {
                    edges: vec![],
                    total: Some(total),
                    has_next: false,
                    has_previous: false,
                });
            }
            let separate = !required && ((paginated && !last_only) || include.separate);
            if !(paginated && !separate && !required) {
                if separate {
                    let limit = if first_or_last { p.limit } else { 100 };
                    let q = ListQuery {
                        limit: Some(limit),
                        offset: Some(p.offset),
                        ..base.clone()
                    };
                    let rows = reader
                        .list(self.db_for(sc), &target, &q)
                        .await
                        .map_err(orm_error)?;
                    let total = if first_or_last {
                        count().await?
                    } else {
                        rows.len() as i64
                    };
                    let objs = rows.into_iter().map(|r| child_obj(r, true)).collect();
                    return Ok(page(&*self.cursor_codec, name, args, &p, objs, total));
                }
                // JOINed by the root list's eager find, in its order
                if let Some(pre) = parent.preload.as_ref().and_then(|p| p.0.get(rel)) {
                    let tm = self.model(&target)?;
                    let rows = reader
                        .after_find(tm, pre.iter().map(|(r, _)| r.clone()).collect())
                        .map_err(orm_error)?;
                    let loaded = rows.len() as i64;
                    let rows: Vec<Row> = if first_or_last {
                        rows.into_iter()
                            .skip(p.offset as usize)
                            .take(p.limit as usize)
                            .collect()
                    } else {
                        rows
                    };
                    let total = if first_or_last {
                        count().await?
                    } else {
                        loaded
                    };
                    let objs = rows
                        .into_iter()
                        .map(|r| {
                            let preload = preload_of(pre, tm, &r);
                            RowObj {
                                preload,
                                ..child_obj(r, true)
                            }
                        })
                        .collect();
                    return Ok(page(&*self.cursor_codec, name, args, &p, objs, total));
                }
                // joined: every related row, sliced in memory with first/last
                // (Sequelize fires no `beforeFind` for a JOINed include, and
                // gqlize fires its `afterFind` by hand)
                let joined = ListQuery {
                    no_before_find: true,
                    ..base.clone()
                };
                let rows = match self.batch_link(pm, rel, &target)? {
                    // one query for every sibling parent (same rows, same
                    // order: the order clause and the key tiebreaker)
                    Some(link) => {
                        let shape = format!(
                            "many|{parent_model}|{rel}|{:?}",
                            ListQuery {
                                extra: None,
                                ..joined.clone()
                            }
                        );
                        let value = parent.row.get(&link.parent_field).cloned();
                        sc.traced(Some(&shape));
                        sc.batches
                            .load(&shape, &link, &value.unwrap_or(Value::Null), |values| {
                                let q = ListQuery {
                                    extra: Some(link.condition(&values)),
                                    ..joined.clone()
                                };
                                let (reader, target) = (&reader, &target);
                                async move { reader.list(self.db_for(sc), target, &q).await }
                            })
                            .await
                            .map_err(orm_error)?
                    }
                    None => reader
                        .list(self.db_for(sc), &target, &joined)
                        .await
                        .map_err(orm_error)?,
                };
                let loaded = rows.len() as i64;
                let rows: Vec<Row> = if first_or_last {
                    rows.into_iter()
                        .skip(p.offset as usize)
                        .take(p.limit as usize)
                        .collect()
                } else {
                    rows
                };
                let total = if first_or_last {
                    count().await?
                } else {
                    loaded
                };
                let objs = rows.into_iter().map(|r| child_obj(r, true)).collect();
                return Ok(page(&*self.cursor_codec, name, args, &p, objs, total));
            }
        }
        // per parent
        let total = count().await?;
        if !has_edges {
            return Ok(ConnPage {
                edges: vec![],
                total: Some(total),
                has_next: false,
                has_previous: false,
            });
        }
        let mut offset = p.offset;
        if arg(args, "last").is_some() && p.after.is_none() && p.before.is_none() {
            offset = (total - p.limit as i64).max(0) as u64;
        }
        let q = ListQuery {
            limit: Some(p.limit),
            offset: Some(offset),
            ..base.clone()
        };
        let rows = reader
            .list(self.db_for(sc), &target, &q)
            .await
            .map_err(orm_error)?;
        let objs = rows.into_iter().map(|r| child_obj(r, false)).collect();
        Ok(page(&*self.cursor_codec, name, args, &p, objs, total))
    }

    /// ormize `resolveThroughRelationship`: the join rows first (with
    /// `throughWhere`), then the targets they link, each edge carrying its
    /// join row; `throughOrderBy` orders the links before `orderBy`.
    async fn many_through(
        &self,
        name: &str,
        assoc: &ormize::model::Association,
        parent: &RowObj,
        args: &Map<String, Value>,
        field: &Sel,
        sc: &ScopeCx,
    ) -> Result<ConnPage, Error> {
        let p = paging(&*self.cursor_codec, name, args)?;
        let empty = || page(&*self.cursor_codec, name, args, &p, vec![], 0);
        let src = parent
            .row
            .get(&assoc.source_key)
            .cloned()
            .unwrap_or(Value::Null);
        if src.is_null() {
            return Ok(empty());
        }
        let join = assoc.through.clone().expect("through");
        let other = assoc.other_key.clone().expect("other key");
        let reader = self.reader_for(sc);
        let mut jwhere = Some(serde_json::json!({ &assoc.foreign_key: { "eq": src } }));
        jwhere = merge_where(jwhere, self.decode_where(&join, arg(args, "throughWhere"))?);
        match self.read_scope(sc, &join)? {
            Err(()) => return Ok(empty()),
            Ok(Some(w)) => jwhere = orm_scope::merge_where(jwhere, Some(&w)),
            Ok(None) => {}
        }
        let jrows = reader
            .list(
                self.db_for(sc),
                &join,
                &ListQuery {
                    where_: jwhere,
                    ..Default::default()
                },
            )
            .await
            .map_err(orm_error)?;
        let key_of = |v: &Value| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let mut by_key: indexmap::IndexMap<String, (Value, Row)> = indexmap::IndexMap::new();
        for r in jrows {
            let k = r.get(&other).cloned().unwrap_or(Value::Null);
            if !k.is_null() {
                by_key.entry(key_of(&k)).or_insert((k, r));
            }
        }
        if by_key.is_empty() {
            return Ok(empty());
        }
        let target = assoc.target.clone();
        let tm = self.model(&target)?;
        let tk = assoc
            .target_key
            .clone()
            .unwrap_or_else(|| tm.primary_key.clone());
        let keys: Vec<Value> = by_key.values().map(|(k, _)| k.clone()).collect();
        let mut where_ = merge_where(
            Some(serde_json::json!({ &tk: { "in": keys } })),
            self.decode_where(&target, arg(args, "where"))?,
        );
        match self.read_scope(sc, &target)? {
            Err(()) => return Ok(empty()),
            Ok(Some(w)) => where_ = orm_scope::merge_where(where_, Some(&w)),
            Ok(None) => {}
        }
        let base = ListQuery {
            where_,
            order: order_by(args),
            deleted: deleted_of(arg(args, "deleted")).unwrap_or_default(),
            ..Default::default()
        };
        let through_order = through_order_by(args);
        let total_q = || async {
            reader
                .count(self.db_for(sc), &target, &base)
                .await
                .map(|n| n as i64)
                .map_err(orm_error)
        };
        let proj = projection(tm, node_sel(field), &order_by(args));
        let child = |row: Row| RowObj {
            model: target.clone(),
            row: narrow(row, &proj),
            eager: false,
            includes: HashMap::new(),
            preload: None,
        };
        let mut out = if through_order.is_empty() || child_of(field, "edges").is_none() {
            let total = total_q().await?;
            if child_of(field, "edges").is_none() {
                return Ok(ConnPage {
                    edges: vec![],
                    total: Some(total),
                    has_next: false,
                    has_previous: false,
                });
            }
            let mut offset = p.offset;
            if arg(args, "last").is_some() && p.after.is_none() && p.before.is_none() {
                offset = (total - p.limit as i64).max(0) as u64;
            }
            let q = ListQuery {
                limit: Some(p.limit),
                offset: Some(offset),
                ..base.clone()
            };
            let rows = reader
                .list(self.db_for(sc), &target, &q)
                .await
                .map_err(orm_error)?;
            page(
                &*self.cursor_codec,
                name,
                args,
                &p,
                rows.into_iter().map(child).collect(),
                total,
            )
        } else {
            // every target, ranked by its join row's columns, then windowed
            let all = reader
                .list(self.db_for(sc), &target, &base)
                .await
                .map_err(orm_error)?;
            let mut ranked: Vec<(usize, Row)> = all.into_iter().enumerate().collect();
            let join_of = |r: &Row| {
                r.get(&tk)
                    .and_then(|k| by_key.get(&key_of(k)))
                    .map(|(_, j)| j)
            };
            ranked.sort_by(|(ra, a), (rb, b)| {
                for (column, desc) in &through_order {
                    let c = compare_values(
                        join_of(a).and_then(|j| j.get(column)),
                        join_of(b).and_then(|j| j.get(column)),
                    );
                    if c != std::cmp::Ordering::Equal {
                        return if *desc { c.reverse() } else { c };
                    }
                }
                ra.cmp(rb)
            });
            let total = ranked.len() as i64;
            let mut start = p.offset as usize;
            if arg(args, "last").is_some() && p.after.is_none() && p.before.is_none() {
                start = (total - p.limit as i64).max(0) as usize;
            }
            let rows: Vec<Row> = ranked
                .into_iter()
                .skip(start)
                .take(p.limit as usize)
                .map(|(_, r)| r)
                .collect();
            page(
                &*self.cursor_codec,
                name,
                args,
                &p,
                rows.into_iter().map(child).collect(),
                total,
            )
        };
        for e in out.edges.iter_mut() {
            e.through = e
                .node
                .row
                .get(&tk)
                .and_then(|k| by_key.get(&key_of(k)))
                .map(|(_, j)| RowObj::plain(&join, j.clone()));
        }
        Ok(out)
    }

    pub async fn single(
        &self,
        model: &str,
        rel: &str,
        parent: &RowObj,
        args: &Map<String, Value>,
        field: &Sel,
        sc: &ScopeCx,
    ) -> Result<Option<RowObj>, Error> {
        sc.traced(None);
        let pm = self.model(model)?;
        let assoc = pm
            .associations
            .get(rel)
            .ok_or_else(|| Error::new(format!("no relationship {rel}")))?;
        let reader = self.reader_for(sc);
        let Some(link) = reader
            .related_condition(pm, rel, &parent.row)
            .map_err(orm_error)?
        else {
            return Ok(None);
        };
        let where_ = match self.read_scope(sc, &assoc.target)? {
            Err(()) => return Ok(None),
            Ok(w) => w,
        };
        let q = ListQuery {
            where_,
            extra: Some(link),
            limit: Some(1),
            deleted: deleted_of(arg(args, "deleted")).unwrap_or_default(),
            ..Default::default()
        };
        // JOINed by the root list's eager find
        if let Some(pre) = parent.preload.as_ref().and_then(|p| p.0.get(rel)) {
            let tm = self.model(&assoc.target)?;
            let rows = reader
                .after_find(tm, pre.iter().take(1).map(|(r, _)| r.clone()).collect())
                .map_err(orm_error)?;
            let proj = if field.name.is_empty() {
                None
            } else {
                projection(tm, Some(field), &[])
            };
            let obj = rows.into_iter().next().map(|row| {
                let preload = preload_of(pre, tm, &row);
                RowObj {
                    model: assoc.target.clone(),
                    row: narrow(row, &proj),
                    eager: true,
                    includes: HashMap::new(),
                    preload,
                }
            });
            return obj
                .map(|o| self.after_row(o, Event::Query, args, sc))
                .transpose();
        }
        // a belongsTo target is unique by its key: batch the siblings' loads
        let batch = match assoc.kind {
            RelationshipKind::BelongsTo => self.batch_link(pm, rel, &assoc.target)?,
            _ => None,
        };
        let rows = match batch {
            Some(link) => {
                let shape = format!(
                    "single|{model}|{rel}|{:?}",
                    ListQuery {
                        extra: None,
                        limit: None,
                        ..q.clone()
                    }
                );
                let value = parent.row.get(&link.parent_field).cloned();
                let target = assoc.target.clone();
                sc.traced(Some(&shape));
                sc.batches
                    .load(&shape, &link, &value.unwrap_or(Value::Null), |values| {
                        let q = ListQuery {
                            extra: Some(link.condition(&values)),
                            limit: None,
                            ..q.clone()
                        };
                        let (reader, target) = (&reader, &target);
                        async move { reader.list(self.db_for(sc), target, &q).await }
                    })
                    .await
                    .map_err(orm_error)?
            }
            None => reader
                .list(self.db_for(sc), &assoc.target, &q)
                .await
                .map_err(orm_error)?,
        };
        let proj = if field.name.is_empty() {
            None
        } else {
            projection(self.model(&assoc.target)?, Some(field), &[])
        };
        let obj = rows.into_iter().next().map(|row| RowObj {
            model: assoc.target.clone(),
            row: narrow(row, &proj),
            eager: parent.eager,
            includes: HashMap::new(),
            preload: None,
        });
        // relationship.ts: `processAfter` with `Events.QUERY`
        obj.map(|o| self.after_row(o, Event::Query, args, sc))
            .transpose()
    }

    /// The batched form of `parent.rel`'s reads, when the target's reads
    /// can be batched (no find hooks; not a belongsToMany).
    fn batch_link(
        &self,
        parent: &Model,
        rel: &str,
        target: &str,
    ) -> Result<Option<ormize::read::BatchLink>, Error> {
        if !self.model(target)?.batchable_reads() {
            return Ok(None);
        }
        Ok(self.reader().batch_link(parent, rel))
    }

    /// Run a class method (`row: None`) or an instance method on `row`.
    /// Run an exposed method, on [`Engine::method_conn`].
    pub async fn call_method(
        &self,
        model: &str,
        method: &str,
        args: &Map<String, Value>,
        row: Option<&RowObj>,
        sc: &ScopeCx,
    ) -> Result<Value, Error> {
        self.call_method_on(model, method, args, row, sc, self.method_conn(sc))
            .await
    }

    /// Run an exposed method with `conn` as its connection (a savepoint, say).
    pub(crate) async fn call_method_on(
        &self,
        model: &str,
        method: &str,
        args: &Map<String, Value>,
        row: Option<&RowObj>,
        sc: &ScopeCx,
        conn: ormize::adapter::Pool,
    ) -> Result<Value, Error> {
        let m = self.model(model)?;
        let f = if row.is_some() {
            m.methods.instance.get(method)
        } else {
            m.methods.class.get(method)
        }
        .ok_or_else(|| {
            Error::new(format!(
                "gqlize: method \"{model}.{method}\" is exposed but has no implementation"
            ))
        })?;
        let call = ormize::model::MethodCall {
            model: model.to_string(),
            method: method.to_string(),
            args: args.clone(),
            context: sc.context.clone(),
            row: row.map(|r| r.row.clone()),
            conn,
            registry: self.registry.clone(),
        };
        f(call).await.map_err(orm_error)
    }

    /// Where a method runs its queries: the request's transaction under RLS
    /// (so it reads and writes as the request's role, as gqlize hands a
    /// method `context.transaction`), else the engine's connection.
    pub(crate) fn method_conn(&self, sc: &ScopeCx) -> ormize::adapter::Pool {
        match &sc.txn {
            Some(t) => Arc::new(TxnConnection(t.clone())),
            None => self.pool.clone(),
        }
    }

    /// `override.<field>.output` on a row.
    pub fn override_output(
        &self,
        obj: &RowObj,
        field: &str,
        args: &Map<String, Value>,
        sc: &ScopeCx,
    ) -> Result<Value, Error> {
        let m = self.model(&obj.model)?;
        let f = m.methods.override_output.get(field).ok_or_else(|| {
            Error::new(format!(
                "gqlize: no override output resolver for \"{}.{field}\"",
                obj.model
            ))
        })?;
        f(&obj.row, &Value::Object(args.clone()), &sc.context).map_err(orm_error)
    }

    /// R5: any failure is `null`, never an error.
    pub async fn node(
        &self,
        id: &str,
        deleted: Option<&str>,
        _field: &Sel,
        sc: &ScopeCx,
    ) -> Result<Option<RowObj>, Error> {
        let Some((ty, key)) = self.id_codec.decode(id, None) else {
            return Ok(None);
        };
        if ty.is_empty() || key.is_empty() || self.registry.model(&ty).is_none() {
            return Ok(None);
        }
        // id-fetcher: the `models` query gates, and `deleted` only where allowed
        if !self.visible.contains(&ty) || !self.gates().query(&ty) {
            return Ok(None);
        }
        let deleted = deleted.filter(|_| self.gates().query_deleted(&ty));
        let deleted =
            deleted_of(deleted.map(|d| Value::String(d.to_string())).as_ref()).unwrap_or_default();
        // through the scoped list path, as gqlize's id-fetcher reads
        let scope_where = match self.read_scope(sc, &ty)? {
            Err(()) => return Ok(None),
            Ok(w) => w,
        };
        let m = self.model(&ty)?;
        let row = if scope_where.is_none() && m.methods.before.is_none() {
            self.reader_for(sc)
                .by_pk_deleted(self.db_for(sc), &ty, &Value::String(key), deleted)
                .await
                .map_err(orm_error)?
        } else {
            let key_where = serde_json::json!({ &m.primary_key: { "eq": key } });
            let mut q = ListQuery {
                where_: orm_scope::merge_where(Some(key_where), scope_where.as_ref()),
                limit: Some(1),
                deleted,
                ..Default::default()
            };
            self.before_query(m, &mut q, &Map::new(), sc, scope_where.as_ref())?;
            self.reader_for(sc)
                .list(self.db_for(sc), &ty, &q)
                .await
                .map_err(orm_error)?
                .into_iter()
                .next()
        };
        let args = Map::new();
        row.map(|row| self.after_row(RowObj::plain(&ty, row), Event::Output, &args, sc))
            .transpose()
    }

    pub async fn mutate(
        &self,
        model: &str,
        args: &Map<String, Value>,
        _selection: &Sel,
        sc: &ScopeCx,
    ) -> Result<Vec<RowObj>, Error> {
        let list = |k: &str| -> Vec<Value> {
            match args.get(k) {
                Some(Value::Array(a)) => a.clone(),
                Some(Value::Null) | None => vec![],
                Some(other) => vec![other.clone()],
            }
        };
        let margs = MutationArgs {
            apply: args.get("apply").and_then(|a| a.as_object()).cloned(),
            create: list("create"),
            update: list("update"),
            delete: list("delete"),
            restore: list("restore"),
            select: list("select"),
        };
        let ids = self.ids(Some(model));
        let writer = Writer {
            registry: &self.registry,
            backend: self.pool.backend(),
            conn: &*self.pool,
            keys: &ids,
            scope: Some(sc),
            args: Value::Object(args.clone()),
        };
        let rows = writer.mutate(model, &margs).await.map_err(orm_error)?;
        Ok(rows.into_iter().map(|r| RowObj::plain(model, r)).collect())
    }
}

impl Engine {
    /// ormize `csvLimits`: the model's CSV limits, `None` when it takes none.
    pub fn csv_limits(&self, model: &str) -> Option<ormize::csv::CsvLimits> {
        let m = self.registry.model(model)?;
        ormize::csv::resolve_limits(self.csv.as_ref(), m.definition.csv.as_ref())
    }

    /// ormize `processCsv`: one upload on `model`, all-or-nothing.
    pub async fn csv_upload(
        &self,
        model: &str,
        op: ormize::csv::CsvOperation,
        mut request: ormize::csv::CsvRequest<'_>,
        args: &Map<String, Value>,
        sc: &ScopeCx,
    ) -> Result<Vec<RowObj>, ormize::csv::CsvError> {
        let pks = self
            .registry
            .model(model)
            .map(|m| m.primary_keys.clone())
            .unwrap_or_default();
        // the upload's transforms, kept before planning borrows the request
        let apply = request.apply.clone();
        let planned =
            ormize::csv::upload::plan(model, self.csv_limits(model), &pks, op, &mut request)?;
        let ids = self.ids(Some(model));
        let writer = Writer {
            registry: &self.registry,
            backend: self.pool.backend(),
            conn: &*self.pool,
            keys: &ids,
            scope: Some(sc),
            args: Value::Object(args.clone()),
        };
        let rows = writer
            .write_csv(model, op, &planned, apply.as_ref())
            .await?;
        Ok(rows.into_iter().map(|r| RowObj::plain(model, r)).collect())
    }

    /// ormize `processCsvImport`: several files in one unit. What each file
    /// wrote (in the order given) and each label's row id, global ids both.
    pub async fn csv_import(
        &self,
        files: &mut [ormize::csv::ImportFile<'_>],
        args: &Map<String, Value>,
        sc: &ScopeCx,
    ) -> Result<(Vec<Vec<String>>, Vec<(String, String)>), ormize::csv::CsvError> {
        let plan = ormize::csv::upload::plan_import(
            files,
            self.csv.map(|c| c.max_files),
            |m| self.csv_limits(m),
            |m| {
                self.registry
                    .model(m)
                    .map(|m| m.primary_keys.clone())
                    .unwrap_or_default()
            },
        )?;
        let ids = self.ids(None);
        let writer = Writer {
            registry: &self.registry,
            backend: self.pool.backend(),
            conn: &*self.pool,
            keys: &ids,
            scope: Some(sc),
            args: Value::Object(args.clone()),
        };
        let global = |model: &str, row: &Row| -> Option<String> {
            let m = self.registry.model(model)?;
            let pk = (m.primary_keys.len() == 1).then(|| m.primary_keys[0].clone())?;
            self.global_id(&RowObj::plain(model, row.clone()), &pk, model)
        };
        let ref_value = |model: &str, row: &Row| -> Value {
            global(model, row).map(Value::String).unwrap_or(Value::Null)
        };
        let (written, refs) = writer.write_import(files, &plan, &ref_value).await?;
        let no_pk = |model: &str| {
            ormize::csv::CsvError::new(
                "CSV_UNSUPPORTED",
                format!("{model} has no single primary key to label its rows by"),
            )
        };
        let mut out = Vec::new();
        for (i, rows) in written.iter().enumerate() {
            let model = &files[i].model;
            out.push(
                rows.iter()
                    .map(|r| global(model, r).ok_or_else(|| no_pk(model)))
                    .collect::<Result<Vec<_>, _>>()?,
            );
        }
        let refs = refs
            .into_iter()
            .map(|(label, model, row)| {
                Ok((label, global(&model, &row).ok_or_else(|| no_pk(&model))?))
            })
            .collect::<Result<Vec<_>, ormize::csv::CsvError>>()?;
        Ok((out, refs))
    }
}

/// `{and: [a, b]}` (either may be absent).
fn merge_where(a: Option<Value>, b: Option<Value>) -> Option<Value> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(a), Some(b)) => Some(serde_json::json!({ "and": [a, b] })),
    }
}

/// An open transaction (or savepoint) as a shared connection: what a method
/// gets as its `conn` inside a request's RLS transaction. It hands its
/// adapter's own transaction out through `as_any`, so SeaORM entity paths
/// (`SeaRef::of`) still find it.
pub(crate) struct TxnConnection(pub(crate) Arc<dyn ormize::adapter::Transaction>);

impl ormize::adapter::Connection for TxnConnection {
    fn backend(&self) -> ormize::adapter::Backend {
        self.0.backend()
    }

    fn query<'a>(
        &'a self,
        stmt: ormize::adapter::Stmt,
        columns: &'a [ormize::adapter::ColumnSpec],
    ) -> ormize::adapter::BoxFut<'a, Result<Vec<Vec<sea_orm::sea_query::Value>>, OrmError>> {
        self.0.query(stmt, columns)
    }

    fn execute<'a>(
        &'a self,
        stmt: ormize::adapter::Stmt,
    ) -> ormize::adapter::BoxFut<'a, Result<ormize::adapter::ExecResult, OrmError>> {
        self.0.execute(stmt)
    }

    fn begin<'a>(
        &'a self,
    ) -> ormize::adapter::BoxFut<'a, Result<Box<dyn ormize::adapter::Transaction>, OrmError>> {
        self.0.begin()
    }

    fn in_transaction(&self) -> bool {
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self.0.as_any()
    }

    fn for_reads(&self) -> &dyn ormize::adapter::Connection {
        self.0.for_reads()
    }

    fn for_writes(&self) -> &dyn ormize::adapter::Connection {
        self.0.for_writes()
    }
}
