//! The executor: a port of graphql-js 17's `execute` (as gqlize patches it)
//! over the schema IR, resolving every field by its [`Resolve`] tag.
//!
//! What it reproduces from graphql-js:
//! - the pipeline: parse, validate, operation selection, variable coercion,
//!   each stopping with its errors and no `data`;
//! - `collectFields` (fragments, `@skip` / `@include`, field merging by
//!   response key);
//! - argument coercion errors as field errors;
//! - null propagation: an error on a non-null field nulls the nearest
//!   nullable parent (`Cannot return null for non-nullable field X.y.`), and
//!   an error below an already-nulled position is dropped;
//! - leaf output coercion (`Int cannot represent ...`);
//! - `errors` before `data` in the response.
//!
//! Fields of one object run one after another in document order. gqlize
//! patches graphql-js to run mutation selection sets serially at every depth;
//! queries have no side effects, so serial query execution only fixes the
//! error order, which for gqlize's resolvers is document order too. The items
//! of a list complete concurrently, as graphql-js's promises do, so sibling
//! relationship reads batch into one query (one at a time under incremental
//! delivery).
//!
//! [`Executor::new`] runs its engine under the options the schema was built
//! with ([`Schema::runtime`]). A request under Postgres RLS runs in one
//! transaction; in a mutation, each write unit (a mutation entry, a CSV
//! upload or import, a method call) is a savepoint rolled back when it fails,
//! as gqlize gives each its own transaction.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use crate::engine::{ConnPage, Engine, Error, RowObj, Sel};
use crate::gql::coerce::{argument_values, leaf_output, variable_values};
use crate::gql::introspection::{self, Intro};
use crate::gql::parser::{
    self, Definition, FragmentDefinition, OperationDefinition, OperationType, Selection,
    SelectionSet,
};
use crate::gql::{GqlError, PathSeg};
use crate::ir::{Field, TypeDef, TypeRef};
use crate::schema::{Resolve, Schema};
use ormize::csv::CsvOperation;

/// A GraphQL request.
#[derive(Debug, Clone, Default)]
pub struct Request {
    pub query: String,
    pub operation_name: Option<String>,
    pub variables: Map<String, Value>,
    /// The request context (gqlize's GraphQL context: `{user: {...}}`), read
    /// by `permission.scope`.
    pub context: Value,
    /// Global filters lifted for this request, by name (ormize
    /// `withoutFilters`; server-side only).
    pub without_filters: Vec<String>,
    /// The root value: a subscription event, which the `Subscription` root's
    /// fields read (graphql-js `rootValue`).
    pub root_value: Option<Value>,
    /// graphql-js `hideSuggestions` for this request (`None`: the
    /// executor's [`Executor::with_hide_suggestions`]).
    pub hide_suggestions: Option<bool>,
    /// graphql-js `experimentalFragmentArguments` for this request (`None`:
    /// the executor's [`Executor::with_fragment_arguments`]).
    pub fragment_arguments: Option<bool>,
    /// Write directly to models a mutation plugin claims, instead of handing
    /// the writes to the plugin (`ScopeCx::direct`; `None`: the engine's
    /// [`Engine::direct`], `false` by default). Only for a trusted caller
    /// running writes a plugin handed off (a system or worker process); never
    /// set it from anything a client sends.
    pub direct: Option<bool>,
}

impl Request {
    pub fn new(query: impl Into<String>) -> Self {
        Request {
            query: query.into(),
            ..Default::default()
        }
    }
    pub fn operation_name(mut self, name: impl Into<String>) -> Self {
        self.operation_name = Some(name.into());
        self
    }
    pub fn variables(mut self, vars: Map<String, Value>) -> Self {
        self.variables = vars;
        self
    }
    pub fn context(mut self, context: Value) -> Self {
        self.context = context;
        self
    }
    pub fn hide_suggestions(mut self, hide: bool) -> Self {
        self.hide_suggestions = Some(hide);
        self
    }
    pub fn fragment_arguments(mut self, on: bool) -> Self {
        self.fragment_arguments = Some(on);
        self
    }
    pub fn root_value(mut self, value: Value) -> Self {
        self.root_value = Some(value);
        self
    }
    pub fn without_filters(mut self, names: &[&str]) -> Self {
        self.without_filters = names.iter().map(|n| n.to_string()).collect();
        self
    }
    /// See [`Request::direct`].
    pub fn direct(mut self, direct: bool) -> Self {
        self.direct = Some(direct);
        self
    }
}

/// A response: `data` is `None` when execution never started (a syntax,
/// validation, operation or variable error), so the key is left out.
#[derive(Debug, Clone, Default)]
pub struct Response {
    pub errors: Vec<GqlError>,
    pub data: Option<Value>,
}

impl Response {
    fn errors(errors: Vec<GqlError>) -> Self {
        Response { errors, data: None }
    }

    /// [`Response::to_json`], consuming the response (no copy of `data`).
    pub fn into_json(self) -> Value {
        let mut o = Map::new();
        if !self.errors.is_empty() {
            o.insert(
                "errors".into(),
                Value::Array(self.errors.iter().map(GqlError::to_json).collect()),
            );
        }
        if let Some(d) = self.data {
            o.insert("data".into(), d);
        }
        Value::Object(o)
    }

    /// The response body as graphql-js orders it: `errors`, then `data`.
    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        if !self.errors.is_empty() {
            o.insert(
                "errors".into(),
                Value::Array(self.errors.iter().map(GqlError::to_json).collect()),
            );
        }
        if let Some(d) = &self.data {
            o.insert("data".into(), d.clone());
        }
        Value::Object(o)
    }
}

/// An object value under execution.
#[derive(Debug, Clone)]
pub enum Obj {
    /// A root or container object (`RootQuery`, `QueryModels`, ...).
    Root,
    Row(Arc<RowObj>),
    /// A connection, or its `pageInfo`.
    Page(Arc<ConnPage>),
    Edge(Arc<ConnPage>, usize),
    Intro(Intro),
    /// A plain result object (`GQLTCsvImportResult`).
    Json(Arc<Map<String, Value>>),
}

/// What a resolver returns, before completion.
#[derive(Debug, Clone)]
pub enum Resolved {
    Null,
    Leaf(Value),
    List(Vec<Resolved>),
    Obj(Obj),
}

type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// An executable schema: the IR and the engine behind it.
#[derive(Clone)]
pub struct Executor {
    pub schema: Arc<Schema>,
    pub engine: Arc<Engine>,
    /// The introspection type map (`__schema.types`), computed once.
    types: Arc<Vec<String>>,
    /// Parsed and validated documents by source text (graphql-yoga's parser
    /// and validation caches); `None` when off.
    documents: Option<Arc<DocumentCache>>,
    /// graphql-js `hideSuggestions`: no "Did you mean …?" in validation and
    /// coercion errors (they disclose schema names).
    hide_suggestions: bool,
    /// graphql-js `experimentalFragmentArguments` (off, as in graphql-js).
    fragment_arguments: bool,
}

/// A parsed document and its validation errors (empty when valid), or the
/// syntax error.
type Prepared = Result<(parser::Document, Vec<GqlError>), GqlError>;

/// A bounded cache of [`Prepared`] documents. When full it starts over:
/// simple, and a server sees a small set of distinct operations.
pub struct DocumentCache {
    capacity: usize,
    entries: Mutex<HashMap<String, Arc<Prepared>>>,
}

impl DocumentCache {
    fn get_or_prepare(&self, source: &str, prepare: impl FnOnce() -> Prepared) -> Arc<Prepared> {
        if let Some(p) = self
            .entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(source)
        {
            return p.clone();
        }
        let p = Arc::new(prepare());
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        if entries.len() >= self.capacity {
            entries.clear();
        }
        entries.insert(source.to_string(), p.clone());
        p
    }
}

/// Fields grouped by response key, in order.
type Grouped<'a> = IndexMap<String, Vec<&'a parser::Field>>;

struct Cx<'a> {
    hide_suggestions: bool,
    schema: &'a Schema,
    types: &'a [String],
    schema_arc: Arc<Schema>,
    engine: &'a Engine,
    source: &'a str,
    fragments: HashMap<&'a str, &'a FragmentDefinition>,
    vars: Map<String, Value>,
    scope: ormize::scope::ScopeCx,
    /// Collected errors and the positions they nulled (`CollectedErrors`).
    errors: Mutex<(Vec<GqlError>, Vec<Vec<PathSeg>>)>,
    /// `collectSubfields`, memoized per runtime type and field nodes (as
    /// graphql-js does): every item of a list shares one grouping.
    subfields: Mutex<SubfieldCache<'a>>,
    /// [`Cx::lookahead`] results by field nodes and depth: the same for every
    /// row a field resolves on (variables are fixed for the request).
    lookaheads: Mutex<LookaheadCache>,
    /// Incremental delivery's state (`experimentalExecuteIncrementally`);
    /// `None` for a plain execution.
    inc: Option<Mutex<IncState>>,
    /// A mutation under RLS: each method call runs in a savepoint of the
    /// request's transaction, rolled back when the method fails (gqlize runs
    /// it in a transaction of its own).
    savepoints: bool,
    /// Serialises those savepoints (list items complete concurrently).
    method_lock: tokio::sync::Mutex<()>,
}

type LookaheadCache = HashMap<(Vec<usize>, usize), Arc<Sel>>;
type SubfieldCache<'a> = HashMap<(&'a str, Vec<usize>), Arc<Grouped<'a>>>;

impl<'a> Cx<'a> {
    fn record(&self, e: GqlError, position: &[PathSeg]) {
        let mut g = self.errors.lock().unwrap_or_else(|p| p.into_inner());
        if g.1.iter().any(|p| position.starts_with(p)) {
            return;
        }
        g.1.push(position.to_vec());
        g.0.push(e);
    }

    fn located(
        &self,
        message: impl Into<String>,
        extensions: Option<Map<String, Value>>,
        nodes: &[&parser::Field],
        path: &[PathSeg],
    ) -> GqlError {
        let mut e = GqlError::at(
            self.source,
            message,
            &nodes.iter().map(|n| n.pos).collect::<Vec<_>>(),
        );
        e.path = Some(path.to_vec());
        e.extensions = extensions.map(Box::new);
        e
    }

    fn type_def(&self, name: &str) -> Option<&TypeDef<Resolve>> {
        self.schema.types.get(name)
    }

