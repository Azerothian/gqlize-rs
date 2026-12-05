//! CSV uploads on the model mutation field (gqlize `resolvers/csv.ts`):
//! turning a row's text cells into the `input` / `where` a JSON caller
//! would have sent.
//!
//! The model layer reads the file and runs the writes
//! (`ormize::csv`); what it cannot do is type a cell. So every
//! cell is converted against the input type the same field takes on the
//! JSON path, then put through graphql's own input validation and coercion:
//! a CSV can send nothing a JSON argument could not.
//!
//! A header is a path into that argument, so a row reaches relationship
//! verbs and every filter operator the input types offer, and the columns
//! sharing a path prefix build one nested object between them.

use std::collections::BTreeMap;
use std::sync::Arc;

use ormize::csv::header::{
    csv_boolean, csv_json, csv_list, csv_number, is_where_header, parse_header, Segment, CSV_REF,
    CSV_WHERE,
};
use ormize::csv::{Columns, CsvCells, CsvError, CsvOperation, CsvRequest, CsvRows, RowArgs};
use ormize::model::Registry;
use serde_json::{Map, Value};

use crate::engine::Error;
use crate::ir::{Field, InputValue, TypeDef, TypeRef};
use crate::schema::{Resolve, Schema};

fn nullable(t: &TypeRef) -> &TypeRef {
    match t {
        TypeRef::NonNull(inner) => inner,
        other => other,
    }
}

/// The input object a type names (lists and non-null unwrapped).
fn input_object(schema: &Schema, t: &TypeRef) -> Option<String> {
    let name = t.named_type();
    matches!(schema.types.get(name), Some(TypeDef::Input { .. })).then(|| name.to_string())
}

/// The input object the type itself is (only non-null unwrapped).
fn input_object_here(schema: &Schema, t: &TypeRef) -> Option<String> {
    match nullable(t) {
        TypeRef::Named(n)
            if matches!(schema.types.get(n.as_str()), Some(TypeDef::Input { .. })) =>
        {
            Some(n.clone())
        }
        _ => None,
    }
}

fn input_fields<'s>(schema: &'s Schema, name: &str) -> &'s [InputValue] {
    match schema.types.get(name) {
        Some(TypeDef::Input { fields, .. }) => fields,
        _ => &[],
    }
}

fn input_field<'s>(schema: &'s Schema, type_name: &str, field: &str) -> Option<&'s InputValue> {
    input_fields(schema, type_name)
        .iter()
        .find(|f| f.name == field)
}

/// The `input` and `where` types one operation's rows are held to, read off
/// the field being resolved.
#[derive(Debug, Clone, Default)]
struct Types {
    input: Option<String>,
    where_: Option<String>,
}

fn csv_types(schema: &Schema, field: &Field<Resolve>, op: CsvOperation) -> Types {
    let arg = |name: &str| {
        field
            .args
            .iter()
            .find(|a| a.name == name)
            .and_then(|a| input_object(schema, &a.ty))
    };
    match op {
        CsvOperation::Create => Types {
            input: arg("create"),
            where_: None,
        },
        CsvOperation::Update => {
            let update = arg("update");
            let sub = |n: &str| {
                update
                    .as_deref()
                    .and_then(|u| input_field(schema, u, n))
                    .and_then(|f| input_object(schema, &f.ty))
            };
            Types {
                input: sub("input"),
                where_: sub("where"),
            }
        }
        CsvOperation::Delete => Types {
            input: None,
            where_: arg("delete"),
        },
    }
}

/// A cell as the value its field's type takes. Only the types whose JSON
/// value is not a string need converting.
fn cell_value(schema: &Schema, raw: &Value, ty: &TypeRef) -> Result<Value, CsvError> {
    let Value::String(raw) = raw else {
        return Ok(raw.clone());
    };
    match nullable(ty) {
        TypeRef::List(item) => {
            if input_object_here(schema, item).is_some() {
                csv_json(raw)
            } else {
                csv_list(raw)?
                    .iter()
                    .map(|v| cell_value(schema, v, item))
                    .collect::<Result<Vec<_>, _>>()
                    .map(Value::Array)
            }
        }
        TypeRef::Named(n) => match schema.types.get(n.as_str()) {
            Some(TypeDef::Input { .. }) => csv_json(raw),
            Some(TypeDef::Scalar { .. }) => match n.as_str() {
                "Int" => csv_number(raw, true),
                "Float" => csv_number(raw, false),
                "Boolean" => csv_boolean(raw),
                "GQLTJson" => csv_json(raw),
                _ => Ok(Value::String(raw.clone())),
            },
            _ => Ok(Value::String(raw.clone())),
        },
        TypeRef::NonNull(_) => Ok(Value::String(raw.clone())),
    }
}

