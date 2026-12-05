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
//! Fields run one after another in document order. gqlize patches graphql-js
//! to run mutation selection sets serially at every depth; queries have no
//! side effects, so serial query execution only fixes the error order, which
//! for gqlize's resolvers is document order too.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{Map, Value};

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
    pub fn root_value(mut self, value: Value) -> Self {
        self.root_value = Some(value);
        self
    }
    pub fn without_filters(mut self, names: &[&str]) -> Self {
        self.without_filters = names.iter().map(|n| n.to_string()).collect();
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
pub struct Executor {
    pub schema: Arc<Schema>,
    pub engine: Arc<Engine>,
}

/// Fields grouped by response key, in order.
type Grouped<'a> = IndexMap<String, Vec<&'a parser::Field>>;

struct Cx<'a> {
    schema: &'a Schema,
    schema_arc: Arc<Schema>,
    engine: &'a Engine,
    source: &'a str,
    fragments: HashMap<&'a str, &'a FragmentDefinition>,
    vars: Map<String, Value>,
    scope: ormize::scope::ScopeCx,
    /// Collected errors and the positions they nulled (`CollectedErrors`).
    errors: Mutex<(Vec<GqlError>, Vec<Vec<PathSeg>>)>,
}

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

    fn field_def(&self, type_name: &str, name: &str) -> Option<Field<Resolve>> {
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
        match self.type_def(type_name)? {
            TypeDef::Object { fields, .. } | TypeDef::Interface { fields, .. } => {
                fields.iter().find(|f| f.name == name).cloned()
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
                &format!("@{name}"),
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

    /// The look-ahead below a field, `depth` levels deep.
    fn lookahead(&self, field: &Field<Resolve>, nodes: &[&parser::Field], depth: usize) -> Sel {
        let first = nodes[0];
        let args = argument_values(
            self.schema,
            &field.args,
            &first.arguments,
            &self.vars,
            "",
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
                    sel.children.push(self.lookahead(&def, &group, depth - 1));
                }
            }
        }
        sel
    }
}

fn with(path: &[PathSeg], seg: PathSeg) -> Vec<PathSeg> {
    let mut p = path.to_vec();
    p.push(seg);
    p
}

impl Executor {
    pub fn new(schema: Schema, engine: Arc<Engine>) -> Self {
        Executor {
            schema: Arc::new(schema),
            engine,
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
        let doc = match parser::parse(source) {
            Ok(d) => d,
            Err(e) => return Err(Response::errors(vec![e])),
        };
        let errors = crate::gql::validate::validate(&self.schema, &doc, source);
        if !errors.is_empty() {
            return Err(Response::errors(errors));
        }
        let (op, fragments, vars) = self.prepare(&doc, &req)?;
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
            schema: &self.schema,
            schema_arc: self.schema.clone(),
            engine: &self.engine,
            source,
            fragments,
            vars,
            scope: self.engine.scope_cx(req.context.clone()),
            errors: Mutex::new((Vec::new(), Vec::new())),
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
            &format!("{root}.{}", def.name),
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
            registry: self.engine.registry.clone(),
        };
        let events = (subscribe.0)(call)
            .await
            .map_err(|m| Response::errors(vec![cx.located(m, None, &nodes, &path)]))?;
        let exec = Executor {
            schema: self.schema.clone(),
            engine: self.engine.clone(),
        };
        Ok(Box::pin(events.then(move |event| {
            let exec = Executor {
                schema: exec.schema.clone(),
                engine: exec.engine.clone(),
            };
            let req = req.clone();
            async move {
                match event {
                    Ok(v) => exec.execute(req.root_value(v)).await,
                    Err(m) => Response::errors(vec![GqlError::new(m)]),
                }
            }
        })))
    }