    fn field_def(&self, type_name: &str, name: &str) -> Option<&'a Field<Resolve>> {
        if name == "__typename" {
            return Some(crate::gql::meta::typename_field());
        }
        if type_name == self.schema.query {
            if name == "__schema" {
                return Some(crate::gql::meta::schema_field());
            }
            if name == "__type" {
                return Some(crate::gql::meta::type_field());
            }
        }
        let schema: &'a Schema = self.schema;
        match schema.types.get(type_name)? {
            TypeDef::Object { fields, .. } | TypeDef::Interface { fields, .. } => {
                fields.iter().find(|f| f.name == name)
            }
            _ => None,
        }
    }

    /// A method's JSON result as a value of its field type: objects of a
    /// model type become rows.
    fn method_value(&self, ty: &TypeRef, v: Value) -> Resolved {
        match (ty, v) {
            (_, Value::Null) => Resolved::Null,
            (TypeRef::NonNull(inner), v) => self.method_value(inner, v),
            (TypeRef::List(inner), Value::Array(items)) => Resolved::List(
                items
                    .into_iter()
                    .map(|i| self.method_value(inner, i))
                    .collect(),
            ),
            (TypeRef::Named(n), Value::Object(o)) if self.engine.registry.model(n).is_some() => {
                Resolved::Obj(Obj::Row(Arc::new(RowObj::plain(n, o))))
            }
            // an object type of the caller's own (`SchemaOptions::types`)
            (TypeRef::Named(n), Value::Object(o))
                if matches!(self.type_def(n), Some(TypeDef::Object { .. })) =>
            {
                Resolved::Obj(Obj::Json(Arc::new(o)))
            }
            (_, v) => Resolved::Leaf(v),
        }
    }

    /// `doesFragmentConditionMatch`.
    fn condition_matches(&self, condition: Option<&str>, runtime: &str) -> bool {
        let Some(c) = condition else { return true };
        if c == runtime {
            return true;
        }
        match self.type_def(c) {
            Some(TypeDef::Interface { .. }) => {
                matches!(self.type_def(runtime), Some(TypeDef::Object { interfaces, .. }) if interfaces.iter().any(|i| i == c))
            }
            _ => false,
        }
    }

    /// `shouldIncludeNode`.
    fn included(&self, directives: &[parser::Directive], pos: usize) -> Result<bool, GqlError> {
        for (name, skip_when) in [("skip", true), ("include", false)] {
            let Some(d) = directives.iter().find(|d| d.name.value == name) else {
                continue;
            };
            let Some(def) = self.schema.directives.iter().find(|x| x.name == name) else {
                continue;
            };
            let args = argument_values(
                self.schema,
                &def.args,
                &d.arguments,
                &self.vars,
                &["@", name],
                self.source,
                pos,
            )?;
            if args.get("if") == Some(&Value::Bool(skip_when)) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `collectFields`.
    fn collect(
        &self,
        runtime: &str,
        set: &'a SelectionSet,
        out: &mut Grouped<'a>,
        visited: &mut HashSet<&'a str>,
    ) -> Result<(), GqlError> {
        for sel in &set.selections {
            match sel {
                Selection::Field(f) => {
                    if self.included(&f.directives, f.pos)? {
                        out.entry(f.response_key().to_string()).or_default().push(f);
                    }
                }
                Selection::InlineFragment(fr) => {
                    if self.included(&fr.directives, fr.pos)?
                        && self.condition_matches(
                            fr.type_condition.as_ref().map(|n| n.value.as_str()),
                            runtime,
                        )
                    {
                        self.collect(runtime, &fr.selection_set, out, visited)?;
                    }
                }
                Selection::FragmentSpread(sp) => {
                    if !self.included(&sp.directives, sp.pos)? {
                        continue;
                    }
                    let Some(def) = self.fragments.get(sp.name.value.as_str()).copied() else {
                        continue;
                    };
                    if !self.condition_matches(Some(&def.type_condition.value), runtime) {
                        continue;
                    }
                    if !visited.insert(def.name.value.as_str()) {
                        continue;
                    }
                    self.collect(runtime, &def.selection_set, out, visited)?;
                }
            }
        }
        Ok(())
    }

    fn collect_sub(
        &self,
        runtime: &str,
        nodes: &[&'a parser::Field],
    ) -> Result<Grouped<'a>, GqlError> {
        let mut out = IndexMap::new();
        let mut visited = HashSet::new();
        for n in nodes {
            if let Some(set) = &n.selection_set {
                self.collect(runtime, set, &mut out, &mut visited)?;
            }
        }
        Ok(out)
    }

    /// [`Cx::collect_sub`], memoized: field nodes live as long as the
    /// document, so their addresses identify them.
    fn collect_sub_cached(
        &self,
        runtime: &'a str,
        nodes: &[&'a parser::Field],
    ) -> Result<Arc<Grouped<'a>>, GqlError> {
        let key = (
            runtime,
            nodes
                .iter()
                .map(|n| *n as *const parser::Field as usize)
                .collect(),
        );
        if let Some(g) = self
            .subfields
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&key)
        {
            return Ok(g.clone());
        }
        let g = Arc::new(self.collect_sub(runtime, nodes)?);
        self.subfields
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key, g.clone());
        Ok(g)
    }

    /// [`Cx::lookahead`], memoized per field nodes and depth.
    fn lookahead_cached(
        &self,
        field: &Field<Resolve>,
        nodes: &[&'a parser::Field],
        depth: usize,
    ) -> Arc<Sel> {
        let key = (
            nodes
                .iter()
                .map(|n| *n as *const parser::Field as usize)
                .collect(),
            depth,
        );
        if let Some(s) = self
            .lookaheads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&key)
        {
            return s.clone();
        }
        let sel = Arc::new(self.lookahead(field, nodes, depth));
        self.lookaheads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key, sel.clone());
        sel
    }

    /// The look-ahead below a field, `depth` levels deep.
    fn lookahead(&self, field: &Field<Resolve>, nodes: &[&'a parser::Field], depth: usize) -> Sel {
        let first = nodes[0];
        let args = argument_values(
            self.schema,
            &field.args,
            &first.arguments,
            &self.vars,
            &[],
            self.source,
            first.pos,
        )
        .unwrap_or_default();
        let mut sel = Sel {
            name: first.name.value.clone(),
            args,
            children: vec![],
        };
        if depth == 0 {
            return sel;
        }
        let ty = field.ty.named_type();
        if let Ok(grouped) = self.collect_sub(ty, nodes) {
            for (_, group) in grouped {
                if let Some(def) = self.field_def(ty, &group[0].name.value) {
                    sel.children.push(self.lookahead(def, &group, depth - 1));
                }
            }
        }
        sel
    }
}

impl Executor {
    /// An executor serving `schema` with `engine`. The engine runs under the
    /// options the schema was built with ([`Schema::runtime`]: permission,
    /// codecs, CSV limits), whatever it was given before, so the two cannot
    /// disagree; the rest of the engine (connection, RLS, `onScopeMiss`,
    /// `direct`) is kept. An engine shared elsewhere is copied.
    pub fn new(schema: Schema, engine: Arc<Engine>) -> Self {
        let types = introspection::type_map(&schema)
            .into_iter()
            .map(str::to_string)
            .collect();
        let engine = Arc::new(Arc::unwrap_or_clone(engine).with_runtime(&schema.runtime));
        Executor {
            schema: Arc::new(schema),
            engine,
            types: Arc::new(types),
            documents: None,
            hide_suggestions: false,
            fragment_arguments: false,
        }
        .with_document_cache(1000)
    }

    /// graphql-js `hideSuggestions`: leave the "Did you mean …?" hints out
    /// of validation and input coercion errors.
    pub fn with_hide_suggestions(mut self, hide: bool) -> Self {
        self.hide_suggestions = hide;
        self
    }

    fn hides(&self, req: &Request) -> bool {
        req.hide_suggestions.unwrap_or(self.hide_suggestions)
    }

    /// graphql-js `experimentalFragmentArguments`: fragments declare
    /// variables (`fragment F($a: Int = 1) on T`) and spreads pass them
    /// (`...F(a: 2)`). Off by default, as in graphql-js (and so on gqlize's
    /// server, where such a document is a syntax error).
    pub fn with_fragment_arguments(mut self, on: bool) -> Self {
        self.fragment_arguments = on;
        self
    }

    fn fragment_args(&self, req: &Request) -> bool {
        req.fragment_arguments.unwrap_or(self.fragment_arguments)
    }

    /// Keep up to `capacity` parsed and validated documents, keyed by their
    /// source text, so a repeated operation skips parsing and validation
    /// (graphql-yoga does the same by default; this is on with 1000). `0`
    /// turns it off.
    pub fn with_document_cache(mut self, capacity: usize) -> Self {
        self.documents = (capacity > 0).then(|| {
            Arc::new(DocumentCache {
                capacity,
                entries: Mutex::new(HashMap::new()),
            })
        });
        self
    }

    /// Parse and validate `source` (or take it from the document cache).
    fn prepared(&self, source: &str, hide: bool, fragment_arguments: bool) -> Arc<Prepared> {
        let prepare = || {
            let doc = parser::parse_with(source, parser::ParseOptions { fragment_arguments })?;
            let errors = crate::gql::validate::with_hidden_suggestions(hide, || {
                crate::gql::validate::validate(&self.schema, &doc, source)
            });
            Ok((doc, errors))
        };
        match &self.documents {
            // the options change the parse and the messages: entries of their own
            Some(cache) if hide || fragment_arguments => cache.get_or_prepare(
                &format!(
                    "\u{0}{}{}\u{0}{source}",
                    u8::from(hide),
                    u8::from(fragment_arguments)
                ),
                prepare,
            ),
            Some(cache) => cache.get_or_prepare(source, prepare),
            None => Arc::new(prepare()),
        }
    }