/// Pin a column-less conversion error on `column`.
fn in_column(column: &str, r: Result<Value, CsvError>) -> Result<Value, CsvError> {
    r.map_err(|e| {
        if e.column.is_none() && !e.is_plain() {
            CsvError {
                message: format!("\"{column}\": {}", e.message),
                column: Some(column.to_string()),
                ..e
            }
        } else {
            e
        }
    })
}

/// graphql's own verdict on a value.
fn validated(schema: &Schema, value: Value, type_name: &str) -> Result<Value, CsvError> {
    crate::gql::coerce::check_input(schema, &value, &TypeRef::named(type_name)).map_err(
        |(message, column)| {
            let mut e = CsvError::new("CSV_ROW_INVALID", message);
            e.column = column;
            e
        },
    )
}

/// A per-field operator object (`{eq, ne, in, …}`).
fn operator_object(schema: &Schema, t: &TypeRef) -> Option<String> {
    input_object_here(schema, t).filter(|n| input_field(schema, n, "eq").is_some())
}

/// A `where` type: it combines with `and` / `or`, or holds operator objects.
fn is_filter_type(schema: &Schema, name: &str) -> bool {
    input_fields(schema, name)
        .iter()
        .any(|f| f.name == "and" || f.name == "or" || operator_object(schema, &f.ty).is_some())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    Field(String),
    Index(usize),
}

/// Where one header puts its cell.
#[derive(Debug, Clone)]
struct Target {
    path: Vec<Key>,
    ty: TypeRef,
    ref_model: Option<String>,
}

/// What resolving a `….@ref` header needs to know about the models a path
/// passes through (multi-file imports only).
#[derive(Clone)]
pub struct CsvModels {
    pub def_name: String,
    pub registry: Arc<Registry>,
}

impl CsvModels {
    fn association(&self, model: &str, rel: &str) -> Option<String> {
        self.registry
            .model(model)?
            .associations
            .get(rel)
            .map(|a| a.target.clone())
    }

    fn primary_key(&self, model: &str) -> Option<String> {
        let m = self.registry.model(model)?;
        (m.primary_keys.len() == 1).then(|| m.primary_keys[0].clone())
    }

    fn foreign_target(&self, model: &str, field: &str) -> Option<String> {
        self.registry
            .model(model)?
            .fields
            .get(field)?
            .foreign_target
            .clone()
    }
}

struct Walked {
    path: Vec<Key>,
    leaf: TypeRef,
    model: Option<String>,
}

type Bad<'a> = &'a dyn Fn(String) -> CsvError;

/// Walk a header's segments down from `root`. The `input` of an update /
/// select entry and the `where` of an add / set entry may be left out, and
/// `where` may be written where the entry is a filter already.
fn walk(
    schema: &Schema,
    root: &str,
    segments: &[Segment],
    bad: Bad,
    unknown: &dyn Fn(&str) -> String,
    models: Option<&CsvModels>,
) -> Result<Walked, CsvError> {
    let mut path = Vec::new();
    let mut ty = root.to_string();
    let mut model = models.map(|m| m.def_name.clone());
    let last = segments.len() - 1;
    for (i, segment) in segments.iter().enumerate() {
        let is_last = i == last;
        if input_field(schema, &ty, &segment.name).is_none() {
            if segment.name == "where"
                && !is_last
                && segment.index.is_none()
                && is_filter_type(schema, &ty)
            {
                continue;
            }
            let via = ["input", "where"].into_iter().find(|hop| {
                input_field(schema, &ty, hop)
                    .and_then(|f| input_object(schema, &f.ty))
                    .is_some_and(|t| input_field(schema, &t, &segment.name).is_some())
            });
            let Some(via) = via else {
                return Err(bad(if i == 0 {
                    unknown(&segment.name)
                } else {
                    format!("reaches \"{}\", which {ty} does not have", segment.name)
                }));
            };
            path.push(Key::Field(via.into()));
            ty = input_field(schema, &ty, via)
                .and_then(|f| input_object(schema, &f.ty))
                .unwrap_or_default();
        }
        if let (Some(m), Some(models)) = (&model, models) {
            if !is_filter_type(schema, &ty) {
                if let Some(target) = models.association(m, &segment.name) {
                    model = Some(target);
                }
            }
        }
        path.push(Key::Field(segment.name.clone()));
        let mut field_type = input_field(schema, &ty, &segment.name)
            .map(|f| f.ty.clone())
            .unwrap_or_else(|| TypeRef::named("String"));
        match nullable(&field_type).clone() {
            TypeRef::List(item) => {
                let item_object = input_object_here(schema, &item).is_some();
                if item_object && (!is_last || segment.index.is_some()) {
                    path.push(Key::Index(segment.index.unwrap_or(0)));
                    field_type = (*item).clone();
                } else if segment.index.is_some() {
                    return Err(bad(format!(
                        "indexes \"{}\", which is a list of values, not of entries",
                        segment.name
                    )));
                }
            }
            _ if segment.index.is_some() => {
                return Err(bad(format!(
                    "indexes \"{}\", which is not a list",
                    segment.name
                )));
            }
            _ => {}
        }
        if is_last {
            return Ok(Walked {
                path,
                leaf: field_type,
                model,
            });
        }
        let Some(next) = input_object_here(schema, &field_type) else {
            return Err(bad(format!(
                "goes past \"{}\", which holds a value",
                segment.name
            )));
        };
        ty = next;
    }
    unreachable!("a header has at least one segment")
}