    pub async fn execute(&self, req: Request) -> Response {
        let source = req.query.as_str();
        let doc = match parser::parse(source) {
            Ok(d) => d,
            Err(e) => return Response::errors(vec![e]),
        };
        let errors = crate::gql::validate::validate(&self.schema, &doc, source);
        if !errors.is_empty() {
            return Response::errors(errors);
        }
        let (op, fragments, vars) = match self.prepare(&doc, &req) {
            Ok(p) => p,
            Err(r) => return r,
        };
        // Postgres row-level security: the whole request runs in one
        // transaction opened with the request's settings and role
        let rls_txn = match (self.engine.rls_active(), &self.engine.rls) {
            (true, Some(config)) => match config.begin(&self.engine.conn, &req.context).await {
                Ok(t) => Some(Arc::new(t)),
                Err(e) => {
                    return Response {
                        errors: vec![GqlError::new(e.message)],
                        data: Some(Value::Null),
                    }
                }
            },
            _ => None,
        };
        let cx = Cx {
            schema: &self.schema,
            schema_arc: self.schema.clone(),
            engine: &self.engine,
            source,
            fragments,
            vars,
            scope: {
                let mut sc = self.engine.scope_cx(req.context.clone());
                sc.bypass = req.without_filters.iter().cloned().collect();
                sc.txn = rls_txn.clone();
                sc
            },
            errors: Mutex::new((Vec::new(), Vec::new())),
        };
        let root = match op.operation {
            OperationType::Query => Some(self.schema.query.clone()),
            OperationType::Mutation => self.schema.mutation.clone(),
            OperationType::Subscription => self.schema.subscription.clone(),
        };
        let root_obj = match (&op.operation, &req.root_value) {
            (OperationType::Subscription, Some(Value::Object(o))) => Obj::Json(Arc::new(o.clone())),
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
            Some(root) => {
                let result = match cx.collect_sub_root(&root, &op.selection_set) {
                    Ok(grouped) => execute_fields(&cx, &root, root_obj, grouped, Vec::new()).await,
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
        let mut errors = std::mem::take(&mut cx.errors.lock().unwrap_or_else(|p| p.into_inner()).0);
        drop(cx);
        if let Some(t) = rls_txn.and_then(|t| Arc::try_unwrap(t).ok()) {
            if let Err(e) = t.commit().await {
                errors.push(GqlError::new(ormize::OrmError::from(e).message));
            }
        }
        Response {
            errors,
            data: Some(data),
        }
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

/// `executeFields` (serially).
fn execute_fields<'a>(
    cx: &'a Cx<'a>,
    type_name: &'a str,
    obj: Obj,
    grouped: Grouped<'a>,
    path: Vec<PathSeg>,
) -> BoxFut<'a, Result<Map<String, Value>, GqlError>> {
    Box::pin(async move {
        let mut out = Map::new();
        for (key, nodes) in grouped {
            let Some(def) = cx.field_def(type_name, &nodes[0].name.value) else {
                continue;
            };
            let field_path = with(&path, PathSeg::Key(key.clone()));
            let v = execute_field(cx, type_name, &obj, def, nodes, field_path).await?;
            out.insert(key, v);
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
    def: Field<Resolve>,
    nodes: Vec<&'a parser::Field>,
    path: Vec<PathSeg>,
) -> Result<Value, GqlError> {
    let result = run_field(cx, type_name, obj, &def, &nodes, &path).await;
    match result {
        Ok(v) => Ok(v),
        Err(e) if matches!(def.ty, TypeRef::NonNull(_)) => Err(e),
        Err(e) => {
            cx.record(e, &path);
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
    path: &[PathSeg],
) -> Result<Value, GqlError> {
    let first = nodes[0];
    let args = argument_values(
        cx.schema,
        &def.args,
        &first.arguments,
        &cx.vars,
        &format!("{type_name}.{}", def.name),
        cx.source,
        first.pos,
    )
    .map_err(|mut e| {
        e.path = Some(path.to_vec());
        e
    })?;
    let resolved = resolve(cx, type_name, obj, def, nodes, &args)
        .await
        .map_err(|e| cx.located(e.message, e.extensions, nodes, path))?;
    complete(
        cx,
        &def.ty,
        type_name,
        &def.name,
        nodes,
        path.to_vec(),
        resolved,
    )
    .await
}

/// `completeValue`.
fn complete<'a: 'b, 'b>(
    cx: &'a Cx<'a>,
    ty: &'b TypeRef,
    parent: &'b str,
    field: &'b str,
    nodes: &'b [&'a parser::Field],
    path: Vec<PathSeg>,
    resolved: Resolved,
) -> BoxFut<'b, Result<Value, GqlError>> {
    Box::pin(async move {
        match ty {
            TypeRef::NonNull(inner) => {
                let v = complete(cx, inner, parent, field, nodes, path.clone(), resolved).await?;
                if v.is_null() {
                    return Err(cx.located(
                        format!("Cannot return null for non-nullable field {parent}.{field}."),
                        None,
                        nodes,
                        &path,
                    ));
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
                        &path,
                    ));
                };
                let mut out = Vec::with_capacity(items.len());
                for (i, item) in items.into_iter().enumerate() {
                    let item_path = with(&path, PathSeg::Index(i));
                    match complete(cx, inner, parent, field, nodes, item_path.clone(), item).await {
                        Ok(v) => out.push(v),
                        Err(e) if matches!(**inner, TypeRef::NonNull(_)) => return Err(e),
                        Err(e) => {
                            cx.record(e, &item_path);
                            out.push(Value::Null);
                        }
                    }
                }
                Ok(Value::Array(out))
            }
            TypeRef::Named(name) => match cx.type_def(name) {
                Some(TypeDef::Scalar { .. } | TypeDef::Enum { .. }) => {
                    let Resolved::Leaf(v) = resolved else {
                        return Ok(Value::Null);
                    };
                    if v.is_null() {
                        return Ok(Value::Null);
                    }
                    leaf_output(cx.schema, name, &v).map_err(|m| cx.located(m, None, nodes, &path))
                }
                Some(TypeDef::Object { .. } | TypeDef::Interface { .. }) => {
                    let Resolved::Obj(obj) = resolved else {
                        return Ok(Value::Null);
                    };
                    let runtime: String = match (cx.type_def(name), &obj) {
                        (Some(TypeDef::Interface { .. }), Obj::Row(r)) => r.model.clone(),
                        (Some(TypeDef::Interface { .. }), Obj::Intro(i)) => {
                            i.type_name().to_string()
                        }
                        _ => name.clone(),
                    };
                    let Some((runtime, _)) = cx.schema.types.get_key_value(runtime.as_str()) else {
                        return Ok(Value::Null);
                    };
                    let runtime: &'a str = runtime.as_str();
                    let grouped = cx.collect_sub(runtime, nodes).map_err(|mut e| {
                        e.path = Some(path.clone());
                        e
                    })?;
                    execute_fields(cx, runtime, obj, grouped, path)
                        .await
                        .map(Value::Object)
                }
                _ => Ok(Value::Null),
            },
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
            Obj::Intro(i) => Ok(introspection::resolve(cx.schema, i, &def.name, args)),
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
            let sel = cx.lookahead(def, nodes, 5);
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
            let v = engine
                .call_method(model, method, args, None, &cx.scope)
                .await?;
            Ok(cx.method_value(&def.ty, v))
        }
        Resolve::InstanceMethod { model, method } => {
            let v = engine
                .call_method(model, method, args, Some(row(obj)?), &cx.scope)
                .await?;
            Ok(cx.method_value(&def.ty, v))
        }
        Resolve::Extend(f) => {
            let call = crate::schema::ExtendCall {
                args: args.clone(),
                context: cx.scope.context.clone(),
                conn: engine.conn.clone(),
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
                    &cx.lookahead(def, nodes, 2),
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