    /// Run a request (graphql-js `graphql()`: parse, validate, execute).
    /// `validateExecutionArgs`: the operation, the fragments, the coerced
    /// variables.
    #[allow(clippy::type_complexity)]
    fn prepare<'d>(
        &self,
        doc: &'d parser::Document,
        req: &Request,
    ) -> Result<
        (
            &'d OperationDefinition,
            HashMap<&'d str, &'d parser::FragmentDefinition>,
            Map<String, Value>,
        ),
        Response,
    > {
        // validateExecutionArgs: the operation, the fragments
        let mut operation: Option<&OperationDefinition> = None;
        let mut fragments = HashMap::new();
        for d in &doc.definitions {
            match d {
                Definition::Operation(op) => match &req.operation_name {
                    None => {
                        if operation.is_some() {
                            return Err(Response::errors(vec![GqlError::new(
                                "Must provide operation name if query contains multiple operations.",
                            )]));
                        }
                        operation = Some(op);
                    }
                    Some(name) => {
                        if op.name.as_ref().is_some_and(|n| &n.value == name) {
                            operation = Some(op);
                        }
                    }
                },
                Definition::Fragment(f) => {
                    fragments.insert(f.name.value.as_str(), f);
                }
                _ => {}
            }
        }
        let Some(op) = operation else {
            return Err(Response::errors(vec![GqlError::new(
                match &req.operation_name {
                    Some(n) => format!("Unknown operation named \"{n}\"."),
                    None => "Must provide an operation.".to_string(),
                },
            )]));
        };
        let vars = match variable_values(&self.schema, op, &req.variables, &req.query) {
            Ok(v) => v,
            Err(errors) => return Err(Response::errors(errors)),
        };
        Ok((op, fragments, vars))
    }

    /// graphql-js `subscribe`: the source stream of the operation's one
    /// root field, each event executed into a response. A query or mutation
    /// gives a stream of its one response.
    pub async fn subscribe(
        &self,
        req: Request,
    ) -> Result<std::pin::Pin<Box<dyn futures_core::Stream<Item = Response> + Send>>, Response>
    {
        use futures_util::StreamExt;
        let source = req.query.as_str();
        let prepared = self.prepared(source, self.hides(&req), self.fragment_args(&req));
        let doc = match &*prepared {
            Ok((_, errors)) if !errors.is_empty() => return Err(Response::errors(errors.clone())),
            Ok((doc, _)) => doc,
            Err(e) => return Err(Response::errors(vec![e.clone()])),
        };
        let (op, fragments, vars) =
            crate::gql::validate::with_hidden_suggestions(self.hides(&req), || {
                self.prepare(doc, &req)
            })?;
        if op.operation != OperationType::Subscription {
            let one = self.execute(req.clone()).await;
            return Ok(Box::pin(futures_util::stream::once(async move { one })));
        }
        let Some(root) = self.schema.subscription.clone() else {
            return Err(Response::errors(vec![GqlError::at(
                source,
                "Schema is not configured to execute subscription operation.",
                &[op.pos],
            )]));
        };
        let cx = Cx {
            hide_suggestions: req.hide_suggestions.unwrap_or(self.hide_suggestions),
            schema: &self.schema,
            types: &self.types,
            schema_arc: self.schema.clone(),
            engine: &self.engine,
            source,
            fragments,
            vars,
            scope: {
                let mut sc = self.engine.scope_cx(req.context.clone());
                sc.direct = req.direct.unwrap_or(sc.direct);
                sc
            },
            errors: Mutex::new((Vec::new(), Vec::new())),
            subfields: Mutex::new(HashMap::new()),
            lookaheads: Mutex::new(HashMap::new()),
            inc: None,
            savepoints: false,
            method_lock: Default::default(),
        };
        let grouped = cx
            .collect_sub_root(&root, &op.selection_set)
            .map_err(|e| Response::errors(vec![e]))?;
        let Some((key, nodes)) = grouped.into_iter().next() else {
            return Err(Response::errors(vec![GqlError::new(
                "The subscription selects no field.",
            )]));
        };
        let path = vec![PathSeg::Key(key.clone())];
        let Some(def) = cx.field_def(&root, &nodes[0].name.value) else {
            return Err(Response::errors(vec![cx.located(
                format!(
                    "The subscription field \"{}\" is not defined.",
                    nodes[0].name.value
                ),
                None,
                &nodes,
                &path,
            )]));
        };
        let args = argument_values(
            cx.schema,
            &def.args,
            &nodes[0].arguments,
            &cx.vars,
            &[root.as_str(), ".", def.name.as_str()],
            source,
            nodes[0].pos,
        )
        .map_err(|mut e| {
            e.path = Some(path.clone());
            Response::errors(vec![e])
        })?;
        let Resolve::Subscription(subscribe) = &def.resolve else {
            return Err(Response::errors(vec![cx.located(
                "Subscription field must return Async Iterable.",
                None,
                &nodes,
                &path,
            )]));
        };
        let call = crate::schema::ExtendCall {
            args,
            context: req.context.clone(),
            conn: self.engine.conn.clone(),
            pool: self.engine.pool.clone(),
            registry: self.engine.registry.clone(),
        };
        let events = (subscribe.0)(call)
            .await
            .map_err(|m| Response::errors(vec![cx.located(m, None, &nodes, &path)]))?;
        let exec = self.clone();
        Ok(Box::pin(events.then(move |event| {
            let exec = exec.clone();
            let req = req.clone();
            async move {
                match event {
                    Ok(v) => exec.execute(req.root_value(v)).await,
                    Err(m) => Response::errors(vec![GqlError::new(m)]),
                }
            }
        })))
    }

    /// Run a request (graphql-js `graphql()`: parse, validate, execute). A
    /// schema with `@defer` / `@stream` refuses it, as graphql-js's
    /// `execute` does: run it with [`Executor::execute_incrementally`].
    pub async fn execute(&self, req: Request) -> Response {
        if self.has_incremental_directives() {
            return Response::errors(vec![GqlError::new(UNEXPECTED_EXPERIMENTAL_DIRECTIVES)]);
        }
        self.run(req, false).await.0
    }

    /// The schema declares `@defer` or `@stream` (graphql-js leaves both
    /// out of the specified directives).
    pub fn has_incremental_directives(&self) -> bool {
        self.schema
            .directives
            .iter()
            .any(|d| d.name == "defer" || d.name == "stream")
    }

    /// graphql-js `experimentalExecuteIncrementally`: the response, or the
    /// initial result (`pending`, `hasNext`) and each subsequent payload
    /// (`incremental`, `completed`) when the operation defers or streams.
    pub async fn execute_incrementally(&self, req: Request) -> IncrementalResult {
        let (response, inc) = self.run(req, true).await;
        match inc {
            Some(st) => publish(response, st),
            None => IncrementalResult::Single(response),
        }
    }

    async fn run(&self, req: Request, incremental: bool) -> (Response, Option<IncState>) {
        let source = req.query.as_str();
        let prepared = self.prepared(source, self.hides(&req), self.fragment_args(&req));
        let doc = match &*prepared {
            Ok((_, errors)) if !errors.is_empty() => {
                return (Response::errors(errors.clone()), None)
            }
            Ok((doc, _)) => doc,
            Err(e) => return (Response::errors(vec![e.clone()]), None),
        };
        let hide = self.hides(&req);
        let (op, fragments, vars) =
            match crate::gql::validate::with_hidden_suggestions(hide, || self.prepare(doc, &req)) {
                Ok(p) => p,
                Err(r) => return (r, None),
            };
        // fragment arguments, resolved with this request's variables
        let expanded;
        let (op, fragments, vars) = match self.fragment_args(&req) {
            true => match crate::gql::fragment_args::expand(doc, &vars) {
                Some(e) => {
                    expanded = e;
                    match self.prepare(&expanded, &req) {
                        Ok(p) => p,
                        Err(r) => return (r, None),
                    }
                }
                None => (op, fragments, vars),
            },
            false => (op, fragments, vars),
        };
        // Postgres row-level security: the whole request runs in one
        // transaction opened with the request's settings and role
        let rls_txn = match (self.engine.rls_active(), &self.engine.rls) {
            (true, Some(config)) => match config.begin(&*self.engine.pool, &req.context).await {
                Ok(t) => Some(Arc::<dyn ormize::adapter::Transaction>::from(t)),
                Err(e) => {
                    return (
                        Response {
                            errors: vec![GqlError::new(e.message)],
                            data: Some(Value::Null),
                        },
                        None,
                    )
                }
            },
            _ => None,
        };
        let after_commit: Arc<Mutex<Vec<String>>> = Default::default();
        // `cx` is dropped at the end of this block (it holds the RLS
        // transaction, committed below)
        let (data, mut errors, inc) = {
            let mut cx = Cx {
                hide_suggestions: req.hide_suggestions.unwrap_or(self.hide_suggestions),
                schema: &self.schema,
                types: &self.types,
                schema_arc: self.schema.clone(),
                engine: &self.engine,
                source,
                fragments,
                vars,
                scope: {
                    let mut sc = self.engine.scope_cx(req.context.clone());
                    sc.direct = req.direct.unwrap_or(sc.direct);
                    sc.bypass = req.without_filters.iter().cloned().collect();
                    if rls_txn.is_some() {
                        // a query's transaction holds its reads and nothing
                        // else: the read cache may serve them, keyed on who
                        // reads (ormize's RLS read wrap)
                        sc.read_wrap = op.operation == OperationType::Query;
                        sc.rls_identity =
                            self.engine.rls.as_ref().map(|c| c.identity(&req.context));
                    }
                    sc.txn = rls_txn.clone();
                    sc.after_commit = after_commit.clone();
                    if incremental {
                        sc.trace = Some(Default::default());
                    }
                    sc
                },
                errors: Mutex::new((Vec::new(), Vec::new())),
                subfields: Mutex::new(HashMap::new()),
                lookaheads: Mutex::new(HashMap::new()),
                inc: incremental.then(|| Mutex::new(IncState::new())),
                savepoints: rls_txn.is_some() && op.operation == OperationType::Mutation,
                method_lock: Default::default(),
            };
            let root = match op.operation {
                OperationType::Query => Some(self.schema.query.as_str()),
                OperationType::Mutation => self.schema.mutation.as_deref(),
                OperationType::Subscription => self.schema.subscription.as_deref(),
            };
            let root_obj = match (&op.operation, &req.root_value) {
                (OperationType::Subscription, Some(Value::Object(o))) => {
                    Obj::Json(Arc::new(o.clone()))
                }
                (OperationType::Subscription, _) => Obj::Json(Arc::new(Map::new())),
                _ => Obj::Root,
            };
            let data = match root {
                None => {
                    cx.record(
                        GqlError::at(
                            source,
                            format!(
                                "Schema is not configured to execute {} operation.",
                                op.operation.as_str()
                            ),
                            &[op.pos],
                        ),
                        &[],
                    );
                    Value::Null
                }
                Some(root) if incremental => {
                    let mut entries = IndexMap::new();
                    let mut new = Vec::new();
                    let mut visited = HashMap::new();
                    let result = match cx.collect_inc(
                        root,
                        &op.selection_set,
                        None,
                        &mut entries,
                        &mut new,
                        &mut visited,
                    ) {
                        Ok(()) => {
                            exec_object_inc(
                                &cx,
                                root,
                                root_obj,
                                entries,
                                new,
                                Arc::new(HashMap::new()),
                                Path::Root,
                            )
                            .await
                        }
                        Err(e) => Err(e),
                    };
                    match result {
                        Ok(map) => Value::Object(map),
                        Err(e) => {
                            cx.record(e, &[]);
                            Value::Null
                        }
                    }
                }
                Some(root) => {
                    let result = match cx.collect_sub_root(root, &op.selection_set) {
                        Ok(grouped) => {
                            execute_fields(&cx, root, root_obj, Arc::new(grouped), Path::Root).await
                        }
                        Err(e) => Err(e),
                    };
                    match result {
                        Ok(map) => Value::Object(map),
                        Err(e) => {
                            cx.record(e, &[]);
                            Value::Null
                        }
                    }
                }
            };
            let (errors, nulled) =
                std::mem::take(&mut *cx.errors.lock().unwrap_or_else(|p| p.into_inner()));
            let inc = cx
                .inc
                .take()
                .map(|m| m.into_inner().unwrap_or_else(|p| p.into_inner()));
            let inc = inc.map(|mut st| {
                st.nulled = nulled;
                st
            });
            (data, errors, inc)
        };
        if let Some(t) = rls_txn {
            // Every write unit (a mutation entry, a CSV upload or import, a
            // method call in a mutation) ran in a savepoint, rolled back if it
            // failed, so what is left is what gqlize would have committed. A
            // database error outside those (a read below a mutation's result)
            // aborts the whole transaction, and Postgres turns its COMMIT into a
            // silent ROLLBACK: say so rather than report the writes as done.
            let aborted = match (op.operation, errors.is_empty()) {
                (OperationType::Mutation, false) => t
                    .query(
                        ormize::adapter::Stmt::raw("SELECT 1 AS ok"),
                        &[ormize::adapter::ColumnSpec::new(
                            "ok",
                            sea_orm::sea_query::ColumnType::Integer,
                        )],
                    )
                    .await
                    .err(),
                _ => None,
            };
            let done = match aborted {
                Some(e) => {
                    errors.push(GqlError::new(format!(
                        "the request's transaction was rolled back: {}",
                        e.message
                    )));
                    t.rollback().await
                }
                None => t.commit().await,
            };
            if let Err(e) = done {
                errors.push(GqlError::new(e.message));
            }
            // writes on the transaction: invalidated again now it has committed
            let written =
                std::mem::take(&mut *after_commit.lock().unwrap_or_else(|p| p.into_inner()));
            if let (false, Some(cache)) = (written.is_empty(), &self.engine.registry.cache) {
                cache.invalidate(&written).await;
            }
        }
        (
            Response {
                errors,
                data: Some(data),
            },
            inc,
        )
    }
}

impl<'a> Cx<'a> {
    fn collect_sub_root(&self, root: &str, set: &'a SelectionSet) -> Result<Grouped<'a>, GqlError> {
        let mut out = IndexMap::new();
        let mut visited = HashSet::new();
        self.collect(root, set, &mut out, &mut visited)?;
        Ok(out)
    }
}

/// A response path under construction: each level borrows its parent, so
/// descending allocates nothing; [`Path::to_vec`] runs only for an error.
#[derive(Clone, Copy)]
enum Path<'p> {
    Root,
    Key(&'p Path<'p>, &'p str),
    Index(&'p Path<'p>, usize),
}

impl Path<'_> {
    fn to_vec(self) -> Vec<PathSeg> {
        let mut out = Vec::new();
        let mut at = &self;
        loop {
            match at {
                Path::Root => break,
                Path::Key(parent, k) => {
                    out.push(PathSeg::Key(k.to_string()));
                    at = parent;
                }
                Path::Index(parent, i) => {
                    out.push(PathSeg::Index(*i));
                    at = parent;
                }
            }
        }
        out.reverse();
        out
    }
}

/// `executeFields` (serially).
fn execute_fields<'a: 'b, 'b>(
    cx: &'a Cx<'a>,
    type_name: &'a str,
    obj: Obj,
    grouped: Arc<Grouped<'a>>,
    path: Path<'b>,
) -> BoxFut<'b, Result<Map<String, Value>, GqlError>> {
    Box::pin(async move {
        let mut out = Map::with_capacity(grouped.len());
        for (key, nodes) in grouped.iter() {
            let Some(def) = cx.field_def(type_name, &nodes[0].name.value) else {
                continue;
            };
            let field_path = Path::Key(&path, key.as_str());
            let v = execute_field(cx, type_name, &obj, def, nodes, field_path, None).await?;
            out.insert(key.clone(), v);
        }
        Ok(out)
    })
}

/// `executeField` + `handleFieldError`: `Err` propagates to the parent (the
/// field is non-null); nullable fields record the error and are `null`.
async fn execute_field<'a>(
    cx: &'a Cx<'a>,
    type_name: &'a str,
    obj: &Obj,
    def: &'a Field<Resolve>,
    nodes: &[&'a parser::Field],
    path: Path<'_>,
    inc: Option<IncField>,
) -> Result<Value, GqlError> {
    let result = run_field(cx, type_name, obj, def, nodes, path, inc).await;
    match result {
        Ok(v) => Ok(v),
        Err(e) if matches!(def.ty, TypeRef::NonNull(_)) => Err(e),
        Err(e) => {
            cx.record(e, &path.to_vec());
            Ok(Value::Null)
        }
    }
}