/// Where a `….@ref` header points: the labelled rows' ids at the place the
/// path before `@ref` names.
fn ref_target(
    schema: &Schema,
    walked: Walked,
    bad: Bad,
    models: &CsvModels,
) -> Result<Target, CsvError> {
    let mut path = walked.path.clone();
    let leaf = nullable(&walked.leaf).clone();
    if let TypeRef::Named(n) = &leaf {
        if matches!(schema.types.get(n.as_str()), Some(TypeDef::Scalar { .. })) {
            let target = match (&walked.model, path.last()) {
                (Some(m), Some(Key::Field(f))) => models.foreign_target(m, f),
                _ => None,
            };
            if n != "ID" || target.is_none() {
                return Err(bad(
                    "points labelled rows at a field that is not a foreign key".into(),
                ));
            }
            return Ok(Target {
                path,
                ty: walked.leaf,
                ref_model: target,
            });
        }
    }
    let mut entry = leaf;
    if let TypeRef::List(inner) = entry.clone() {
        path.push(Key::Index(0));
        entry = nullable(&inner).clone();
    }
    let object = |t: &TypeRef| input_object_here(schema, t);
    if let Some(e) = object(&entry).filter(|e| !is_filter_type(schema, e)) {
        let verb = ["add", "set"]
            .into_iter()
            .find(|v| input_field(schema, &e, v).is_some());
        if let Some(verb) = verb {
            path.push(Key::Field(verb.into()));
            entry = nullable(
                &input_field(schema, &e, verb)
                    .map(|f| f.ty.clone())
                    .unwrap_or_else(|| TypeRef::named("String")),
            )
            .clone();
            if let TypeRef::List(inner) = entry.clone() {
                path.push(Key::Index(0));
                entry = nullable(&inner).clone();
            }
        }
    }
    if let Some(e) = object(&entry).filter(|e| !is_filter_type(schema, e)) {
        if let Some(w) = input_field(schema, &e, "where") {
            path.push(Key::Field("where".into()));
            entry = nullable(&w.ty).clone();
        }
    }
    let Some(filter) = object(&entry).filter(|e| is_filter_type(schema, e)) else {
        return Err(bad(
            "points labelled rows at something that neither is an id nor selects rows".into(),
        ));
    };
    let pk = walked.model.as_deref().and_then(|m| models.primary_key(m));
    let operators = pk
        .as_deref()
        .and_then(|pk| input_field(schema, &filter, pk))
        .and_then(|f| operator_object(schema, &f.ty));
    let (Some(pk), Some(operators)) = (pk, operators) else {
        return Err(bad(format!(
            "cannot point at {}'s rows: it has no single primary key a filter can name",
            walked.model.as_deref().unwrap_or("that model")
        )));
    };
    let op = if input_field(schema, &operators, "in").is_some() {
        "in"
    } else {
        "eq"
    };
    let ty = input_field(schema, &operators, op)
        .map(|f| f.ty.clone())
        .unwrap_or_else(|| TypeRef::named("String"));
    path.push(Key::Field(pk));
    path.push(Key::Field(op.into()));
    Ok(Target {
        path,
        ty,
        ref_model: walked.model,
    })
}

/// Resolve a header against the type its row's argument has.
fn resolve_target(
    schema: &Schema,
    root: &str,
    header: &str,
    unknown: &dyn Fn(&str) -> String,
    models: Option<&CsvModels>,
) -> Result<Target, CsvError> {
    let parsed = parse_header(header)?;
    let bad =
        |why: String| CsvError::new("CSV_HEADER", format!("\"{header}\" {why}")).column(header);
    let segments = &parsed.segments;
    if segments.last().is_some_and(|s| s.name == CSV_REF) {
        let Some(models) = models else {
            return Err(bad(
                "names labelled rows, which only a multi-file import has".into(),
            ));
        };
        if parsed.op.is_some() || segments.len() < 2 {
            return Err(bad(
                "is not a reference: write <field>.@ref or <relationship>[.<verb>].@ref".into(),
            ));
        }
        let walked = walk(
            schema,
            root,
            &segments[..segments.len() - 1],
            &bad,
            unknown,
            Some(models),
        )?;
        return ref_target(schema, walked, &bad, models);
    }
    let walked = walk(schema, root, segments, &bad, unknown, models)?;
    let operators = operator_object(schema, &walked.leaf);
    let mut path = walked.path;
    if let Some(op) = parsed.op {
        let Some(operator) = operators
            .as_deref()
            .and_then(|o| input_field(schema, o, &op))
        else {
            return Err(bad(match &operators {
                Some(o) => format!("names \"{op}\", which is not an operator {o} offers"),
                None => "names an operator on something that is not a filter field".into(),
            }));
        };
        let ty = operator.ty.clone();
        path.push(Key::Field(op));
        return Ok(Target {
            path,
            ty,
            ref_model: None,
        });
    }
    if let Some(o) = operators {
        let ty = input_field(schema, &o, "eq")
            .map(|f| f.ty.clone())
            .unwrap_or_else(|| TypeRef::named("String"));
        path.push(Key::Field("eq".into()));
        return Ok(Target {
            path,
            ty,
            ref_model: None,
        });
    }
    Ok(Target {
        path,
        ty: walked.leaf,
        ref_model: None,
    })
}