async fn run_field<'a>(
    cx: &'a Cx<'a>,
    type_name: &'a str,
    obj: &Obj,
    def: &Field<Resolve>,
    nodes: &[&'a parser::Field],
    path: Path<'_>,
    inc: Option<IncField>,
) -> Result<Value, GqlError> {
    let first = nodes[0];
    let args = if def.args.is_empty() && first.arguments.is_empty() {
        Map::new()
    } else {
        crate::gql::validate::with_hidden_suggestions(cx.hide_suggestions, || {
            argument_values(
                cx.schema,
                &def.args,
                &first.arguments,
                &cx.vars,
                &[type_name, ".", def.name.as_str()],
                cx.source,
                first.pos,
            )
        })
        .map_err(|mut e| {
            e.path = Some(path.to_vec());
            e
        })?
    };
    let resolved = resolve(cx, type_name, obj, def, nodes, &args)
        .await
        .map_err(|e| cx.located(e.message, e.extensions, nodes, &path.to_vec()))?;
    complete(
        cx, &def.ty, type_name, &def.name, nodes, path, resolved, inc,
    )
    .await
}

type Completed<'b> = futures_util::future::Either<
    std::future::Ready<Result<Value, GqlError>>,
    BoxFut<'b, Result<Value, GqlError>>,
>;

/// `completeValue`. Leaves (and nulls) complete synchronously, without a
/// boxed future; objects and lists recurse. `inc`: the field's incremental
/// delivery context (its nodes' defer usages, the delivery groups in scope).
#[allow(clippy::too_many_arguments)]
fn complete<'a: 'b, 'b>(
    cx: &'a Cx<'a>,
    ty: &'b TypeRef,
    parent: &'b str,
    field: &'b str,
    nodes: &'b [&'a parser::Field],
    path: Path<'b>,
    resolved: Resolved,
    inc: Option<IncField>,
) -> Completed<'b> {
    use futures_util::future::Either;
    match complete_leaf(cx, ty, parent, field, nodes, &path, resolved) {
        Ok(done) => Either::Left(std::future::ready(done)),
        Err(resolved) => Either::Right(complete_nested(
            cx, ty, parent, field, nodes, path, resolved, inc,
        )),
    }
}

fn non_null_error(
    cx: &Cx<'_>,
    parent: &str,
    field: &str,
    nodes: &[&parser::Field],
    path: &Path<'_>,
) -> GqlError {
    cx.located(
        format!("Cannot return null for non-nullable field {parent}.{field}."),
        None,
        nodes,
        &path.to_vec(),
    )
}

/// The synchronous part of `completeValue`: `Ok` when done, or the value
/// handed back for [`complete_nested`].
fn complete_leaf<'a>(
    cx: &'a Cx<'a>,
    ty: &TypeRef,
    parent: &str,
    field: &str,
    nodes: &[&'a parser::Field],
    path: &Path<'_>,
    resolved: Resolved,
) -> Result<Result<Value, GqlError>, Resolved> {
    match ty {
        TypeRef::NonNull(inner) => {
            match complete_leaf(cx, inner, parent, field, nodes, path, resolved)? {
                Ok(Value::Null) => Ok(Err(non_null_error(cx, parent, field, nodes, path))),
                other => Ok(other),
            }
        }
        _ if matches!(resolved, Resolved::Null) => Ok(Ok(Value::Null)),
        TypeRef::List(_) => Err(resolved),
        TypeRef::Named(name) => match cx.type_def(name) {
            Some(TypeDef::Scalar { .. } | TypeDef::Enum { .. }) => {
                let Resolved::Leaf(v) = resolved else {
                    return Ok(Ok(Value::Null));
                };
                if v.is_null() {
                    return Ok(Ok(Value::Null));
                }
                Ok(leaf_output(cx.schema, name, &v)
                    .map_err(|m| cx.located(m, None, nodes, &path.to_vec())))
            }
            Some(TypeDef::Object { .. } | TypeDef::Interface { .. }) => Err(resolved),
            _ => Ok(Ok(Value::Null)),
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn complete_nested<'a: 'b, 'b>(
    cx: &'a Cx<'a>,
    ty: &'b TypeRef,
    parent: &'b str,
    field: &'b str,
    nodes: &'b [&'a parser::Field],
    path: Path<'b>,
    resolved: Resolved,
    inc: Option<IncField>,
) -> BoxFut<'b, Result<Value, GqlError>> {
    Box::pin(async move {
        match ty {
            TypeRef::NonNull(inner) => {
                let v = complete(cx, inner, parent, field, nodes, path, resolved, inc).await?;
                if v.is_null() {
                    return Err(non_null_error(cx, parent, field, nodes, &path));
                }
                Ok(v)
            }
            _ if matches!(resolved, Resolved::Null) => Ok(Value::Null),
            TypeRef::List(inner) => {
                let Resolved::List(items) = resolved else {
                    return Err(cx.located(
                        format!("Expected Iterable, but did not find one for field \"{parent}.{field}\"."),
                        None,
                        nodes,
                        &path.to_vec(),
                    ));
                };
                // @stream: the first `initialCount` items now, the rest as a
                // stream (a field's own list, not one inside a list)
                let mut items = items;
                let mut stream = None;
                if let (Some(_), Path::Key(..)) = (&inc, &path) {
                    if let Some((initial, label)) = cx.stream_usage(nodes)? {
                        let rest = if items.len() > initial {
                            items.split_off(initial)
                        } else {
                            Vec::new()
                        };
                        stream = Some((initial, rest, label));
                    }
                }
                // items complete concurrently, as graphql-js's promises do, so
                // their relationship reads can batch (`ormize::read::Batches`);
                // one at a time under incremental delivery (each records the
                // work it defers)
                let concurrent = items.len() > 1
                    && inc.is_none()
                    && matches!(
                        cx.type_def(inner.named_type()),
                        Some(TypeDef::Object { .. } | TypeDef::Interface { .. })
                    );
                let results: Vec<Result<Value, GqlError>> =
                    if concurrent {
                        let paths: Vec<Path<'_>> =
                            (0..items.len()).map(|i| Path::Index(&path, i)).collect();
                        futures_util::future::join_all(items.into_iter().zip(&paths).map(
                            |(item, p)| complete(cx, inner, parent, field, nodes, *p, item, None),
                        ))
                        .await
                    } else {
                        let mut out = Vec::with_capacity(items.len());
                        for (i, item) in items.into_iter().enumerate() {
                            out.push(
                                complete(
                                    cx,
                                    inner,
                                    parent,
                                    field,
                                    nodes,
                                    Path::Index(&path, i),
                                    item,
                                    inc.clone(),
                                )
                                .await,
                            );
                        }
                        out
                    };
                let mut out = Vec::with_capacity(results.len());
                for (i, r) in results.into_iter().enumerate() {
                    match r {
                        Ok(v) => out.push(v),
                        Err(e) if matches!(**inner, TypeRef::NonNull(_)) => return Err(e),
                        Err(e) => {
                            cx.record(e, &Path::Index(&path, i).to_vec());
                            out.push(Value::Null);
                        }
                    }
                }
                if let Some((initial, rest, label)) = stream {
                    stream_items(cx, inner, parent, field, nodes, path, initial, rest, label).await;
                }
                Ok(Value::Array(out))
            }
            TypeRef::Named(name) => {
                let Resolved::Obj(obj) = resolved else {
                    return Ok(Value::Null);
                };
                let def = cx.type_def(name);
                let runtime: &str = match (def, &obj) {
                    (Some(TypeDef::Interface { .. }), Obj::Row(r)) => r.model.as_str(),
                    (Some(TypeDef::Interface { .. }), Obj::Intro(i)) => i.type_name(),
                    _ => name.as_str(),
                };
                let Some((runtime, _)) = cx.schema.types.get_key_value(runtime) else {
                    return Ok(Value::Null);
                };
                let runtime: &'a str = runtime.as_str();
                if let Some(incf) = inc {
                    // incremental delivery: the subfields with their defer usages
                    let mut entries = IndexMap::new();
                    let mut new = Vec::new();
                    let mut visited = HashMap::new();
                    for (node, usage) in nodes.iter().zip(incf.usages.iter()) {
                        if let Some(set) = &node.selection_set {
                            cx.collect_inc(
                                runtime,
                                set,
                                *usage,
                                &mut entries,
                                &mut new,
                                &mut visited,
                            )
                            .map_err(|mut e| {
                                e.path = Some(path.to_vec());
                                e
                            })?;
                        }
                    }
                    return exec_object_inc(cx, runtime, obj, entries, new, incf.dmap, path)
                        .await
                        .map(Value::Object);
                }
                let grouped = cx.collect_sub_cached(runtime, nodes).map_err(|mut e| {
                    e.path = Some(path.to_vec());
                    e
                })?;
                execute_fields(cx, runtime, obj, grouped, path)
                    .await
                    .map(Value::Object)
            }
        }
    })
}

fn row(obj: &Obj) -> Result<&RowObj, Error> {
    match obj {
        Obj::Row(r) => Ok(r),
        _ => Err(Error::new("expected a row")),
    }
}

fn leaf_opt(v: Option<String>) -> Resolved {
    v.map(|s| Resolved::Leaf(Value::String(s)))
        .unwrap_or(Resolved::Null)
}

/// Run an exposed method. In a mutation under RLS it runs in a savepoint of
/// the request's transaction, released when it succeeds and rolled back when
/// it fails, as gqlize runs a method in a transaction of its own: a failed
/// method leaves no writes behind.
async fn call_method(
    cx: &Cx<'_>,
    model: &str,
    method: &str,
    args: &Map<String, Value>,
    row: Option<&RowObj>,
) -> Result<Value, Error> {
    let engine = cx.engine;
    let txn = match &cx.scope.txn {
        Some(t) if cx.savepoints => t,
        _ => {
            return engine
                .call_method(model, method, args, row, &cx.scope)
                .await
        }
    };
    let _serial = cx.method_lock.lock().await;
    let savepoint: Arc<dyn ormize::adapter::Transaction> =
        Arc::from(txn.begin().await.map_err(crate::engine::orm_error)?);
    let conn = Arc::new(crate::engine::TxnConnection(savepoint.clone()));
    let result = engine
        .call_method_on(model, method, args, row, &cx.scope, conn)
        .await;
    match result {
        Ok(v) => {
            savepoint.commit().await.map_err(crate::engine::orm_error)?;
            Ok(v)
        }
        Err(e) => {
            savepoint.rollback().await.ok();
            Err(e)
        }
    }
}