/// Two headers that write the same place, or one inside the other's value.
fn assert_distinct(targets: &[(String, Target)]) -> Result<(), CsvError> {
    let key = |p: &[Key]| -> String {
        p.iter()
            .map(|k| match k {
                Key::Field(f) => f.clone(),
                Key::Index(i) => i.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\u{0}")
    };
    let mut seen: Vec<(&str, String)> = Vec::new();
    for (header, t) in targets {
        let k = key(&t.path);
        if let Some((clash, _)) = seen.iter().find(|(_, s)| {
            *s == k || s.starts_with(&format!("{k}\u{0}")) || k.starts_with(&format!("{s}\u{0}"))
        }) {
            return Err(CsvError::new(
                "CSV_HEADER",
                format!("\"{header}\" and \"{clash}\" write the same value"),
            )
            .column(header));
        }
        seen.push((header, k));
    }
    Ok(())
}

/// A value being built: objects keep insertion order, lists are filled by
/// index (a map, so a huge index costs one entry).
enum Node {
    Obj(Vec<(String, Node)>),
    Slots(BTreeMap<usize, Node>),
    Leaf(Value),
}

fn place(tree: &mut Node, path: &[Key], value: Value) {
    let Some((key, rest)) = path.split_first() else {
        *tree = Node::Leaf(value);
        return;
    };
    let fresh = || match rest.first() {
        Some(Key::Index(_)) => Node::Slots(BTreeMap::new()),
        _ => Node::Obj(Vec::new()),
    };
    let child = match (tree, key) {
        (Node::Obj(entries), Key::Field(f)) => {
            let i = match entries.iter().position(|(k, _)| k == f) {
                Some(i) => i,
                None => {
                    entries.push((f.clone(), fresh()));
                    entries.len() - 1
                }
            };
            &mut entries[i].1
        }
        (Node::Slots(slots), Key::Index(i)) => slots.entry(*i).or_insert_with(fresh),
        _ => return,
    };
    if rest.is_empty() {
        *child = Node::Leaf(value);
    } else {
        place(child, rest, value);
    }
}

fn compact(node: Node) -> Value {
    match node {
        Node::Obj(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(k, v)| (k, compact(v)))
                .collect::<Map<String, Value>>(),
        ),
        Node::Slots(slots) => Value::Array(slots.into_values().map(compact).collect()),
        Node::Leaf(v) => v,
    }
}

fn build_argument(
    schema: &Schema,
    cells: &CsvCells,
    type_name: &str,
    targets: &[(String, Target)],
) -> Result<Value, CsvError> {
    let mut tree = Node::Obj(Vec::new());
    for (column, raw) in cells {
        let Some((_, target)) = targets.iter().find(|(c, _)| c == column) else {
            continue;
        };
        let raw = raw.clone().map(Value::String).unwrap_or(Value::Null);
        let value = in_column(column, cell_value(schema, &raw, &target.ty))?;
        place(&mut tree, &target.path, value);
    }
    validated(schema, compact(tree), type_name)
}

/// A top-level `where.name` key column is a path into the where type itself.
fn key_header(column: &str) -> &str {
    if is_where_header(column) {
        &column[CSV_WHERE.len() + 1..]
    } else {
        column
    }
}

/// The surface half of one upload: header checks and row conversion against
/// a model field's own argument types.
pub struct Converter {
    schema: Arc<Schema>,
    op: CsvOperation,
    types: Types,
    models: Option<CsvModels>,
    input_targets: Vec<(String, Target)>,
    key_targets: Vec<(String, Target)>,
}

impl CsvRows for Converter {
    fn check_columns(&mut self, columns: &Columns) -> Result<(), CsvError> {
        let schema = self.schema.clone();
        let op = self.op.name();
        for column in &columns.input {
            let Some(input) = &self.types.input else {
                return Err(CsvError::new(
                    "CSV_HEADER",
                    format!("\"{column}\" is not a field this {op} can write"),
                )
                .column(column.as_str()));
            };
            let unknown = |_: &str| format!("is not a field this {op} can write");
            let t = resolve_target(&schema, input, column, &unknown, self.models.as_ref())?;
            self.input_targets.push((column.clone(), t));
        }
        for column in &columns.keys {
            let Some(where_) = &self.types.where_ else {
                return Err(CsvError::new(
                    "CSV_HEADER",
                    format!("\"{column}\" is not a field rows can be matched on"),
                )
                .column(column.as_str()));
            };
            let unknown = |_: &str| "is not a field rows can be matched on".to_string();
            let t = resolve_target(&schema, where_, key_header(column), &unknown, None)?;
            self.key_targets.push((column.clone(), t));
        }
        assert_distinct(&self.input_targets)?;
        assert_distinct(&self.key_targets)
    }

    fn to_args(&self, input: &CsvCells, keys: &CsvCells) -> Result<RowArgs, CsvError> {
        Ok(RowArgs {
            input: match &self.types.input {
                Some(t) => Some(build_argument(&self.schema, input, t, &self.input_targets)?),
                None => None,
            },
            where_: match &self.types.where_ {
                Some(t) => Some(build_argument(&self.schema, keys, t, &self.key_targets)?),
                None => None,
            },
        })
    }

    fn ref_target(&self, column: &str) -> Option<String> {
        self.input_targets
            .iter()
            .find(|(c, _)| c == column)
            .and_then(|(_, t)| t.ref_model.clone())
    }
}

/// gqlize `csvRequest`: one upload on `field` (a `MutationModels` field).
pub fn request(
    schema: Arc<Schema>,
    field: &Field<Resolve>,
    op: CsvOperation,
    upload: Value,
    options: Option<&Value>,
    apply: Option<Map<String, Value>>,
    models: Option<CsvModels>,
) -> CsvRequest<'static> {
    let types = csv_types(&schema, field, op);
    let keys = options
        .and_then(|o| o.get("keys"))
        .and_then(|k| k.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|k| k.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .filter(|k| !k.is_empty());
    let delimiter = options
        .and_then(|o| o.get("delimiter"))
        .and_then(|d| d.as_str())
        .map(str::to_string);
    CsvRequest {
        upload,
        keys,
        delimiter,
        apply,
        rows: Box::new(Converter {
            schema,
            op,
            types,
            models,
            input_targets: Vec::new(),
            key_targets: Vec::new(),
        }),
    }
}

/// gqlize `csvGraphQLError`: `code`, `row`, `column`, `file` and the failed
/// write's own code ride in `extensions`.
pub fn graphql_error(e: CsvError) -> Error {
    if e.is_plain() {
        return Error::new(e.message);
    }
    let mut ext = Map::new();
    ext.insert("code".into(), Value::from(e.code));
    if let Some(r) = e.row {
        ext.insert("row".into(), Value::from(r));
    }
    if let Some(c) = e.column {
        ext.insert("column".into(), Value::from(c));
    }
    if let Some(f) = e.file {
        ext.insert("file".into(), Value::from(f));
    }
    if let Some(c) = e.cause_code {
        ext.insert("causeCode".into(), Value::from(c));
    }
    Error {
        message: e.message,
        extensions: Some(ext),
    }
}