/// Run a field's resolver.
async fn resolve<'a>(
    cx: &'a Cx<'a>,
    type_name: &str,
    obj: &Obj,
    def: &Field<Resolve>,
    nodes: &[&'a parser::Field],
    args: &Map<String, Value>,
) -> Result<Resolved, Error> {
    let engine = cx.engine;
    if def.name == "__typename" {
        return Ok(Resolved::Leaf(Value::String(type_name.to_string())));
    }
    if type_name == cx.schema.query && (def.name == "__schema" || def.name == "__type") {
        return Ok(introspection::root_field(cx.schema, &def.name, args));
    }
    match &def.resolve {
        Resolve::Interface => Ok(Resolved::Null),
        Resolve::Introspection { .. } => match obj {
            Obj::Intro(i) => Ok(introspection::resolve(
                cx.schema, cx.types, i, &def.name, args,
            )),
            _ => Ok(Resolved::Null),
        },
        Resolve::Container => Ok(Resolved::Obj(Obj::Root)),
        Resolve::MutationModel { model } => {
            let mut rows = engine
                .mutate(model, args, &Sel::default(), &cx.scope)
                .await?;
            // CSV uploads after the JSON lists, create → update → delete,
            // each one all-or-nothing
            for (arg, op) in [
                ("createCsv", CsvOperation::Create),
                ("updateCsv", CsvOperation::Update),
                ("deleteCsv", CsvOperation::Delete),
            ] {
                let Some(upload) = args.get(arg).filter(|v| !v.is_null()) else {
                    continue;
                };
                let request = crate::csv::request(
                    cx.schema_arc.clone(),
                    def,
                    op,
                    upload.clone(),
                    args.get("csv"),
                    args.get("apply").and_then(|a| a.as_object()).cloned(),
                    None,
                );
                rows.extend(
                    engine
                        .csv_upload(model, op, request, args, &cx.scope)
                        .await
                        .map_err(crate::csv::graphql_error)?,
                );
            }
            Ok(Resolved::List(
                rows.into_iter()
                    .map(|r| Resolved::Obj(Obj::Row(Arc::new(r))))
                    .collect(),
            ))
        }
        Resolve::Node => {
            let id = args
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let deleted = args.get("deleted").and_then(|d| d.as_str());
            Ok(
                match engine
                    .node(&id, deleted, &Sel::default(), &cx.scope)
                    .await?
                {
                    Some(o) => Resolved::Obj(Obj::Row(Arc::new(o))),
                    None => Resolved::Null,
                },
            )
        }
        Resolve::Connection {
            name,
            model,
            parent,
        } => {
            let sel = cx.lookahead_cached(def, nodes, 5);
            let page = match parent {
                None => engine.root_list(&cx.scope, name, model, args, &sel).await?,
                Some((parent_model, rel)) => {
                    engine
                        .many(name, parent_model, rel, row(obj)?, args, &sel, &cx.scope)
                        .await?
                }
            };
            let mut page = page;
            engine.after_page(model, &mut page, args, &cx.scope)?;
            Ok(Resolved::Obj(Obj::Page(Arc::new(page))))
        }
        Resolve::ClassMethod { model, method, .. } => {
            let v = call_method(cx, model, method, args, None).await?;
            Ok(cx.method_value(&def.ty, v))
        }
        Resolve::InstanceMethod { model, method } => {
            let v = call_method(cx, model, method, args, Some(row(obj)?)).await?;
            Ok(cx.method_value(&def.ty, v))
        }
        Resolve::Extend(f) => {
            let call = crate::schema::ExtendCall {
                args: args.clone(),
                context: cx.scope.context.clone(),
                conn: engine.conn.clone(),
                pool: engine.pool.clone(),
                registry: engine.registry.clone(),
            };
            let v = (f.0)(call).await.map_err(Error::new)?;
            Ok(cx.method_value(&def.ty, v))
        }
        Resolve::OverrideOutput { field, .. } => {
            let v = engine.override_output(row(obj)?, field, args, &cx.scope)?;
            Ok(cx.method_value(&def.ty, v))
        }
        Resolve::ConnectionCsv => connection_csv(cx, type_name, obj, args).await,
        Resolve::CsvImport => csv_import(cx, args).await,
        Resolve::JsonField | Resolve::Subscription(_) => Ok(match obj {
            // the value under the field's name: a model row becomes a row, an
            // object type's object a plain object, a scalar stays whole
            Obj::Json(o) => {
                cx.method_value(&def.ty, o.get(&def.name).cloned().unwrap_or(Value::Null))
            }
            _ => Resolved::Null,
        }),
        Resolve::ConnectionPart(part) => Ok(connection_part(part, obj)),
        Resolve::GlobalId { field, type_name } => {
            Ok(leaf_opt(engine.global_id(row(obj)?, field, type_name)))
        }
        Resolve::Column { field } => {
            let v = engine.output_value(row(obj)?, field);
            Ok(if v.is_null() {
                Resolved::Null
            } else {
                Resolved::Leaf(v)
            })
        }
        Resolve::Single {
            model,
            relationship,
        } => Ok(
            match engine
                .single(
                    model,
                    relationship,
                    row(obj)?,
                    args,
                    &cx.lookahead_cached(def, nodes, 2),
                    &cx.scope,
                )
                .await?
            {
                Some(o) => Resolved::Obj(Obj::Row(Arc::new(o))),
                None => Resolved::Null,
            },
        ),
    }
}

/// JS object key order: integer-like keys first, ascending, then the rest in
/// insertion order.
fn js_key_order(entries: Vec<(String, Value)>) -> Map<String, Value> {
    let index = |k: &str| -> Option<u32> {
        (k == "0" || (!k.starts_with('0') && k.chars().all(|c| c.is_ascii_digit())))
            .then(|| k.parse::<u32>().ok().filter(|n| *n < u32::MAX))
            .flatten()
    };
    let (mut ints, rest): (Vec<_>, Vec<_>) =
        entries.into_iter().partition(|(k, _)| index(k).is_some());
    ints.sort_by_key(|(k, _)| index(k));
    ints.into_iter().chain(rest).collect()
}

/// resolvers/csv-import.ts: several CSV files applied as one unit.
async fn csv_import<'a>(cx: &'a Cx<'a>, args: &Map<String, Value>) -> Result<Resolved, Error> {
    use ormize::csv::{CsvError, ImportFile};
    let files_arg: Vec<Value> = args
        .get("files")
        .and_then(|f| f.as_array())
        .cloned()
        .unwrap_or_default();
    let model_fields: Vec<Field<Resolve>> = match cx.type_def("MutationModels") {
        Some(TypeDef::Object { fields, .. }) => fields.clone(),
        _ => vec![],
    };
    // `Post.create`, then `Post.create#2` for a second unnamed file
    let mut seen: HashMap<String, usize> = HashMap::new();
    let names: Vec<String> = files_arg
        .iter()
        .map(|f| {
            match f
                .get("name")
                .and_then(|n| n.as_str())
                .filter(|n| !n.is_empty())
            {
                Some(n) => n.to_string(),
                None => {
                    let base = format!(
                        "{}.{}",
                        f["model"].as_str().unwrap_or_default(),
                        f["operation"].as_str().unwrap_or_default()
                    );
                    let n = seen.entry(base.clone()).or_insert(0);
                    *n += 1;
                    if *n == 1 {
                        base
                    } else {
                        format!("{base}#{n}")
                    }
                }
            }
        })
        .collect();
    let outcome = async {
        let mut files = Vec::new();
        for (i, f) in files_arg.iter().enumerate() {
            let model = f["model"].as_str().unwrap_or_default().to_string();
            let operation = f["operation"].as_str().unwrap_or_default();
            let op = match operation {
                "update" => CsvOperation::Update,
                _ => CsvOperation::Create,
            };
            let field = model_fields
                .iter()
                .find(|m| m.name == model)
                .filter(|m| m.args.iter().any(|a| a.name == format!("{operation}Csv")));
            let Some(field) = field else {
                return Err(CsvError::new(
                    "CSV_UNSUPPORTED",
                    format!("{model} does not take a CSV {operation}"),
                )
                .file(&names[i]));
            };
            let apply = match f.get("apply").filter(|a| !a.is_null()) {
                None => None,
                Some(value) => {
                    let Some(arg) = field.args.iter().find(|a| a.name == "apply") else {
                        return Err(CsvError::new(
                            "CSV_UNSUPPORTED",
                            format!("{} has no transforms to apply", field.name),
                        )
                        .file(&names[i]));
                    };
                    match crate::gql::coerce::check_input(cx.schema, value, &arg.ty) {
                        Ok(v) => v.as_object().cloned(),
                        Err((message, _)) => {
                            return Err(CsvError::new(
                                "CSV_UNSUPPORTED",
                                format!("apply: {message}"),
                            )
                            .file(&names[i]))
                        }
                    }
                }
            };
            let options =
                serde_json::json!({ "keys": f.get("keys"), "delimiter": f.get("delimiter") });
            let request = crate::csv::request(
                cx.schema_arc.clone(),
                field,
                op,
                f.get("file").cloned().unwrap_or(Value::Null),
                Some(&options),
                apply,
                Some(crate::csv::CsvModels {
                    def_name: model.clone(),
                    registry: cx.engine.registry.clone(),
                }),
            );
            files.push(ImportFile {
                name: names[i].clone(),
                model,
                op,
                request,
            });
        }
        let (ids, refs) = cx.engine.csv_import(&mut files, args, &cx.scope).await?;
        Ok::<_, CsvError>((files, ids, refs))
    };
    let (files, ids, refs) = outcome.await.map_err(crate::csv::graphql_error)?;
    let file_results: Vec<Value> = files
        .iter()
        .zip(ids)
        .map(|(f, ids)| {
            serde_json::json!({
                "name": f.name,
                "model": f.model,
                "operation": f.op.name(),
                "count": ids.len(),
                "ids": ids,
            })
        })
        .collect();
    let refs = js_key_order(
        refs.into_iter()
            .map(|(l, id)| (l, Value::String(id)))
            .collect(),
    );
    let mut result = Map::new();
    result.insert("files".into(), Value::Array(file_results));
    result.insert("refs".into(), Value::Object(refs));
    Ok(Resolved::Obj(Obj::Json(Arc::new(result))))
}

/// resolvers/csv-export.ts: the page as CSV text. Columns are the node
/// type's leaf fields with no arguments that are not exposed methods; each
/// cell is the field's own value, serialized.
async fn connection_csv<'a>(
    cx: &'a Cx<'a>,
    connection: &str,
    obj: &Obj,
    args: &Map<String, Value>,
) -> Result<Resolved, Error> {
    let csv_err = |code: &str, message: String, column: Option<&str>| {
        let mut ext = Map::new();
        ext.insert("code".into(), Value::from(code));
        if let Some(c) = column {
            ext.insert("column".into(), Value::from(c));
        }
        Error {
            message,
            extensions: Some(ext),
        }
    };
    let Obj::Page(page) = obj else {
        return Ok(Resolved::Null);
    };
    let node_type = connection
        .strip_suffix("List")
        .unwrap_or(connection)
        .to_string();
    let Some(TypeDef::Object { fields, .. }) = cx.type_def(&node_type) else {
        return Err(Error::new(format!(
            "{connection} has no node type to export"
        )));
    };
    let available: Vec<Field<Resolve>> = fields
        .iter()
        .filter(|f| {
            f.args.is_empty()
                && !matches!(f.resolve, Resolve::InstanceMethod { .. })
                && matches!(
                    cx.type_def(f.ty.named_type()),
                    Some(TypeDef::Scalar { .. } | TypeDef::Enum { .. })
                )
        })
        .cloned()
        .collect();
    let columns: Vec<Field<Resolve>> = match args.get("columns") {
        Some(Value::Array(requested)) => {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for r in requested {
                let name = r.as_str().unwrap_or_default();
                let Some(f) = available.iter().find(|f| f.name == name) else {
                    return Err(csv_err(
                        "CSV_UNSUPPORTED",
                        format!("\"{name}\" is not a column this CSV can hold"),
                        Some(name),
                    ));
                };
                if !seen.insert(name.to_string()) {
                    return Err(csv_err(
                        "CSV_UNSUPPORTED",
                        format!("\"{name}\" is named twice"),
                        Some(name),
                    ));
                }
                out.push(f.clone());
            }
            out
        }
        _ => available,
    };
    let mut rows = Vec::new();
    for edge in &page.edges {
        let row_obj = Obj::Row(Arc::new(edge.node.clone()));
        let mut row = Map::new();
        for f in &columns {
            let value =
                match Box::pin(resolve(cx, &node_type, &row_obj, f, &[], &Map::new())).await? {
                    Resolved::Leaf(v) => {
                        leaf_output(cx.schema, f.ty.named_type(), &v).unwrap_or(Value::Null)
                    }
                    Resolved::List(items) => Value::Array(
                        items
                            .into_iter()
                            .map(|i| match i {
                                Resolved::Leaf(v) => leaf_output(cx.schema, f.ty.named_type(), &v)
                                    .unwrap_or(Value::Null),
                                _ => Value::Null,
                            })
                            .collect(),
                    ),
                    _ => Value::Null,
                };
            row.insert(f.name.clone(), value);
        }
        rows.push(row);
    }
    let names: Vec<String> = columns.iter().map(|f| f.name.clone()).collect();
    let header = args.get("header").and_then(|h| h.as_bool()).unwrap_or(true);
    let delimiter = args.get("delimiter").and_then(|d| d.as_str());
    match ormize::csv::write_csv(&names, &rows, delimiter, header) {
        Ok(text) => Ok(Resolved::Leaf(Value::String(text))),
        Err(e) => Err(csv_err(e.code, e.message, None)),
    }
}

fn connection_part(part: &str, obj: &Obj) -> Resolved {
    match obj {
        Obj::Page(page) => match part {
            "pageInfo" => Resolved::Obj(Obj::Page(page.clone())),
            "total" => page
                .total
                .map(|t| Resolved::Leaf(Value::from(t)))
                .unwrap_or(Resolved::Null),
            "edges" => Resolved::List(
                (0..page.edges.len())
                    .map(|i| Resolved::Obj(Obj::Edge(page.clone(), i)))
                    .collect(),
            ),
            "hasNextPage" => Resolved::Leaf(Value::Bool(page.has_next)),
            "hasPreviousPage" => Resolved::Leaf(Value::Bool(page.has_previous)),
            "startCursor" => leaf_opt(page.edges.first().map(|e| e.cursor.clone())),
            "endCursor" => leaf_opt(page.edges.last().map(|e| e.cursor.clone())),
            _ => Resolved::Null,
        },
        Obj::Edge(page, i) => {
            let edge = &page.edges[*i];
            match part {
                "node" => Resolved::Obj(Obj::Row(Arc::new(edge.node.clone()))),
                "cursor" => Resolved::Leaf(Value::String(edge.cursor.clone())),
                "through" => match &edge.through {
                    Some(t) => Resolved::Obj(Obj::Row(Arc::new(t.clone()))),
                    None => Resolved::Null,
                },
                _ => Resolved::Null,
            }
        }
        _ => Resolved::Null,
    }
}

// ----- incremental delivery (graphql-js 17 `experimentalExecuteIncrementally`) ---
//
// A port of graphql-js's incremental execution: fields are collected with
// the `@defer` usage each came under; each object's fields are split by the
// execution plan (`buildExecutionPlan`) into those that run now and execution
// groups keyed by defer-usage sets; each new `@defer` makes a delivery group
// at its object; a `@stream` list keeps `initialCount` items and streams the
// rest. Every execution group (and stream item) runs here as its own unit
// with its own errors and the work it uncovers, and [`publish`] replays
// graphql-js's work queue over them into the initial result and the
// subsequent payloads: work that finished without querying the database is
// delivered together (with what it uncovers that is also ready), a stream's
// ready items after it, and work that queried the database one unit per
// payload, in the order it started.

const UNEXPECTED_EXPERIMENTAL_DIRECTIVES: &str = "The provided schema unexpectedly contains experimental directives (@defer or @stream). These directives may only be utilized if experimental execution features are explicitly enabled.";

/// What [`Executor::execute_incrementally`] returns.
#[derive(Debug, Clone)]
pub enum IncrementalResult {
    /// Nothing was deferred or streamed: one response.
    Single(Response),
    /// The initial result (`data`, `errors`, `pending`, `hasNext`) and every
    /// subsequent payload, in order.
    Incremental {
        initial: Value,
        subsequent: Vec<Value>,
    },
}

impl IncrementalResult {
    /// The payloads as graphql-js gives them: the response, or the initial
    /// result then each subsequent one.
    pub fn payloads(&self) -> Vec<Value> {
        match self {
            IncrementalResult::Single(r) => vec![r.to_json()],
            IncrementalResult::Incremental {
                initial,
                subsequent,
            } => std::iter::once(initial.clone())
                .chain(subsequent.iter().cloned())
                .collect(),
        }
    }
}

/// A field's incremental context: each of its nodes' defer usage, and the
/// delivery groups in scope (by defer usage).
#[derive(Clone)]
struct IncField {
    usages: Arc<Vec<Option<usize>>>,
    dmap: Arc<HashMap<usize, usize>>,
}

struct DeferUsage {
    label: Option<String>,
    parent: Option<usize>,
}

/// A deferred fragment at an object (`DeliveryGroup`).
struct Group {
    path: Vec<PathSeg>,
    label: Option<String>,
    parent: Option<usize>,
}

/// What a unit of execution uncovered.
#[derive(Default)]
struct Work {
    groups: Vec<usize>,
    tasks: Vec<usize>,
    streams: Vec<usize>,
    /// The trace entries and queries of the units run inside this one
    /// (theirs, not its).
    nested_trace: Vec<std::ops::Range<usize>>,
    nested_sent: usize,
}

/// An execution group, run.
struct Task {
    groups: Vec<usize>,
    path: Vec<PathSeg>,
    data: Result<Map<String, Value>, GqlError>,
    errors: Vec<GqlError>,
    io: bool,
    /// Every query it sent was a batched relationship load: these batches
    /// (work started together with the same ones resolves together, as
    /// gqlize's DataLoader runs one query for them).
    batched: Option<Vec<String>>,
    work: Work,
}

struct StreamItem {
    value: Value,
    errors: Vec<GqlError>,
    io: bool,
    work: Work,
}

struct StreamRec {
    path: Vec<PathSeg>,
    label: Option<String>,
    items: Vec<StreamItem>,
    failure: Option<GqlError>,
}

struct IncState {
    usages: Vec<DeferUsage>,
    groups: Vec<Group>,
    tasks: Vec<Task>,
    streams: Vec<StreamRec>,
    /// The work each running unit has uncovered (the initial execution's
    /// first).
    frames: Vec<Work>,
    /// The running unit's defer-usage set (empty: the initial execution).
    defer_set: Vec<usize>,
    /// The positions the initial execution's errors nulled.
    nulled: Vec<Vec<PathSeg>>,
}

impl IncState {
    fn new() -> Self {
        IncState {
            usages: Vec::new(),
            groups: Vec::new(),
            tasks: Vec::new(),
            streams: Vec::new(),
            frames: vec![Work::default()],
            defer_set: Vec::new(),
            nulled: Vec::new(),
        }
    }

    /// `deliveryGroupFromDeferUsage`.
    fn group_of(&self, usage: usize, dmap: &HashMap<usize, usize>) -> Option<usize> {
        let mut at = Some(usage);
        while let Some(u) = at {
            if let Some(g) = dmap.get(&u) {
                return Some(*g);
            }
            at = self.usages[u].parent;
        }
        None
    }

    /// `getFilteredDeferUsageSet`: empty when a node is not deferred; else
    /// the usages without those an ancestor in the set covers.
    fn filtered_set(&self, usages: &[Option<usize>]) -> Vec<usize> {
        let mut set: Vec<usize> = Vec::new();
        for u in usages {
            match u {
                None => return Vec::new(),
                Some(u) if !set.contains(u) => set.push(*u),
                _ => {}
            }
        }
        let covered: Vec<usize> = set
            .iter()
            .copied()
            .filter(|u| {
                let mut p = self.usages[*u].parent;
                while let Some(x) = p {
                    if set.contains(&x) {
                        return true;
                    }
                    p = self.usages[x].parent;
                }
                false
            })
            .collect();
        set.retain(|u| !covered.contains(u));
        set
    }
}

fn same_set(a: &[usize], b: &[usize]) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.contains(x))
}

/// Drop the work under a nulled position (`getIncrementalWork`: "Cancelled
/// secondary to null within original result").
fn filter_work(st: &IncState, work: &mut Work, nulled: &[Vec<PathSeg>]) {
    let under = |p: &[PathSeg]| nulled.iter().any(|n| p.starts_with(n));
    work.tasks.retain(|t| !under(&st.tasks[*t].path));
    work.streams.retain(|s| !under(&st.streams[*s].path));
}

/// A field's nodes, each with the defer usage it came under.
type Nodes<'a> = Vec<(&'a parser::Field, Option<usize>)>;
type Entries<'a> = IndexMap<String, Nodes<'a>>;

impl<'a> Cx<'a> {
    fn inc_state(&self) -> std::sync::MutexGuard<'_, IncState> {
        self.inc
            .as_ref()
            .expect("incremental delivery state")
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    /// A directive's argument values (`getDirectiveValues`), when the node
    /// carries it and the schema declares it.
    fn directive_args(
        &self,
        directives: &[parser::Directive],
        name: &str,
        pos: usize,
    ) -> Result<Option<Map<String, Value>>, GqlError> {
        let Some(d) = directives.iter().find(|d| d.name.value == name) else {
            return Ok(None);
        };
        let Some(def) = self.schema.directives.iter().find(|x| x.name == name) else {
            return Ok(None);
        };
        argument_values(
            self.schema,
            &def.args,
            &d.arguments,
            &self.vars,
            &["@", name],
            self.source,
            pos,
        )
        .map(Some)
    }

    /// `getDeferUsage`: a new defer usage under `parent`, unless `@defer`
    /// is absent or `if: false`.
    fn defer_usage(
        &self,
        directives: &[parser::Directive],
        pos: usize,
        parent: Option<usize>,
    ) -> Result<Option<usize>, GqlError> {
        let Some(args) = self.directive_args(directives, "defer", pos)? else {
            return Ok(None);
        };
        if args.get("if") == Some(&Value::Bool(false)) {
            return Ok(None);
        }
        let mut st = self.inc_state();
        st.usages.push(DeferUsage {
            label: args
                .get("label")
                .and_then(|l| l.as_str())
                .map(str::to_string),
            parent,
        });
        Ok(Some(st.usages.len() - 1))
    }

    /// `getStreamUsage`: `(initialCount, label)`, unless `@stream` is absent
    /// or `if: false`.
    fn stream_usage(
        &self,
        nodes: &[&'a parser::Field],
    ) -> Result<Option<(usize, Option<String>)>, GqlError> {
        let first = nodes[0];
        let Some(args) = self.directive_args(&first.directives, "stream", first.pos)? else {
            return Ok(None);
        };
        if args.get("if") == Some(&Value::Bool(false)) {
            return Ok(None);
        }
        let initial = args
            .get("initialCount")
            .and_then(|n| n.as_u64())
            .unwrap_or(0) as usize;
        Ok(Some((
            initial,
            args.get("label")
                .and_then(|l| l.as_str())
                .map(str::to_string),
        )))
    }

    /// `collectFieldsImpl` with defer usages: each field under the usage of
    /// its nearest `@defer` (else `base`); new usages in `new`.
    fn collect_inc(
        &self,
        runtime: &str,
        set: &'a SelectionSet,
        base: Option<usize>,
        out: &mut Entries<'a>,
        new: &mut Vec<usize>,
        visited: &mut HashMap<&'a str, bool>,
    ) -> Result<(), GqlError> {
        for sel in &set.selections {
            match sel {
                Selection::Field(f) => {
                    if self.included(&f.directives, f.pos)? {
                        out.entry(f.response_key().to_string())
                            .or_default()
                            .push((f, base));
                    }
                }
                Selection::InlineFragment(fr) => {
                    if !self.included(&fr.directives, fr.pos)?
                        || !self.condition_matches(
                            fr.type_condition.as_ref().map(|n| n.value.as_str()),
                            runtime,
                        )
                    {
                        continue;
                    }
                    let usage = match self.defer_usage(&fr.directives, fr.pos, base)? {
                        Some(u) => {
                            new.push(u);
                            Some(u)
                        }
                        None => base,
                    };
                    self.collect_inc(runtime, &fr.selection_set, usage, out, new, visited)?;
                }
                Selection::FragmentSpread(sp) => {
                    if !self.included(&sp.directives, sp.pos)? {
                        continue;
                    }
                    let Some(def) = self.fragments.get(sp.name.value.as_str()).copied() else {
                        continue;
                    };
                    if !self.condition_matches(Some(&def.type_condition.value), runtime) {
                        continue;
                    }
                    let name = def.name.value.as_str();
                    // `visitedFragmentNames`: deferred or not
                    let deferred = self
                        .directive_args(&sp.directives, "defer", sp.pos)?
                        .is_some_and(|a| a.get("if") != Some(&Value::Bool(false)));
                    let usage = if !deferred {
                        if visited.get(name) == Some(&false) {
                            continue;
                        }
                        visited.insert(name, false);
                        base
                    } else {
                        if visited.contains_key(name) {
                            continue;
                        }
                        visited.insert(name, true);
                        let u = self.defer_usage(&sp.directives, sp.pos, base)?;
                        if let Some(u) = u {
                            new.push(u);
                        }
                        u.or(base)
                    };
                    self.collect_inc(runtime, &def.selection_set, usage, out, new, visited)?;
                }
            }
        }
        Ok(())
    }
}

/// `executeCollectedSubfields` under incremental delivery: new delivery
/// groups at this object, the fields of the running unit's defer set now,
/// the others as execution groups.
fn exec_object_inc<'a: 'b, 'b>(
    cx: &'a Cx<'a>,
    type_name: &'a str,
    obj: Obj,
    entries: Entries<'a>,
    new: Vec<usize>,
    dmap: Arc<HashMap<usize, usize>>,
    path: Path<'b>,
) -> BoxFut<'b, Result<Map<String, Value>, GqlError>> {
    Box::pin(async move {
        let mut map = (*dmap).clone();
        let mut new_groups = Vec::new();
        if !new.is_empty() {
            let at = path.to_vec();
            let mut st = cx.inc_state();
            for u in &new {
                let parent = st.usages[*u].parent.and_then(|p| st.group_of(p, &map));
                let label = st.usages[*u].label.clone();
                st.groups.push(Group {
                    path: at.clone(),
                    label,
                    parent,
                });
                let g = st.groups.len() - 1;
                map.insert(*u, g);
                new_groups.push(g);
            }
        }
        let dmap = Arc::new(map);
        // `buildExecutionPlan`
        type Fields<'a> = Vec<(String, Nodes<'a>)>;
        let mut now: Fields<'a> = Vec::new();
        let mut later: Vec<(Vec<usize>, Fields<'a>)> = Vec::new();
        {
            let st = cx.inc_state();
            for (key, list) in entries {
                let usages: Vec<Option<usize>> = list.iter().map(|(_, u)| *u).collect();
                let set = st.filtered_set(&usages);
                if same_set(&set, &st.defer_set) {
                    now.push((key, list));
                    continue;
                }
                match later.iter_mut().find(|(s, _)| same_set(s, &set)) {
                    Some((_, fields)) => fields.push((key, list)),
                    None => later.push((set, vec![(key, list)])),
                }
            }
        }
        let out = exec_fields_inc(cx, type_name, &obj, &now, &dmap, path).await?;
        if !new_groups.is_empty() {
            let mut st = cx.inc_state();
            st.frames
                .last_mut()
                .expect("a frame")
                .groups
                .extend(new_groups);
        }
        for (set, fields) in later {
            run_task(cx, type_name, &obj, set, &fields, &dmap, path).await;
        }
        Ok(out)
    })
}

async fn exec_fields_inc<'a>(
    cx: &'a Cx<'a>,
    type_name: &'a str,
    obj: &Obj,
    fields: &[(String, Nodes<'a>)],
    dmap: &Arc<HashMap<usize, usize>>,
    path: Path<'_>,
) -> Result<Map<String, Value>, GqlError> {
    let mut out = Map::with_capacity(fields.len());
    for (key, list) in fields {
        let nodes: Vec<&'a parser::Field> = list.iter().map(|(n, _)| *n).collect();
        let Some(def) = cx.field_def(type_name, &nodes[0].name.value) else {
            continue;
        };
        let inc = IncField {
            usages: Arc::new(list.iter().map(|(_, u)| *u).collect()),
            dmap: dmap.clone(),
        };
        let v = execute_field(
            cx,
            type_name,
            obj,
            def,
            &nodes,
            Path::Key(&path, key.as_str()),
            Some(inc),
        )
        .await?;
        out.insert(key.clone(), v);
    }
    Ok(out)
}

/// Run one unit (an execution group, a stream item) on its own: its own
/// errors, the work it uncovers, whether it reached the database.
/// Whether a unit waited on anything (a query, or an async relationship
/// resolver, as graphql-js awaits gqlize's), and the batches its queries all
/// went through, if they did.
struct Waited {
    io: bool,
    batched: Option<Vec<String>>,
}

async fn isolated<'a, T>(
    cx: &'a Cx<'a>,
    defer_set: Vec<usize>,
    run: impl std::future::Future<Output = T>,
) -> (T, Vec<GqlError>, Waited, Work) {
    let saved_errors = std::mem::take(&mut *cx.errors.lock().unwrap_or_else(|p| p.into_inner()));
    let saved_set = {
        let mut st = cx.inc_state();
        st.frames.push(Work::default());
        std::mem::replace(&mut st.defer_set, defer_set)
    };
    let trace_len = |cx: &Cx<'_>| {
        cx.scope
            .trace
            .as_ref()
            .map_or(0, |t| t.lock().unwrap_or_else(|p| p.into_inner()).len())
    };
    let before = cx.scope.queries.load(std::sync::atomic::Ordering::Relaxed);
    let trace_before = trace_len(cx);
    let out = run.await;
    let all_sent = cx.scope.queries.load(std::sync::atomic::Ordering::Relaxed) - before;
    let trace_after = trace_len(cx);
    let (errors, nulled) = std::mem::replace(
        &mut *cx.errors.lock().unwrap_or_else(|p| p.into_inner()),
        saved_errors,
    );
    let mut st = cx.inc_state();
    st.defer_set = saved_set;
    let mut work = st.frames.pop().unwrap_or_default();
    if let Some(parent) = st.frames.last_mut() {
        parent.nested_trace.push(trace_before..trace_after);
        parent.nested_sent += all_sent;
    }
    let sent = all_sent - work.nested_sent;
    let events: Vec<Option<String>> = cx.scope.trace.as_ref().map_or(Vec::new(), |t| {
        let t = t.lock().unwrap_or_else(|p| p.into_inner());
        (trace_before..trace_after)
            .filter(|i| !work.nested_trace.iter().any(|r| r.contains(i)))
            .map(|i| t[i].clone())
            .collect()
    });
    let shapes: Vec<String> = events.iter().flatten().cloned().collect();
    let waited = Waited {
        io: sent > 0 || !events.is_empty(),
        batched: (sent > 0 && sent == shapes.len()).then_some(shapes),
    };
    filter_work(&st, &mut work, &nulled);
    (out, errors, waited, work)
}

async fn run_task<'a>(
    cx: &'a Cx<'a>,
    type_name: &'a str,
    obj: &Obj,
    set: Vec<usize>,
    fields: &[(String, Nodes<'a>)],
    dmap: &Arc<HashMap<usize, usize>>,
    path: Path<'_>,
) {
    let groups: Vec<usize> = {
        let st = cx.inc_state();
        set.iter().filter_map(|u| st.group_of(*u, dmap)).collect()
    };
    let (data, errors, waited, work) = isolated(
        cx,
        set,
        exec_fields_inc(cx, type_name, obj, fields, dmap, path),
    )
    .await;
    let mut st = cx.inc_state();
    st.tasks.push(Task {
        groups,
        path: path.to_vec(),
        data,
        errors,
        io: waited.io,
        batched: waited.batched,
        work,
    });
    let t = st.tasks.len() - 1;
    st.frames.last_mut().expect("a frame").tasks.push(t);
}

/// A `@stream` list's items past `initialCount`, each completed on its own
/// (their nodes' defer usages cleared, as graphql-js streams them).
#[allow(clippy::too_many_arguments)]
async fn stream_items<'a: 'b, 'b>(
    cx: &'a Cx<'a>,
    inner: &'b TypeRef,
    parent: &'b str,
    field: &'b str,
    nodes: &'b [&'a parser::Field],
    path: Path<'b>,
    initial: usize,
    rest: Vec<Resolved>,
    label: Option<String>,
) {
    let item_inc = IncField {
        usages: Arc::new(vec![None; nodes.len()]),
        dmap: Arc::new(HashMap::new()),
    };
    let mut rec = StreamRec {
        path: path.to_vec(),
        label,
        items: Vec::new(),
        failure: None,
    };
    for (i, item) in rest.into_iter().enumerate() {
        let index = initial + i;
        let item_path = Path::Index(&path, index);
        let (result, mut errors, waited, work) = isolated(
            cx,
            Vec::new(),
            complete(
                cx,
                inner,
                parent,
                field,
                nodes,
                item_path,
                item,
                Some(item_inc.clone()),
            ),
        )
        .await;
        match result {
            Ok(value) => rec.items.push(StreamItem {
                value,
                errors,
                io: waited.io,
                work,
            }),
            Err(e) if matches!(inner, TypeRef::NonNull(_)) => {
                rec.failure = Some(e);
                break;
            }
            Err(e) => {
                errors.push(e);
                rec.items.push(StreamItem {
                    value: Value::Null,
                    errors,
                    io: waited.io,
                    work,
                });
            }
        }
    }
    let mut st = cx.inc_state();
    st.streams.push(rec);
    let s = st.streams.len() - 1;
    st.frames.last_mut().expect("a frame").streams.push(s);
}

fn path_json(path: &[PathSeg]) -> Value {
    Value::Array(
        path.iter()
            .map(|p| match p {
                PathSeg::Key(k) => Value::String(k.clone()),
                PathSeg::Index(i) => Value::from(*i),
            })
            .collect(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Node {
    Group(usize),
    Stream(usize),
}

/// graphql-js's `WorkQueue` and `IncrementalPublisher`, replayed over the
/// units the execution ran.
fn publish(response: Response, mut st: IncState) -> IncrementalResult {
    let mut root_work = std::mem::take(&mut st.frames[0]);
    let nulled = std::mem::take(&mut st.nulled);
    filter_work(&st, &mut root_work, &nulled);
    let mut q = Queue::new(&st);
    let (groups, streams) = q.integrate(&root_work, None);
    let groups = q.prune(&groups);
    for g in &groups {
        q.root_groups.insert(*g);
    }
    for s in &streams {
        q.root_streams.insert(*s);
    }
    if q.root_groups.is_empty() && q.root_streams.is_empty() && q.tasks_pending() == 0 {
        return IncrementalResult::Single(response);
    }
    let pending = q.pending(&groups, &streams);
    let mut initial = Map::new();
    if !response.errors.is_empty() {
        initial.insert(
            "errors".into(),
            Value::Array(response.errors.iter().map(GqlError::to_json).collect()),
        );
    }
    initial.insert("data".into(), response.data.clone().unwrap_or(Value::Null));
    initial.insert("pending".into(), Value::Array(pending));
    initial.insert("hasNext".into(), Value::Bool(true));
    // `started`: the root groups' tasks, then the root streams
    for g in groups {
        q.start_group(g);
    }
    for s in streams {
        q.active_streams.push(s);
    }
    let mut subsequent = Vec::new();
    loop {
        let mut payload = Payload::default();
        q.wave += 1;
        if !q.ready.is_empty() {
            q.drain(&mut payload);
        } else if !q.active_streams.is_empty() {
            q.stream_step(&mut payload);
        } else if let Some((t, wave)) = q.io.pop_front() {
            // and the tasks started with it whose batched loads it shares
            q.ready.push_back(Event::Task(t));
            if let Some(b) = &q.st.tasks[t].batched {
                while let Some(&(u, w)) = q.io.front() {
                    if w != wave || q.st.tasks[u].batched.as_ref() != Some(b) {
                        break;
                    }
                    q.io.pop_front();
                    q.ready.push_back(Event::Task(u));
                }
            }
            q.drain(&mut payload);
        } else {
            break;
        }
        let done = q.finished();
        subsequent.push(payload.json(done));
        if done {
            break;
        }
    }
    IncrementalResult::Incremental {
        initial: Value::Object(initial),
        subsequent,
    }
}

enum Event {
    Task(usize),
}

#[derive(Default)]
struct Payload {
    pending: Vec<Value>,
    incremental: Vec<Value>,
    completed: Vec<Value>,
}

impl Payload {
    fn json(self, done: bool) -> Value {
        let mut o = Map::new();
        o.insert("hasNext".into(), Value::Bool(!done));
        if !self.pending.is_empty() {
            o.insert("pending".into(), Value::Array(self.pending));
        }
        if !self.incremental.is_empty() {
            o.insert("incremental".into(), Value::Array(self.incremental));
        }
        if !self.completed.is_empty() {
            o.insert("completed".into(), Value::Array(self.completed));
        }
        Value::Object(o)
    }
}

struct GroupNode {
    child_groups: Vec<usize>,
    tasks: indexmap::IndexSet<usize>,
    pending: usize,
}

struct Queue<'s> {
    st: &'s IncState,
    group_nodes: HashMap<usize, GroupNode>,
    root_groups: indexmap::IndexSet<usize>,
    root_streams: indexmap::IndexSet<usize>,
    started: HashSet<usize>,
    task_streams: HashMap<usize, Vec<usize>>,
    ready: std::collections::VecDeque<Event>,
    /// Started tasks that wait on something, with the payload they started in.
    io: std::collections::VecDeque<(usize, usize)>,
    wave: usize,
    /// Started streams, and how far each has been delivered.
    active_streams: Vec<usize>,
    stream_pos: HashMap<usize, usize>,
    ids: HashMap<Node, String>,
    next_id: usize,
}

impl<'s> Queue<'s> {
    fn new(st: &'s IncState) -> Self {
        Queue {
            st,
            group_nodes: HashMap::new(),
            root_groups: Default::default(),
            root_streams: Default::default(),
            started: HashSet::new(),
            task_streams: HashMap::new(),
            ready: Default::default(),
            io: Default::default(),
            wave: 0,
            active_streams: Vec::new(),
            stream_pos: HashMap::new(),
            ids: HashMap::new(),
            next_id: 0,
        }
    }

    fn tasks_pending(&self) -> usize {
        self.group_nodes.values().map(|g| g.pending).sum()
    }

    fn finished(&self) -> bool {
        self.root_groups.is_empty() && self.root_streams.is_empty()
    }

    fn ensure_id(&mut self, n: Node) -> String {
        if let Some(id) = self.ids.get(&n) {
            return id.clone();
        }
        let id = self.next_id.to_string();
        self.next_id += 1;
        self.ids.insert(n, id.clone());
        id
    }

    /// `_toPendingResults`.
    fn pending(&mut self, groups: &[usize], streams: &[usize]) -> Vec<Value> {
        let mut out = Vec::new();
        for g in groups {
            let id = self.ensure_id(Node::Group(*g));
            let group = &self.st.groups[*g];
            let mut p = json!({ "id": id, "path": path_json(&group.path) });
            if let Some(l) = &group.label {
                p["label"] = json!(l);
            }
            out.push(p);
        }
        for s in streams {
            let id = self.ensure_id(Node::Stream(*s));
            let stream = &self.st.streams[*s];
            let mut p = json!({ "id": id, "path": path_json(&stream.path) });
            if let Some(l) = &stream.label {
                p["label"] = json!(l);
            }
            out.push(p);
        }
        out
    }

    /// `maybeIntegrateWork`: new root groups and new streams.
    fn integrate(&mut self, work: &Work, parent_task: Option<usize>) -> (Vec<usize>, Vec<usize>) {
        // `addGroups`
        let set: HashSet<usize> = work.groups.iter().copied().collect();
        let mut visited = HashSet::new();
        let mut new_roots = Vec::new();
        for g in &work.groups {
            self.add_group(*g, &set, &mut new_roots, &mut visited, parent_task);
        }
        for t in &work.tasks {
            self.add_task(*t);
        }
        let streams = match parent_task {
            None => work.streams.clone(),
            Some(t) => {
                self.task_streams
                    .entry(t)
                    .or_default()
                    .extend(work.streams.iter().copied());
                Vec::new()
            }
        };
        (new_roots, streams)
    }

    fn add_group(
        &mut self,
        g: usize,
        set: &HashSet<usize>,
        new_roots: &mut Vec<usize>,
        visited: &mut HashSet<usize>,
        parent_task: Option<usize>,
    ) {
        if !visited.insert(g) {
            return;
        }
        let parent = self.st.groups[g].parent;
        if let Some(p) = parent.filter(|p| set.contains(p)) {
            self.add_group(p, set, new_roots, visited, parent_task);
        }
        self.group_nodes.insert(
            g,
            GroupNode {
                child_groups: Vec::new(),
                tasks: Default::default(),
                pending: 0,
            },
        );
        match parent {
            None if parent_task.is_none() => new_roots.push(g),
            Some(p) => {
                if let Some(n) = self.group_nodes.get_mut(&p) {
                    n.child_groups.push(g);
                }
            }
            None => {}
        }
    }

    fn add_task(&mut self, t: usize) {
        let mut start = false;
        for g in &self.st.tasks[t].groups {
            if let Some(n) = self.group_nodes.get_mut(g) {
                n.tasks.insert(t);
                n.pending += 1;
                if self.root_groups.contains(g) {
                    start = true;
                }
            }
        }
        if start {
            self.start_task(t);
        }
    }

    /// `pruneEmptyGroups`.
    fn prune(&mut self, groups: &[usize]) -> Vec<usize> {
        let mut out = Vec::new();
        for g in groups {
            let Some(n) = self.group_nodes.get(g) else {
                continue;
            };
            if n.pending == 0 {
                let children = n.child_groups.clone();
                self.group_nodes.remove(g);
                out.extend(self.prune(&children));
            } else {
                out.push(*g);
            }
        }
        out
    }

    fn start_group(&mut self, g: usize) {
        let tasks: Vec<usize> = self
            .group_nodes
            .get(&g)
            .map(|n| n.tasks.iter().copied().collect())
            .unwrap_or_default();
        for t in tasks {
            self.start_task(t);
        }
    }

    /// A task that did not reach the database is ready at once; one that did
    /// finishes later, in the order started.
    fn start_task(&mut self, t: usize) {
        if !self.started.insert(t) {
            return;
        }
        if self.st.tasks[t].io {
            self.io.push_back((t, self.wave));
        } else {
            self.ready.push_back(Event::Task(t));
        }
    }

    fn start_new_work(&mut self, groups: &[usize], streams: &[usize]) {
        for g in groups {
            self.root_groups.insert(*g);
            self.start_group(*g);
        }
        for s in streams {
            self.root_streams.insert(*s);
            self.active_streams.push(*s);
        }
    }

    /// Handle every ready event, and those that become ready meanwhile.
    fn drain(&mut self, payload: &mut Payload) {
        while let Some(Event::Task(t)) = self.ready.pop_front() {
            self.task_done(t, payload);
        }
    }

    /// `taskSuccess` / `taskFailure`.
    fn task_done(&mut self, t: usize, payload: &mut Payload) {
        let st = self.st;
        let task = &st.tasks[t];
        if let Err(error) = &task.data {
            // `taskFailure`: every group of it fails
            for g in &task.groups {
                if self.group_nodes.contains_key(g) {
                    let id = self.ensure_id(Node::Group(*g));
                    payload
                        .completed
                        .push(json!({ "id": id, "errors": [error.to_json()] }));
                    self.ids.remove(&Node::Group(*g));
                    self.remove_group(*g);
                    self.root_groups.shift_remove(g);
                }
            }
            return;
        }
        self.integrate(&task.work, Some(t));
        let mut new_groups = Vec::new();
        let mut new_streams = Vec::new();
        for g in &task.groups {
            let finish = match self.group_nodes.get_mut(g) {
                Some(n) => {
                    n.pending = n.pending.saturating_sub(1);
                    self.root_groups.contains(g) && n.pending == 0
                }
                None => false,
            };
            if finish {
                let (groups, streams) = self.finish_group(*g, payload);
                new_groups.extend(groups);
                new_streams.extend(streams);
            }
        }
        self.start_new_work(&new_groups, &new_streams);
    }

    /// `finishGroupSuccess`, published: the group's values, its completion,
    /// and what it uncovered as pending.
    fn finish_group(&mut self, g: usize, payload: &mut Payload) -> (Vec<usize>, Vec<usize>) {
        let st = self.st;
        let Some(node) = self.group_nodes.remove(&g) else {
            return (Vec::new(), Vec::new());
        };
        let id = self.ensure_id(Node::Group(g));
        let mut new_streams = Vec::new();
        for t in &node.tasks {
            if !self.started.contains(t) {
                continue;
            }
            let task = &st.tasks[*t];
            if let Ok(data) = &task.data {
                // `_getBestIdAndSubPath`
                let mut max = st.groups[g].path.len();
                let mut best = id.clone();
                for dg in &task.groups {
                    if *dg == g {
                        continue;
                    }
                    if let Some(other) = self.ids.get(&Node::Group(*dg)) {
                        let len = st.groups[*dg].path.len();
                        if len > max {
                            max = len;
                            best = other.clone();
                        }
                    }
                }
                let mut entry = json!({ "id": best, "data": Value::Object(data.clone()) });
                if !task.errors.is_empty() {
                    entry["errors"] =
                        Value::Array(task.errors.iter().map(GqlError::to_json).collect());
                }
                if task.path.len() > max {
                    entry["subPath"] = path_json(&task.path[max..]);
                }
                payload.incremental.push(entry);
            }
            new_streams.extend(self.task_streams.remove(t).unwrap_or_default());
            self.remove_task(*t);
        }
        let new_groups = self.prune(&node.child_groups);
        self.root_groups.shift_remove(&g);
        payload.completed.push(json!({ "id": id }));
        self.ids.remove(&Node::Group(g));
        let pending = self.pending(&new_groups, &new_streams);
        payload.pending.extend(pending);
        (new_groups, new_streams)
    }

    fn remove_task(&mut self, t: usize) {
        for g in &self.st.tasks[t].groups {
            if let Some(n) = self.group_nodes.get_mut(g) {
                n.tasks.shift_remove(&t);
            }
        }
    }

    fn remove_group(&mut self, g: usize) {
        let Some(node) = self.group_nodes.remove(&g) else {
            return;
        };
        for t in &node.tasks {
            if self.st.tasks[*t]
                .groups
                .iter()
                .all(|tg| !self.group_nodes.contains_key(tg))
            {
                self.remove_task(*t);
            }
        }
        for c in node.child_groups {
            self.remove_group(c);
        }
    }

    /// One payload of streams: the items of every started stream that are
    /// ready (up to one that waits on something); when every stream's next
    /// item waits, the first stream's alone. A stream completes with its last
    /// items.
    fn stream_step(&mut self, payload: &mut Payload) {
        let st = self.st;
        let mut took: Vec<(usize, Vec<usize>)> = Vec::new();
        for s in &self.active_streams {
            let pos = self.stream_pos.get(s).copied().unwrap_or(0);
            let items = &st.streams[*s].items;
            let end = (pos..items.len())
                .find(|i| items[*i].io)
                .unwrap_or(items.len());
            took.push((*s, (pos..end).collect()));
        }
        if took.iter().all(|(s, t)| {
            t.is_empty()
                && self.stream_pos.get(s).copied().unwrap_or(0) < st.streams[*s].items.len()
        }) {
            // every stream's next item waits: the first's, alone
            let s = self.active_streams[0];
            let pos = self.stream_pos.get(&s).copied().unwrap_or(0);
            took = vec![(s, vec![pos])];
        }
        let mut new_groups = Vec::new();
        let mut new_streams = Vec::new();
        for (s, taken) in took {
            let stream = &st.streams[s];
            let id = self.ensure_id(Node::Stream(s));
            if !taken.is_empty() {
                let mut items = Vec::new();
                let mut errors = Vec::new();
                for i in &taken {
                    let item = &stream.items[*i];
                    let (g, s2) = self.integrate(&item.work, None);
                    let g = self.prune(&g);
                    new_groups.extend(g);
                    new_streams.extend(s2);
                    items.push(item.value.clone());
                    errors.extend(item.errors.iter().map(GqlError::to_json));
                }
                let mut entry = json!({ "id": id, "items": items });
                if !errors.is_empty() {
                    entry["errors"] = Value::Array(errors);
                }
                payload.incremental.push(entry);
            }
            let pos = self.stream_pos.get(&s).copied().unwrap_or(0) + taken.len();
            self.stream_pos.insert(s, pos);
            if pos >= stream.items.len() {
                match &stream.failure {
                    Some(e) => payload
                        .completed
                        .push(json!({ "id": id, "errors": [e.to_json()] })),
                    None => payload.completed.push(json!({ "id": id })),
                }
                self.ids.remove(&Node::Stream(s));
                self.root_streams.shift_remove(&s);
                self.active_streams.retain(|x| *x != s);
            }
        }
        let pending = self.pending(&new_groups, &new_streams);
        payload.pending.extend(pending);
        self.start_new_work(&new_groups, &new_streams);
        // what became ready meanwhile goes with it
        self.drain(payload);
    }
}
