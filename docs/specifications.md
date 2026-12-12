# gqlize-rs specification

This document describes how gqlize-rs **behaves today**: what it generates,
how it executes a request, its public API, and the rules that keep it
wire-identical to gqlize. The overview is in the [README](../README.md), the
phase plan and known deviations in [ROADMAP.md](../ROADMAP.md), how goldens are
made in [conformance/README.md](../conformance/README.md), and the benchmark in
[bench/README.md](../bench/README.md). gqlize's own behaviour, extracted from
its source with file:line references, is in [`gqlize-spec/`](gqlize-spec/README.md):
[reads](gqlize-spec/reads.md), [filters](gqlize-spec/filters.md) and
[mutations](gqlize-spec/mutations.md). This document refers to those rather
than repeating them. If this document and the code disagree, the goldens
under `tests/conformance/golden` decide, then the tests.

- **Reference implementation:** [Azerothian/gqlize](https://github.com/Azerothian/gqlize)
  at commit `1da6332` (the pin in `conformance/regen.sh`), which artifacts
  record as gqlize `6.0.0` (`snapshot::GQLIZE_VERSION`), on graphql-js
  `17.0.2` (`snapshot::GRAPHQL_VERSION`), Sequelize 6.37.8 and graphql-relay
  0.10.2.
- **Model layer:** [ormize-rs](https://github.com/Azerothian/ormize-rs),
  pinned by `rev` (`67b0755`) in `Cargo.toml` and re-exported as
  `gqlize::ormize`.
- **Scope:** the GraphQL projection only: schema generation, SDL, a port of
  graphql-js's lexer, parser, validation, coercion, executor and
  introspection, global ids, cursors, connections, the CSV surface, schema
  artifacts and the CLI. No HTTP and no sandwich: serving lives in
  parton-rs's `parton-gqlize`.
- **Toolchain:** Rust 2021, stable 1.85 or later. tokio 1.x (`sync`, `time`,
  `rt`), SeaORM 2.0 (no default backend features; SQLite comes through
  ormize's defaults). `clippy::await_holding_lock` is denied.

## Contents

1. [Core concepts](#1-core-concepts)
2. [Crate layout and features](#2-crate-layout-and-features)
3. [Models: the ormize boundary](#3-models-the-ormize-boundary)
4. [Schema generation](#4-schema-generation)
5. [The GraphQL front end](#5-the-graphql-front-end)
6. [Execution](#6-execution)
7. [The engine: reads](#7-the-engine-reads)
8. [Global ids and cursors](#8-global-ids-and-cursors)
9. [Mutations](#9-mutations)
10. [CSV](#10-csv)
11. [Permissions, scopes, filters, RLS and the read cache](#11-permissions-scopes-filters-rls-and-the-read-cache)
12. [Schema artifacts](#12-schema-artifacts)
13. [The command line](#13-the-command-line)
14. [Errors](#14-errors)
15. [Invariants](#15-invariants)
16. [Known gaps and deviations](#16-known-gaps-and-deviations)
17. [Conformance and tests](#17-conformance-and-tests)

---

## 1. Core concepts

| Term | gqlize (TS) | gqlize-rs |
| --- | --- | --- |
| **Definition** | A gqlize model definition (JSON-ish object with JS functions) | `ormize::Definition`: read from JSON (fixtures) or derived from a SeaORM entity with `ormize::describe::<Entity>("Name")`. |
| **Registry** | ormize's model registry | `ormize::Registry`, built by `Models::new().model(..).registry()`. Holds models, associations, hooks, methods, the read cache and plugins. |
| **Schema** | `createSchema(...)` → `GraphQLSchema` | `gqlize::Schema` = `ir::SchemaIr<schema::Resolve>`: the schema as data, each field tagged with what resolves it. |
| **Executor** | graphql-js `graphql()` / `subscribe` / `experimentalExecuteIncrementally` | `exec::Executor`: a `Schema` plus an `Arc<Engine>`. |
| **Engine** | gqlize's resolvers over ormize's engine | `engine::Engine`: connections, paging, `node`, mutations and CSV over ormize's `Reader` and `Writer`. |
| **Request scope** | the GraphQL context, scopes, transaction | `ormize::scope::ScopeCx`, made per request by `Engine::scope_cx`. |
| **Golden** | — | `tests/conformance/golden/<name>.json`: the SDL, every response and the schema artifact the real gqlize produced for a fixture. |

The contract is *gqlize on the wire*: the same SDL byte for byte, the same
response bodies (messages, locations, paths, `extensions`, key order,
`errors` before `data`), and the same schema artifacts, for every fixture.

---

## 2. Crate layout and features

| Module | Contents |
| --- | --- |
| `schema` | `build`, `try_build`, `validate_schema`, `visible_models`, `SchemaOptions`, `Runtime`, `Resolve`, `ExtendField` / `ExtendCall`, `SubscriptionField`, `json_object_type`, `gqlize_scalar` |
| `ir` | `TypeRef`, `TypeDef`, `Field`, `InputValue`, `EnumValue`, `DirectiveDef`, `SchemaIr` (`runtime`, `sdl`, `sorted`, `type_order`, `ordered_types`) |
| `gql` | graphql-js port: `lexer`, `parser`, `validate`, `coerce`, `scalars`, `introspection`, `meta` (+ `meta.json`), `fragment_args`; `GqlError`, `PathSeg`, `location`, `print_value` |
| `exec` | `Executor`, `Request`, `Response`, `IncrementalResult`, `DocumentCache`, `Obj`, `Resolved` |
| `engine` | `Engine`, `RowObj`, `Preload`, `Edge`, `ConnPage`, `IncludeDesc`, `Sel`, `Error`, `gql_error`, `orm_error`, `clamp_page_size` |
| `codec` | `IdCodec`, `CursorCodec` and gqlize's codecs; relay helpers |
| `ids` | `GlobalIds`: global-id decoding as ormize's `KeyTranslator` |
| `values` | wire serialisation of column values (`serialize`, JS number rules, `iso_date`) |
| `csv` | the GraphQL half of CSV uploads (`request`, `Converter`, `CsvModels`, `graphql_error`) |
| `snapshot` | schema artifacts, fingerprints, `load_schema`, `check` |
| `cli` | the `gqlize` command line as a library (`main`, `run`, `CliConfig`, `Profile`) |

Crate root re-exports: `ormize`, `Definition`, `DefinitionError`, `Models`,
`Registry`, and from `schema`: `build`, `try_build`, `validate_schema`,
`ExtendCall`, `ExtendField`, `Schema`, `SchemaOptions`.

Cargo features (none on by default):

| Feature | Effect |
| --- | --- |
| `postgres` | `ormize/postgres` (SeaORM Postgres backend) |
| `mysql` | `ormize/mysql` |
| `diesel` | `ormize/diesel` plus the `diesel` and `diesel-async` crates: `Engine::with_pool` over ormize's Diesel adapter (diesel-async on a deadpool pool) |
| `diesel-postgres-pooling` | `diesel`, `postgres` and `ormize/diesel-postgres-pooling`: Diesel on Postgres behind a transaction-mode pooler |
| `chrono` | `ormize/chrono`: chrono values and SeaORM entities with chrono fields (dates are `time` values without it) |

Dev-dependencies enable ormize's `postgres` and `mysql`, so the test suite
always compiles all three backends.

---

## 3. Models: the ormize boundary

Everything GraphQL-free lives in ormize: definitions and their parsing, the
registry, associations (including Sequelize's default foreign keys),
filters and their SQL, reads (`Reader`), the mutation engine (`Writer`),
hooks, permissions (`Permission`, `Gates`, `RoleBased`), scopes, RLS policy
compilation and runtime (`ormize::rls`), CSV reading and planning
(`ormize::csv`), the read cache (`ormize::cache`), database adapters
(`ormize::adapter`: SeaORM, Diesel, read replicas) and plugins
(`ormize::plugin::MutationPlugin`). gqlize-rs never builds SQL itself.

Two ways to describe models, which must print the same SDL:

- **Rust-first:** SeaORM entities via `ormize::describe::<E>("Name")`
  (relationships from SeaORM relations, comments, ignored fields, renames,
  paranoid, timestamps). Models built from entities need SeaORM's adapter
  (`Engine::new`).
- **gqlize-style definitions:** `Definition` from JSON with Rust closures for
  JS functions (the conformance fixtures; `tests/conformance/entities`).

Instance-wide options set on `Models` (in ormize): `writable_foreign_keys`,
`global_hook` (runs after a model's own hooks, handed the model name), the
read cache, and the mutation plugin.

---

## 4. Schema generation

### 4.1 Entry points

```rust
pub fn build(registry: &Registry, options: &SchemaOptions) -> Schema;
pub fn try_build(registry: &Registry, options: &SchemaOptions) -> Result<Schema, String>;
pub fn validate_schema(schema: &Schema) -> Vec<String>;
pub fn visible_models(registry: &Registry, gates: Gates<'_>) -> HashSet<String>;
```

- `build` is gqlize's `createSchemaObjects` / `createSchema`: same type
  names, field and argument order, descriptions and deprecations. It never
  fails. Every schema it returns carries the run-time part of its options
  (`SchemaIr::runtime`, §4.2), as do `try_build`, `sorted()` and
  `materialize_schema` / `load_schema` (from the options they are given).
- `try_build` is `createSchema` with `assertSchemaValid`: it runs
  `validate_schema` unless `options.skip_validation`, and on errors returns
  `gqlize: the generated schema is not a valid GraphQL schema:\n  - <error>…\n<advice>`.
- `validate_schema` is the subset of graphql-js `validateSchema` this crate's
  schemas can violate, with graphql-js's messages: missing or non-object
  query root, non-object mutation root, invalid or `__`-prefixed names,
  object / interface / input / enum types with no members, unknown types,
  output types in input positions and vice versa, and OneOf input fields that
  are non-null or have defaults.

### 4.2 `SchemaOptions`

`#[derive(Clone, Default)]`. gqlize's `createSchema` options, the supported
subset:

| Field | gqlize option | Meaning |
| --- | --- | --- |
| `permission: Option<Arc<dyn Permission>>` | `options.permission` | Build-time gates (which elements exist) and, at run time, the scope (§11). |
| `extend_query`, `extend_mutation: IndexMap<String, ExtendField>` | `options.extend` | Extra `RootQuery` / `Mutation` fields, after the generated ones, kept only where the extension gates allow. |
| `extend_subscription: IndexMap<String, SubscriptionField>` | `options.root.subscription` | The `Subscription` root's fields (empty: no subscription root). |
| `types: Vec<TypeDef<Resolve>>` | `options.root.types` | Extra named types, held as orphans whether or not a field reaches them. |
| `root_query`, `root_mutation: Option<TypeDef<Resolve>>` | `options.root.query` / `.mutation` | Replace the generated root (the caller's wins, `Object.assign`). |
| `description: Option<String>` | `options.root.description` | The schema description. |
| `directives: Vec<DirectiveDef>` | `options.root.directives` | Directive definitions beside the specified ones: printed, introspected, validated, never executed (as graphql-js). `DirectiveDef::defer()` / `stream()` enable incremental delivery (§6.9). |
| `id: Option<Arc<dyn IdCodec>>` | `options.id` | Global id codec (default relay). |
| `cursor: Option<Arc<dyn CursorCodec>>` | `options.cursor` | Cursor codec (default relay). |
| `csv: Option<CsvLimits>` | `options.csv` | CSV export and uploads on, under these limits (§10). |
| `skip_validation: bool` | `options.validate: false` | Skip `try_build`'s and `materialize_schema`'s validation. |

`schema::Runtime { permission, id, cursor, csv }` (`Runtime::of(&options)`)
is the run-time part of `SchemaOptions`. A built schema holds it in
`SchemaIr::runtime`, and `Executor::new` runs its engine under it (§6.1), so
an engine cannot serve a schema under options other than the schema's own.

`ExtendField::new(ty_sdl, resolve)` with `.arg(name, ty_sdl)`,
`.description(..)` and `.with_type(TypeDef)` (types its signature names,
added where traversal reaches them). The resolver is
`Fn(ExtendCall) -> Future<Output = Result<Value, String>>`; `Err` is a field
error. `ExtendCall { args, context, conn: Option<DatabaseConnection>, pool,
registry }`. `SubscriptionField::new(ty_sdl, subscribe)` takes a
`subscribe` returning `Result<EventStream, String>` where `EventStream` is a
boxed `Stream<Item = Result<Value, String>>`. `json_object_type(name,
&[(field, ty_sdl)])` builds an object type whose fields read the plain JSON a
resolver returns (`Resolve::JsonField`). Extend and subscribe functions
compare by `Arc` identity.

### 4.3 What is generated

Order of construction (`Builder::build`): the `Node` interface; one object
type per visible model in registry order; `QueryModels` and `RootQuery`;
mutation inputs, `MutationModels`, `csvImport`, mutation class methods,
mutation extensions and `Mutation`; orphans and `Subscription`; graphql-js's
meta schema (`gql::meta::install`); custom directives; replaced roots.

| Element | Name / shape |
| --- | --- |
| Query root | `RootQuery { node(id: ID!, deleted: GQLTDeletedFilter): Node, models: QueryModels, classMethods: QueryClassMethods, <extend…> }` |
| `node` | Present only when the id codec `carries_type()` (otherwise left out with a `tracing::warn!`). `deleted` only when some soft-deleting model allows querying deleted rows. |
| `models` | Present when at least one model passes the `query` gate. One field per model, its root connection. |
| Model type | `<Model>` object: columns (PK/FK as `ID` global ids, others mapped per §4.5), then `override` fields with a declared type, then relationships, then exposed instance methods. Implements `Node` when it has an `id` field. Nullability from `allowNull`. |
| Single relationship | belongsTo / hasOne: `rel(required: Boolean, deleted: …): <Target>` |
| Connection | `<Prefix><Target><Suffix>List { pageInfo: PageInfo!, total: Int, edges: [<…>Edge!]! }`; edge `{ node: <Target>, cursor: String! }`; shared `PageInfo`. Root lists: name = model name. Nested: suffix `<AssocType><Rel>` (e.g. `TaskHasManyTasks`); a through-mode belongsToMany prefixes the source name and adds the edge's `through` field and `throughWhere` / `throughOrderBy` arguments. |
| Connection args | `after, first, before, last, required, orderBy: [<Model>OrderBy], where: GQLTQuery<Model>Where, include: [GQLT<Model>IncludeObject], deleted` (each only when it applies). |
| Filters | `GQLTQuery<Model>Where` with one `GQLTQuery<Model>Where<field>` operator object per exposed field, `or`, `and`, then `whereOperators` fields ([filters.md](gqlize-spec/filters.md)). |
| Mutation root | `Mutation { models: MutationModels, csvImport(…), classMethods: MutationClassMethods, <extend…> }`, omitted when empty. |
| Model mutation field | `MutationModels.<Model>(create: [<M>RequiredInput], update: [<M>UpdateInput], select: [<M>SelectInput], delete: [GQLTQuery<M>Where], restore: [GQLTQuery<M>Where], createCsv / updateCsv / deleteCsv: GQLTUpload, csv: GQLTCsvOptions, apply: GQLT<M>InstanceMutations): [<Model>]`. Each argument only when its gate allows and its input exists; `select` rides with `update`; `restore` only on soft-deleting models; a CSV upload only beside the JSON list it stands for; `apply` only beside `create` or `update`. No argument left: no field. |
| Inputs | `<M>RequiredInput` / `<M>OptionalInput` / `<M>UpdateInput` / `<M>SelectInput`, relationship inputs (`<M><Rel>Update`, `<M><Rel>Select`, `<M><Rel>AddThrough`, `<M><Rel>ThroughInput`, …), per [mutations.md](gqlize-spec/mutations.md) §B. Cycles settle: a model being decided counts as having no input. |
| Class methods | `QueryClassMethods` / `MutationClassMethods` with a `<Model><Target>ClassMethods` object per model. |
| CSV | `<Model>List.csv(columns, delimiter, header): String!`; `GQLTCsvOptions`; `csvImport(files: [CsvImportFile…]): GQLTCsvImportResult` with `CsvImportModel`, `GQLTCsvImportOperation`, `GQLTCsvImportFileResult` (§10). |
| Enums | `<Model><Field>Enum`, members through graphql-types `sanitizeEnumValue` (internal value kept when the name changed); `GQLTDeletedFilter { INCLUDE, EXCLUDE, ONLY }`. |

### 4.4 Visibility

`visible_models` is gqlize `computeVisibleModels`: start from models the
`model` gate allows; repeatedly drop any model with no visible basic field
(not ignored, not overridden, field gate open) and no visible relationship
to a model still visible, until a fixpoint. The result stands in for the
`model` gate everywhere after (`foldVisibleModels`), in the builder and in
the engine (`Engine::with_permission` recomputes it).

### 4.5 Column types and gqlize scalars

| DataType | GraphQL |
| --- | --- |
| `BOOLEAN` | `Boolean` |
| `FLOAT`, `REAL`, `DOUBLE` | `Float` |
| `INTEGER`, `TINYINT`, `SMALLINT`, `MEDIUMINT` | `Int` |
| `CHAR`, `STRING`, `TEXT`, `CITEXT`, `UUID*`, `DATEONLY`, `TIME`, `BIGINT`, `DECIMAL`, `MACADDR`, `CIDR`, `INET` | `String` |
| `DATE`, `NOW` | `GQLTDate` |
| `JSON`, `JSONB`, `GEOMETRY` | `GQLTJson` |
| `BLOB` | `GQLTUpload` |
| `ENUM` | `<Model><Field>Enum` |
| anything else | `String`, with a `tracing::warn!` |

**PostGIS geometry** (`["GEOMETRY", "POINT", 3857]`, or a SeaORM column of
`ColumnType::Custom("geometry(Point, 3857)")`; ormize §6.1). The field is
`GQLTJson` in output and input types alike, carrying GeoJSON with its `crs`:
`{"type":"Point","coordinates":[x,y],"crs":{"type":"name","properties":{"name":"EPSG:3857"}}}`.
ormize writes it with `ST_SetSRID(ST_GeomFromGeoJSON(..), <srid>)` and reads
it with `ST_AsGeoJSON`, on Postgres only (other backends refuse it:
`Registry::check_backend`, `try_create_table`, and the reads and writes
themselves). A geometry field's `GQLTQuery<Model>Where<field>` keeps the
usual operator list and adds `withinDistance: GQLTJson`
(`{geometry, distance}`: PostGIS `ST_DWithin`, the distance in the column's
SRID units), as does an exposed method's `where` borrowing the column.
ormize answers only null checks (`eq: null`, `ne: null`, `is` / `not`) and
`withinDistance` on it; any other operator, and ordering by it (the
`<field>ASC` / `<field>DESC` values stay in `<Model>OrderBy`), is a field
error naming the column. The database needs `CREATE EXTENSION postgis`,
from the app's own migration.

gqlize's own scalars (`gqlize_scalar`): `GQLTBigInt`, `IP`, `GQLTJson`,
`GQLTDate`, `GQLTUpload`, each with gqlize's description. A declared type
(override, exposed method, extension) naming one adds it to the schema.
`GQLTBigInt` and `IP` validate their input and output as graphql-types does
(`gql::scalars`, with its messages).

### 4.6 Printing and sorting (`ir`)

- `SchemaIr::sdl()` is graphql-js `printSchema`: a `schema { … }` block only
  when the roots are not `Query` / `Mutation` / `Subscription` or a
  description is set (so gqlize's `RootQuery` always prints one); custom
  directives (not the specified `include`, `skip`, `deprecated`,
  `specifiedBy`, `oneOf`); then named types in graphql-js's collection order,
  built-in scalars and introspection types left out. Block strings and
  string escapes print as graphql-js prints them.
- `type_order()` is the `GraphQLSchema` constructor's collection: orphans
  (each moved to the end and walked), then query, mutation, subscription
  roots, then directive argument types; depth first, interfaces, then each
  field's type before its arguments.
- `sorted()` is `lexicographicSortSchema`: types, fields, arguments, input
  fields, enum values and interfaces in graphql-js's `naturalCompare` order.

---

## 5. The GraphQL front end

`src/gql` ports the parts of graphql-js 17.0.2 that decide what goes on the
wire. async-graphql is not used.

### 5.1 Lexer and parser

`gql::lexer` and `gql::parser` port `language/lexer.ts` and `parser.ts` for
executable documents, with graphql-js's exact `Syntax Error: …` descriptions
(e.g. `Expected Name, found <EOF>.`, `Unexpected single quote character ('),
did you mean to use a double quote (")?`). Every node keeps its source
offset. `GqlError` locations are `(line, column)`, 1-based, columns in UTF-16
code units, `\r\n` counted once (`gql::location`). `parse_with(source,
ParseOptions { fragment_arguments })` accepts fragment variable definitions
and spread arguments only when enabled; otherwise such a document is a syntax
error, as on gqlize's server.

### 5.2 Validation

`gql::validate::validate(schema, doc, source)` runs graphql-js's
`specifiedRules` in parallel over one traversal with `TypeInfo`, so errors
come in graphql-js's order with its messages and locations. The rules, in
order: ExecutableDefinitions, KnownOperationTypes, UniqueOperationNames,
LoneAnonymousOperation, SingleFieldSubscriptions, KnownTypeNames,
FragmentsOnCompositeTypes, VariablesAreInputTypes, ScalarLeafs,
FieldsOnCorrectType, UniqueFragmentNames, KnownFragmentNames,
NoUnusedFragments, PossibleFragmentSpreads, NoFragmentCycles,
UniqueVariableNames, NoUndefinedVariables, NoUnusedVariables,
KnownDirectives, UniqueDirectivesPerLocation,
DeferStreamDirectiveOnRootField, DeferStreamDirectiveOnValidOperations,
DeferStreamDirectiveLabel, StreamDirectiveOnListField, KnownArgumentNames,
UniqueArgumentNames, ValuesOfCorrectType, ProvidedRequiredArguments,
VariablesInAllowedPosition, OverlappingFieldsCanBeMerged (fragment arguments
included), UniqueInputFieldNames, MaxIntrospectionDepth.

- After 100 errors validation stops and appends `Too many validation errors,
  error limit reached. Validation aborted.`
- The last definition of a fragment name wins.
- `with_hidden_suggestions(true, ..)` drops `Did you mean …?` hints
  (graphql-js `hideSuggestions`). Suggestions use graphql-js's
  `suggestionList` (lexical distance), `naturalCompare` and `orList`.

### 5.3 Coercion

`gql::coerce` ports `getVariableValues`, `getArgumentValues`,
`coerceInputLiteral` and the messages of `validateInputValue` /
`validateInputLiteral`, plus built-in scalar and enum input and output
coercion (`leaf_output`: e.g. `Int cannot represent non-integer value: …`).
Coerced values are JSON; `None` plays `undefined`. Input object keys come out
in schema order; a scalar for a list type becomes a one-element list; OneOf
input objects (`@oneOf`) are enforced. `check_input` coerces a JSON value
against an input type outside a request (used by CSV, §10).

### 5.4 Introspection

`gql::meta` installs graphql-js's meta schema (introspection types, built-in
scalars, specified directives, `__schema` / `__type` / `__typename`) from
`meta.json`, which graphql-js 17.0.2 itself produced
(`conformance/dump-meta.js`). `gql::introspection` ports
`type/introspection.js` over the IR; `type_map` (the `__schema.types` order)
is computed once per `Executor`.

---

## 6. Execution

### 6.1 API

```rust
impl Executor {
    pub fn new(schema: Schema, engine: Arc<Engine>) -> Self;          // document cache of 1000;
                                                                      // engine under schema.runtime
    pub fn with_hide_suggestions(self, hide: bool) -> Self;
    pub fn with_fragment_arguments(self, on: bool) -> Self;
    pub fn with_document_cache(self, capacity: usize) -> Self;        // 0 = off
    pub async fn execute(&self, req: Request) -> Response;
    pub async fn execute_incrementally(&self, req: Request) -> IncrementalResult;
    pub async fn subscribe(&self, req: Request)
        -> Result<Pin<Box<dyn Stream<Item = Response> + Send>>, Response>;
    pub fn has_incremental_directives(&self) -> bool;
}
pub struct Request {
    pub query: String, pub operation_name: Option<String>,
    pub variables: Map<String, Value>, pub context: Value,
    pub without_filters: Vec<String>, pub root_value: Option<Value>,
    pub hide_suggestions: Option<bool>, pub fragment_arguments: Option<bool>,
    pub direct: Option<bool>,
}
pub struct Response { pub errors: Vec<GqlError>, pub data: Option<Value> }
pub enum IncrementalResult { Single(Response), Incremental { initial: Value, subsequent: Vec<Value> } }
```

`Request` has builder methods for each field (`Request::new(query)
.variables(..).context(..)…`). `context` is gqlize's GraphQL context (e.g.
`{"user": {...}}`), read by `permission.scope`, RLS and hooks.
`without_filters` lifts named global filters for this request (ormize
`withoutFilters`; server side only). Per-request `hide_suggestions` /
`fragment_arguments` override the executor's. `direct` overrides
`Engine::direct` for this request (§9.2): only a trusted caller sets it,
never from anything a client sends.

`Executor::new` applies the schema's `runtime` (permission, codecs, CSV
limits) to the engine (`Engine::with_runtime`), replacing whatever it was
given; the rest of the engine (connection, replicas, `rls`,
`on_scope_miss`, `direct`) is kept. An `Arc<Engine>` shared elsewhere is
copied (`Engine: Clone`), so `Executor::engine` is the engine actually
serving.

`Response::to_json` / `into_json` put `errors` (when non-empty) before
`data`; `data` is absent when execution never started. `GqlError::to_json`
writes `message`, `locations`, `path`, and `extensions` only when non-empty.

### 6.2 Pipeline

1. **Prepare**: parse and validate (from the document cache when on). A
   syntax error or any validation error ends the request: `{errors}`, no
   `data`.
2. **Operation selection** (`validateExecutionArgs`): `Must provide
   operation name if query contains multiple operations.`, `Unknown
   operation named "<n>".`, `Must provide an operation.` End the request
   without `data`.
3. **Variable coercion**: errors end the request without `data`.
4. **Fragment arguments** (when on): `fragment_args::expand` rewrites each
   spread of a fragment declaring variables into an inline fragment with the
   variables substituted (argument, else default; an unprovided variable
   drops the argument, nulls a list item, drops an object field), then step 2
   and 3 run again on the expanded document.
5. **RLS transaction** (§11.4), when active.
6. **Execute** the root selection set. A missing root gives `Schema is not
   configured to execute <op> operation.` with `data: null`.
7. **Commit** the RLS transaction (a commit error is appended to `errors`),
   then invalidate the read-cache tags its writes recorded. A mutation that
   recorded errors first checks the transaction is still usable; if a
   database error aborted it, it is rolled back and `the request's
   transaction was rolled back: <error>` is appended (§11.4).

`execute` on a schema declaring `@defer` or `@stream` returns graphql-js's
`The provided schema unexpectedly contains experimental directives (@defer
or @stream). …` error; such schemas run through `execute_incrementally`.

### 6.3 Field resolution

The executor ports `collectFields` (fragments, `@skip` / `@include`, merging
by response key) and resolves each field by its `Resolve` tag:

| `Resolve` | Resolution |
| --- | --- |
| `Container` | An empty object (`RootQuery.models`, `Mutation.models`, `classMethods`). |
| `Node` | `Engine::node` (§7.6). |
| `Connection { name, model, parent }` | `Engine::root_list` (`parent: None`) or `Engine::many`, with a look-ahead (`Sel`) 5 levels deep; then `Engine::after_page`. |
| `ConnectionPart(p)` | `pageInfo`, `total`, `edges`, `node`, `cursor`, `hasNextPage`, `hasPreviousPage`, `startCursor`, `endCursor` off the page. |
| `GlobalId { field, type_name }` | `Engine::global_id`: the key through the id codec; null or `""` → null. |
| `Column { field }` | `Engine::output_value` (§7.8). |
| `Single { model, relationship }` | `Engine::single`, look-ahead 2 levels. |
| `MutationModel { model }` | `Engine::mutate`, then the CSV uploads (§9, §10). |
| `ClassMethod` / `InstanceMethod` | `Engine::call_method`; missing implementation: `gqlize: method "<M>.<m>" is exposed but has no implementation`. |
| `OverrideOutput` | `Engine::override_output`. |
| `Extend(f)` | the extension's resolver with an `ExtendCall`. |
| `ConnectionCsv`, `CsvImport` | §10. |
| `JsonField`, `Subscription(_)` | the value under the field's name in a plain JSON object (a subscription event, an extension result). |
| `Introspection`, `Interface` | introspection resolvers; `Node.id` is never resolved itself. |

`__typename` resolves to the parent type's name everywhere; `__schema` /
`__type` on the query root. Method, extension and override results become
values of the field's type: objects of a model type become rows.

### 6.4 Null propagation and errors

- A resolver error becomes a field error with the field's locations and
  path (and the resolver's `extensions`).
- Argument coercion errors are field errors.
- An error on a non-null field nulls the nearest nullable ancestor
  (`Cannot return null for non-nullable field <Type>.<field>.`); an error
  below an already-nulled position is dropped.
- Leaf output coercion errors are field errors; a list resolver returning a
  non-list gives `Expected Iterable, but did not find one for field
  "<Type>.<field>".`
- Errors are recorded in execution order.

### 6.5 Ordering and concurrency

- **Fields of one object run one after another, in document order**, at
  every depth and for every operation type. For mutations this is gqlize's
  graphql-js patch (serial mutation selection sets at every depth, so
  `models { A(..) B(..) }` finishes A and its subtree before B starts, and B
  still runs if A failed). For queries it fixes the error order.
- **Items of a list of objects complete concurrently** (`join_all`), as
  graphql-js's promises do, so sibling relationship reads can batch into one
  query (§7.5). Under incremental delivery items complete one at a time.
- The executor holds `std::sync::Mutex`es (errors, memo tables, document
  cache) only for synchronous sections, never across `.await`.
- In a mutation under RLS, method calls (each a savepoint, §7.7) run one at a
  time behind a per-request `tokio::sync::Mutex`, since savepoints on one
  transaction cannot interleave.

### 6.6 Document cache

On by default with capacity 1000 (graphql-yoga's parser and validation
caches). Keys are the source text; requests with `hide_suggestions` or
`fragment_arguments` get keys of their own (the options change the parse and
the messages). When full, the cache is cleared and starts over. Syntax and
validation errors are cached too.

### 6.7 graphql-js 17 extras

- **OneOf input objects**: `TypeDef::Input { one_of: true }` prints
  `@oneOf`, is validated (§4.1) and coerced.
- **Fragment arguments** (`experimentalFragmentArguments`): off by default.
- **`hideSuggestions`**: off by default.

### 6.8 Subscriptions

`subscribe` is graphql-js `subscribe`:

1. Prepare and select the operation as in §6.2 (errors returned as
   `Err(Response)`).
2. A query or mutation yields a stream of its one `execute` response.
3. No subscription root: `Schema is not configured to execute subscription
   operation.`
4. The operation's single root field (SingleFieldSubscriptionsRule enforces
   one) is coerced and its `subscribe` called with an `ExtendCall`. Errors:
   `The subscription selects no field.`, `The subscription field "<f>" is
   not defined.`, `Subscription field must return Async Iterable.` (a
   non-subscription field), or the `subscribe` function's own `Err`.
5. Each event `Ok(v)` re-executes the request with `root_value = v`; the
   field's value is the event's property of the field's name. An event
   `Err(m)` yields a response with that error and no `data`.

### 6.9 Incremental delivery (`@defer` / `@stream`)

Enabled by adding `DirectiveDef::defer()` / `stream()` to
`SchemaOptions::directives`. `execute_incrementally` is graphql-js
`experimentalExecuteIncrementally`: `Single(response)` when nothing was
deferred or streamed, otherwise the initial result (`data`, `errors`,
`pending`, `hasNext`) and each subsequent payload (`incremental`,
`completed`). It ports defer usages, delivery groups, execution groups,
`@stream` with `initialCount`, the filtered defer-usage sets, cancellation
of work under a nulled position, and graphql-js's `WorkQueue` /
`IncrementalPublisher` batching. Each unit runs when it is found; the
publisher then replays graphql-js's queue: work that waited on nothing goes
out together, work that waited on a query one unit per payload (with the
units started alongside it that share its batched loads, traced through
`ScopeCx::trace`). See §16 for the timing caveat.

---

## 7. The engine: reads

### 7.1 Construction

```rust
impl Engine {
    pub fn new(registry: Arc<Registry>, conn: DatabaseConnection) -> Self; // SeaORM adapter
    pub fn with_pool(registry: Arc<Registry>, pool: ormize::adapter::Pool) -> Self; // any adapter
    pub fn with_read_replicas(self, replicas: Vec<ormize::adapter::Pool>) -> Self;
    pub fn with_options(self, options: &SchemaOptions) -> Self;   // = with_runtime(&Runtime::of(options))
    pub fn with_runtime(self, runtime: &Runtime) -> Self;        // permission, codecs, csv
    pub fn with_permission(self, p: Option<Arc<dyn Permission>>) -> Self;
    pub fn with_direct(self, direct: bool) -> Self;
    pub fn scope_cx(&self, context: Value) -> ScopeCx;
    pub fn rls_active(&self) -> bool;
}
```

`Engine` is `Clone`. Public fields: `registry`, `conn:
Option<DatabaseConnection>` (set by `new`), `pool`, `permission`,
`on_scope_miss: ScopeMiss` (gqlize `onScopeMiss`), `rls: Option<RlsConfig>`,
`id_codec`, `cursor_codec`, `csv`, `direct`. Defaults: relay codecs, no
permission, no RLS, CSV off, `direct: false`.

- `with_read_replicas` wraps the pool in ormize's `ReadReplicas`: reads
  outside a transaction go to the replicas round robin, everything else to
  the primary (Sequelize's `replication`). An empty list changes nothing.
- `with_runtime` / `with_options` set the permission (recomputing the
  visible models), the codecs (unset: relay) and the CSV limits. An
  executor does this itself from its schema (§6.1); call them only to use
  an engine without one.
- `with_direct(true)` makes the engine write directly to models a mutation
  plugin claims (§9.2); for the plugin's own, trusted executor only.

### 7.2 The request scope

`scope_cx(context)` builds the `ScopeCx` for one request: the permission,
the context, `on_miss`, `filters` (whether any model declares global
filters), empty batches / bypass / after-commit list, no transaction, and
`direct` from `Engine::direct` (**`false` by default**: requests served by
the engine hand writes to models a registered `MutationPlugin` claims over to
that plugin, §9.2). The executor then sets `direct` from `Request::direct`
when given, `bypass` from `Request::without_filters`, the RLS transaction
and identity, `read_wrap` (queries under RLS), and `trace` (incremental
delivery).

### 7.3 Connections and paging

The rules are gqlize's, specified in [reads.md](gqlize-spec/reads.md) §1–2;
the engine implements them as follows.

- `clamp_page_size(v)`: an integer or integer string `> 0` → `min(n, 1000)`;
  anything else → 100.
- Cursors are decoded with the cursor codec. Undecodable: `Invalid cursor`.
  Only the cursor in `after || before` is checked for its connection name:
  `Cursor does not belong to the <name> connection`.
- Paging: `limit = clamp(first ?? last)`; `after` → `offset = index + 1`;
  else `before` → `offset = max(0, index - limit)`, `limit = min(limit,
  index)`; `last` without a cursor counts first and takes the end.
- Edge `i` has cursor index `i + pageOffset`; `hasPreviousPage =
  firstIndex > 0`, `hasNextPage = lastIndex < total - 1`; an empty page has
  both false and null cursors.
- `orderBy` values are `<field>ASC|DESC`, then the primary key as tie-breaker
  (ormize `expand_order`).
- Selecting neither `edges` nor `csv` is count-only: no rows fetched.

### 7.4 Root lists

`Engine::root_list(sc, name, model, args, field)`:

1. Decode `where` global ids (§8.2); read the model's scope: denied → an
   empty page with `total: 0`; scoped → merged as `{and: [where, scope]}`.
2. Plan `include` and `required` (`plan_root`, [reads.md](gqlize-spec/reads.md)
   §4): include entries merge per relationship (`required = a || b`,
   `separate = a || b`, wheres AND-ed); an include to a target denied by its
   scope drops unless it was required (then it matches nothing); an explicit
   include is required unless `required: false` or the relation is also
   selected with `edges`; every required relation is filtered through its
   target's read scope.
3. `total`: backends with an inline window count (SQLite, Postgres) count
   with the fetch; an empty page counts separately only when it has an
   offset (otherwise 0). MySQL always runs a separate COUNT over the whole
   include tree, counting join rows as Sequelize does.
4. `definition.before` (`Events.QUERY`) sees `{where, limit, offset}` and
   reshapes the fetch (not the count); the scope is re-asserted after it.
   Then each selected exposed instance method's `input` reshapes the query
   (and the count's `where`). Then Sequelize's `beforeFind` runs once.
5. Fetch the page (`limit: 0` fetches nothing).
6. When no scope is active, the relations gqlize's eager find JOINs below
   the rows are loaded in one Sequelize-shaped query (`Reader::list_eager`),
   whose row order orders each JOINed collection (`Preload`). Under an active
   scope the JOIN is skipped and relations resolve per parent or batched
   (§7.5).
7. Rows are narrowed to Sequelize's `selectedAttributes` (primary keys,
   selected columns, keys selected relations resolve through, sort columns,
   exposed methods' `fields`; `"*"` or a `csv` selection widens to every
   column). Relations named in selected methods' `include` are loaded onto
   the row.

### 7.5 Nested relationships

`Engine::many` (hasMany / belongsToMany connections) and `Engine::single`
(belongsTo / hasOne) follow [reads.md](gqlize-spec/reads.md) §1 "Nested
hasMany" and §3:

- Below a root-list row (`RowObj::eager`): count-only when no `edges` and
  not required; `separate` (unrequired and paginated other than `last`
  alone, or `include.separate`) runs its own query with limit
  `clamp(first ?? last)` or 100; otherwise the rows come from the root's
  `Preload` in JOIN order, or from a joined query (no `beforeFind`; `afterFind`
  fired by hand), sliced in memory for `first` / `last`. `total` is the
  loaded count unless `first` or `last` is set, then a filtered COUNT.
- Elsewhere (`node`, mutation results, deeper lists): per parent, `WHERE fk
  = parent ORDER BY <orderBy>, pk`, offset and limit, `total` the parent's
  filtered count; nested lists load every column.
- belongsTo loads, and joined hasMany loads, are **batched per request**
  when the target's reads are batchable (no find hooks, not belongsToMany):
  sibling parents' loads with the same shape run as one query
  (`ScopeCx::batches`, gqlize's per-request DataLoader).
- A through-mode belongsToMany connection carries each link's join row on
  `Edge::through`.

### 7.6 `node`

`Engine::node(id, deleted, field, sc)` never errors on a bad id: it returns
null when the id does not decode, names an empty or unknown type, the model
is not visible or fails the `query` gate, the scope denies it, or no row
matches. `deleted` applies only where the `queryDeleted` gate allows. With a
scope or a `before` hook it reads through the list path (`{pk: {eq: key}}`,
limit 1, scope merged, `before` QUERY); otherwise by primary key. The row
then passes `after` (`Events.OUTPUT`).

### 7.7 Hooks, methods and overrides

- `after_page` runs `definition.after` (`Events.OUTPUT`) on every edge's row,
  and the join model's `after` on each `through` row; an object result
  replaces the row.
- `call_method` runs a class method (no row) or instance method with an
  `ormize::model::MethodCall` (args, context, row, `conn`, registry). `conn`
  is the request's RLS transaction when there is one (so the method reads
  and writes as the request's role, as gqlize hands a method
  `context.transaction`), else the engine's pool. In a mutation under RLS
  the executor runs each method call in a savepoint of that transaction
  (one at a time), released when it succeeds and rolled back when it fails,
  as gqlize runs it in a transaction of its own.
- `override_output` runs `override.<field>.output(row, args, context)`.
- Find / count hooks, model hooks, global hooks and `apply` transforms run
  inside ormize.

### 7.8 Output values (`values`)

`values::serialize(data_type, v)` reproduces what gqlize's scalars make of
what Sequelize read, following JavaScript's number and string rules:

| Type | Output |
| --- | --- |
| `DECIMAL`, `BIGINT` | numbers become `String(n)` (`10.50` → `"10.5"`); strings pass |
| `FLOAT`, `REAL`, `DOUBLE` | JSON numbers as `JSON.stringify` writes them; numeric strings parsed |
| `BOOLEAN` | `1`/`0` → `true`/`false` |
| `DATE` | stored text → `toISOString()` (`YYYY-MM-DDTHH:MM:SS.mmmZ`) |
| `JSON`, `JSONB`, `GEOMETRY` | numbers normalised as `JSON.stringify` prints them |
| string types | numbers become `String(n)` |

Null stays null. `iso_date` reads the date and time, cuts fractional seconds
to milliseconds and applies a stored UTC offset (`+HH:MM`, `+HHMM`, `+HH`,
`Z`; none means UTC, which is what Sequelize stores as `+00:00`), so a value
another client stored in local time comes out as the same instant;
text that does not read as a date and time passes through unchanged.
Per-dialect DECIMAL / BIGINT / REAL values are pinned by the `type_values`
fixture.

---

## 8. Global ids and cursors

### 8.1 Codecs (`codec`)

```rust
pub trait IdCodec: Send + Sync {
    fn carries_type(&self) -> bool { true }
    fn encode(&self, type_name: &str, id: &str) -> Result<String, String>;
    fn decode(&self, value: &str, expected: Option<&str>) -> Option<(String, String)>;
}
pub trait CursorCodec: Send + Sync {
    fn encode(&self, connection: &str, index: i64) -> String;
    fn decode(&self, value: &str) -> Option<(String, i64)>;
}
```

| Codec | gqlize | Format |
| --- | --- | --- |
| `RelayIdCodec` (default) | `relayIdCodec()` | base64 `Type:id`; an empty type or id does not decode |
| `PrefixIdCodec { prefixes, pad }` | `prefixIdCodec` | `<prefix><id>` zero-padded to `pad`; decode by the longest matching prefix, stripping padding from digit ids; a type with no prefix fails to encode |
| `RawIdCodec` | `rawIdCodec()` | the key itself; `carries_type() == false`, so `node` is omitted and decode takes the expected type |
| `RelayCursorCodec` (default) | `relayCursorCodec()` | base64 JSON `["Connection", index]`; lenient decode (padding optional, index integer or `parseInt`-able string, negatives allowed, extra elements ignored) |
| `PlainCursorCodec` | `plainCursorCodec()` | `Connection:index` |
| `SignedCursorCodec { secret, length }` | `signedCursorCodec` | `Connection:index.<hmac>`, HMAC-SHA256 hex truncated to `length` (default 16), compared in constant time; `new("")` is refused |
| `FallbackCursorCodec { next, previous }` | `fallbackCursorCodec` | mints with `next`, reads with any |

Helpers: `to_global_id`, `from_global_id`, `encode_cursor`,
`encode_cursor_i`, `decode_cursor`, `decode_cursor_any`.

### 8.2 Decoding in filters and inputs (`ids::GlobalIds`)

`GlobalIds { registry, report_as, codec }` is ormize's `KeyTranslator`:

- **Global keys** are primary and foreign key fields; the expected type is
  the FK target, else the model.
- `where_` decodes every string leaf under a global key, at any depth and
  under `and` / `or`; numbers and null pass.
- `input` decodes top-level global-key strings and numbers.
- `normalize` turns decoded keys back into integers for integer columns.
- A value the codec does not recognise passes through raw (it matches
  nothing). A recognised id of another type fails with `gqlize: "<Owner>.<field>"
  expects a "<Expected>" id, but the id given is a "<Received>" id` and
  `extensions {code: "GLOBAL_ID_TYPE_MISMATCH", field, expected, received}`.
  `<Owner>` is `report_as` when set (the mutation's root model, as gqlize
  reports it), else the model whose filter is decoded.

The precise rules are in [filters.md](gqlize-spec/filters.md) §3 and
[mutations.md](gqlize-spec/mutations.md) §B4.

---

## 9. Mutations

### 9.1 The model mutation field

`Engine::mutate(model, args, selection, sc)` builds `ormize::write::MutationArgs`
from `create`, `update`, `delete`, `restore`, `select` (a non-list value is
a one-element list) and `apply`, and runs `Writer::mutate` with `GlobalIds`
reporting as the field's model. The resolver then runs any `createCsv`,
`updateCsv`, `deleteCsv` upload in that order (§10.2). The field returns
every row in that order, flat.

The mutation engine's behaviour (fixed processing order whatever the
argument order, one transaction per argument entry, input processing,
nested relationship verbs, `after` per returned row, timestamps, errors) is
ormize's port of gqlize's and is specified in
[mutations.md](gqlize-spec/mutations.md). gqlize-rs adds only the serial
execution of mutation selection sets (§6.5). A failing entry fails the field
(`data.models.<Model>: null`) with earlier entries left committed; sibling
fields still run. Under RLS each entry is a savepoint of the request's
transaction, so the same holds there. Since ormize `4e76d85` a row the
database refuses to update, delete or restore (0 rows affected: an RLS
policy, a trigger) is left out of the result like a row outside the scope,
and a create under a role rule whose leaf is `any` with forced values
writes those values.

### 9.2 The mutation plugin

A registry may carry an `ormize::plugin::MutationPlugin` that claims models
and takes over their writes (for example to run them as durable workflows).
By default (`ScopeCx::direct = false`, from `Engine::direct` and
`Request::direct`, both off), every write the executor makes to a claimed
model goes to the plugin:

- `Writer::mutate` hands the whole `MutationCall { model, args, context }`
  to `plugin.mutate` and returns its rows; the read cache is invalidated for
  the model either way. `args.apply` (`MutationArgs::apply`) is the only
  carrier of the `apply` transforms.
- A CSV upload to a claimed model goes to `plugin.csv` with a `CsvCall {
  model, op, rows, apply, context }`, which refuses by default (`CSV uploads
  to <M> are not supported: its writes run elsewhere`); a plugin that runs it
  passes `apply` back to `Writer::write_csv`.
- A `csvImport` touching a claimed model is refused (`a CSV import into <M>
  is not supported: its writes run elsewhere`).

The plugin's own executor must write with `direct: true` so it does not hand
the write off again. gqlize-rs offers two opt-in switches for that trusted
caller (a system or worker process), both off by default:

- `Engine::with_direct(true)` (the `Engine::direct` field): every request
  the engine serves writes directly;
- `Request::direct(true)` (`Request::direct: Option<bool>`): this request
  writes directly; `Some(false)` hands off even on a direct engine.

A direct request runs the same model field as any other (scopes, hooks,
`apply`, CSV), writing to the database. Never derive either from client
input: a direct request bypasses whatever the plugin enforces.

---

## 10. CSV

CSV is on when `SchemaOptions::csv` (and so `Engine::csv`, which the
executor takes from the schema) is `Some(CsvLimits)`; a model's own `csv`
definition opts out (`false`) or overrides the limits (`Engine::csv_limits` → ormize
`resolve_limits`). `CsvLimits` defaults: 1000 rows, 5 MiB, 10 files per
import.

### 10.1 Export

`<Model>List.csv(columns, delimiter, header): String!` on root lists where
the `queryCsv` gate allows. The page (selecting `csv` counts as selecting
rows and widens the read to every column) is written as CSV: columns are the
node type's leaf fields without arguments that are not exposed methods
(default: all the caller may read), cells are each field's serialised value,
ids are global ids, `\N` is NULL. The output can be uploaded back through
`updateCsv`.

### 10.2 Uploads on the model field

`createCsv`, `updateCsv`, `deleteCsv` (`GQLTUpload`) with `csv:
GQLTCsvOptions { keys, delimiter }`. `csv::request` builds an ormize
`CsvRequest` whose `Converter` checks headers and converts rows against the
**same input types the field takes on the JSON path**: each header is a path
into that argument (reaching relationship verbs and filter operators; `where.…`
key columns), each cell is converted to its field's type and then put
through graphql's own input coercion, so a CSV can send nothing a JSON
argument could not. Columns sharing a prefix build one nested object; two
headers writing the same place are refused. ormize reads the file (csv-parse
semantics, line numbers, limits) and writes each upload all-or-nothing in one
transaction (`Engine::csv_upload`). `apply` applies to CSV rows too: the
upload's `CsvRequest::apply`, handed to ormize's `Writer::write_csv` (and to
a plugin in `CsvCall::apply`).

### 10.3 `csvImport`

`Mutation.csvImport(files: [CsvImportFile])` applies several files as one
unit over the models whose field takes `createCsv` or `updateCsv`. Each file
names `model`, `operation` (`create` / `update`), `file`, optional `name`
(default `<model>.<operation>`, then `#2`, `#3` for repeats), `keys`,
`delimiter` and `apply` (coerced against the model's `apply` type). Rows may
label themselves and reference labelled rows of other files through
`….@ref` headers. The result is `GQLTCsvImportResult { files: [{name, model,
operation, count, ids}], refs }`, ids as global ids, `refs` in JS object key
order (integer-like keys first). `count` and `ids` come from the rows each
file's model `after` returned (ormize `write_import`); a row `after` turns
into a non-object is left out. A model without a single primary key fails
with `CSV_UNSUPPORTED`.

### 10.4 CSV errors

`csv::graphql_error` (gqlize `csvGraphQLError`) puts `code`, `row`, `column`,
`file` and the failed write's `causeCode` in `extensions`; a plain error
(e.g. a refused plugin upload) carries only its message. Codes: `CSV_HEADER`,
`CSV_ROW_INVALID`, `CSV_ROW_NO_MATCH`, `CSV_ROW_FAILED`, `CSV_UNSUPPORTED`,
`CSV_TOO_LARGE`, `CSV_TOO_MANY_ROWS`, `CSV_TOO_MANY_FILES`, `CSV_PARSE`,
`CSV_QUOTE_NOT_CLOSED`, `CSV_INVALID_CLOSING_QUOTE`,
`CSV_RECORD_INCONSISTENT_FIELDS_LENGTH`; export errors carry `code` and
`column`. Every code is pinned by the `csv_upload` fixture.

---

## 11. Permissions, scopes, filters, RLS and the read cache

All of these are implemented in ormize; gqlize-rs applies them at the
GraphQL surface.

### 11.1 Permission gates (build time)

`SchemaOptions::permission` folds into `Gates`: `model`, `field`,
`relationship`, `query`, `query_deleted`, `query_csv`, `query_instance_method`,
`query_extension`, `mutation`, `mutation_kind(Create | Update | Delete |
Restore)`, `mutation_csv`, `mutation_extension`, relationship verbs and
input gates. A gate that closes removes the element; the visible-models
fixpoint (§4.4) follows. `ormize::permission::RoleBased` is gqlize's
`createRoleBasedPermissions`. A schema is built per permission: one
`Schema` / `Executor` per role or profile.

### 11.2 Row scopes (run time)

`permission.scope` decides per request and operation which rows a caller
reaches. Reads: denied → empty page (root), null (`node`), matching nothing
(required includes); scoped → merged into every read (root, required and
eager includes, nested, `node`). Writes are scoped at every chokepoint with
`set`, post-write re-checks and nested-verb scopes, inside ormize's `Writer`.
`Engine::on_scope_miss` (`ScopeMiss`) selects gqlize's `onScopeMiss` for a
write the scope denies outright: `Silent` (the default; reported as a write
that matched no row) or `Throw` (`Not permitted: '<op>' on '<M>' is out of
scope for this principal.`). Scope values are compared before id decoding
(`scope_forged`).

### 11.3 Global filters

Model `options.filters` apply to every read; `Request::without_filters`
lifts them by name for one request.

### 11.4 Typed filter values

A where input's values arrive as GraphQL `String`s (dates, times, UUIDs) or
`GQLTJson`. ormize binds each compared value as its column's own type (the
entity's column type when the model comes from a SeaORM entity: a
`DateTimeWithTimeZone` field compares as a `timestamptz` instant), so
`Booking(where: {startsAt: {lt: "2024-03-02T00:00:00Z"}})` works on Postgres
for every comparison operator, `in` / `notIn` and `between` / `notBetween`;
a value that does not parse is left for the database to refuse (ormize-rs
specification §7.1).

### 11.4 Postgres row-level security

`Engine::rls_active()` is true when `Engine::rls` is set and the backend is
Postgres: an explicitly configured `RlsConfig` is the switch, whatever the
models declare. Then the **whole request runs in one transaction** opened by
`RlsConfig::begin` with the request's role and settings (derived from the
context). Every read and write of the request runs on it, and so do exposed
methods (§7.7); extension resolvers get the engine's pool and run outside
it. For queries, `read_wrap` lets the read cache serve reads keyed by the
RLS identity. Model `options.rls` declarations are the source of the
policies, compiled and installed with the `rls:sql` DDL (§13); a model
without one has no policies but is still read and written as the
request's role, which therefore needs privileges on its table. A `begin`
failure returns `{errors: [message], data: null}`.

Commit or roll back: gqlize opens a transaction per resolver call on an RLS
model and rolls back only the call that threw; gqlize-rs keeps that unit of
failure inside its one transaction with savepoints:

- each mutation entry, each CSV upload and a `csvImport` (ormize's writer)
  and each method call in a mutation (§7.7) is a savepoint, rolled back when
  it fails; so a failed field leaves none of its own writes, and what its
  siblings and earlier entries wrote stays, as in gqlize;
- the transaction is then committed whatever field errors occurred (a query's
  holds only reads, so committing it is harmless);
- if a database error outside those savepoints (a read below a mutation's
  result, say) aborted the transaction, Postgres would turn the COMMIT into a
  silent ROLLBACK. A mutation that recorded errors therefore checks the
  transaction first, and if it is aborted rolls it back and appends `the
  request's transaction was rolled back: <error>`, so writes reported in
  `data` are never silently lost. gqlize would have kept the earlier
  entries (each its own transaction); gqlize-rs reports their loss instead.

### 11.5 The read cache

When the registry has a cache (ormize `options.cache`: `MemoryCacheStore`
LRU, TTL, per-model `cache: false | {ttl}`, `max_entry_size`, `exclude`,
`vary`, `dedupe`), finds and counts are served from it until a write through
the model layer invalidates the models it reaches. The engine computes
`vary` from the request context per reader. Writes inside an RLS
transaction record their tags in `after_commit`; they are invalidated again
after the commit.

---

## 12. Schema artifacts

`snapshot` writes and reads artifacts in **gqlize's own format**: one
`gqlize build` wrote loads here, and one written here loads in gqlize.

| Item | Specification |
| --- | --- |
| `SNAPSHOT_FORMAT_VERSION = 2`, `LEDGER_FORMAT_VERSION = 2`, `FINGERPRINT_FORMAT_VERSION = 1`, `GQLIZE_VERSION = "6.0.0"`, `GRAPHQL_VERSION = "17.0.2"`, `ADAPTER_NAME = "SequelizeAdapter"` | Recorded in artifacts and fingerprints. |
| `fingerprint(registry, options, profiles) -> Fingerprint` | gqlize `fingerprintDefinitions`, hash for hash (SHA-256 of `stable_stringify`): versions, `adapters`, `models` (`model_projection`: fields, associations, overrides, exposes, CSV), the opaque `permission_profile` / `id_profile` / `cursor_profile`, and `options_shape` (subscriptions, custom id, id carries type, custom cursor). |
| `compare_fingerprints(a, b) -> Vec<String>` | The keys that differ; `["fingerprint"]` when either is missing. `describe_drift` adds artifact / live values for readable keys. |
| `snapshot_schema(schema, registry, fp) -> SchemaSnapshot` | gqlize `snapshotSchema`: the types the query and mutation roots reach (without `Node` and `extend` fields), each field's resolver as a binding by kind, enum internal values, scalar registry keys and the build ledger (including the extend field names it expects). |
| `materialize_schema(snapshot, registry, options) -> Result<Schema, String>` | gqlize `materializeSchema`: refuses a format other than 2 and an artifact whose ledger names `extend` fields the options lack (unless a replaced root carries them); rebuilds `Node`, `extend` fields and `options.root` from the options; then validates (`gqlize: the materialized schema is not a valid GraphQL schema: …`) unless `skip_validation`. |
| `build_artifact(registry, options, out, opts) -> Result<BuildArtifactResult, String>` | gqlize `buildArtifact`: builds with `try_build`, so an invalid schema fails (`gqlize: the generated schema is not a valid GraphQL schema: …`, nothing written) unless `skip_validation`, as gqlize's `createSchema` does; snapshots with a fingerprint, writes compact or pretty JSON, gzips when `out` ends in `.gz`, writes atomically (sibling temp file + rename, creating directories), optionally an SDL sidecar. Reports bytes, gzip, type count and field count (fields, else enum values). |
| `read_snapshot(path)` | Gunzips by magic bytes (so a renamed artifact still loads), then parses JSON. |
| `load_schema(path, registry, options, LoadOptions)` | gqlize `loadSchema`: unless `skip_staleness_check`, compares fingerprints; on drift `OnMismatch::Throw` (default) errors `gqlize: the schema artifact is stale — <drift> differ from the live definitions; rebuild it`, `Rebuild` warns and builds live, `Warn` warns and loads. Then `materialize_schema`. |
| `check(path, registry, options, profiles, strict) -> CheckReport { drift, sdl_differs }` | gqlize `check`: the fingerprint compare; with `strict`, the materialized artifact's sorted SDL compared with a live build's (catching permission drift, which a fingerprint cannot hash). |

---

## 13. The command line

`cli` is gqlize's CLI as a library: an app compiles its models in and calls
`gqlize::cli::main(CliConfig::new(registry).profile(Profile::default()))`
from a binary of its own. Exit codes: **0** ok, **1** drift or failure,
**2** usage error.

| Command | Behaviour |
| --- | --- |
| `build` (default) | `build_artifact` per resolved profile; prints `<label><path> — N types, M fields, <size>[ (gzip)]` and the SDL sidecar line. |
| `print` | The first profile's schema as SDL: `try_build`, or `--from-artifact <path>` through `load_schema`; `--sorted` sorts first. |
| `check` | Per profile: unreadable artifact, no fingerprint, or drift → stderr and exit 1; `--no-strict` stops after the fingerprint; strict compares sorted SDL and prints the first difference. |
| `rls:sql` | Prints ormize's idempotent RLS DDL (`generate_rls_sql`; `CliConfig::manage_roles` also creates the roles). No database. |

Flags: `-c/--config`, `-o/--out`, `--sdl`, `-p/--profile`, `--all-profiles`
(mutually exclusive with `-p`), `--permission-profile`, `--pretty` /
`--no-pretty`, `--gzip` (appends `.gz` when absent), `--from-artifact`,
`--artifact`, `--sorted`, `--strict` / `--no-strict`, `-h/--help`,
`-v/--version` (prints `GQLIZE_VERSION`, `6.0.0`, as gqlize prints its
`VERSION`); `--flag=value` and a bare `--` are accepted. Unknown options
and commands are usage errors (help printed, exit 2), as are `unknown
profile`, `--all-profiles` without profiles and a missing `-c` file.

Configuration: `Profile { name, options, out, sdl, pretty,
permission_profile, id_profile, cursor_profile }` from code, overlaid by
`gqlize.config.json` (`ConfigFile` / `ProfileFile`: everything but
`options`), found via `-c`, else the nearest `gqlize.config.json` in the
working directory or a parent, or a `package.json` whose `gqlize` key points
at one. Paths resolve against the config file's directory. A named profile's
default `out` / `sdl` is the default's with the name inserted before the
extension (`schema.admin.json`); the default `out` is
`./gqlize.schema.json`; `permission_profile` defaults to the profile name.
File values win over code values; command-line values win over both (for a
single profile).

---

## 14. Errors

Errors produced by gqlize-rs itself (graphql-js's and ormize's messages
aside). "Request" errors end the request without `data`; "field" errors null
the field (§6.4).

| Message / code | Kind | When |
| --- | --- | --- |
| `Syntax Error: …` | request | lexer / parser (§5.1) |
| graphql-js validation messages; `Too many validation errors, …` | request | §5.2 |
| `Must provide operation name if query contains multiple operations.` / `Unknown operation named "<n>".` / `Must provide an operation.` | request | §6.2 |
| variable coercion messages | request | §5.3 |
| `The provided schema unexpectedly contains experimental directives …` | request | `execute` on a schema with `@defer` / `@stream` |
| `Schema is not configured to execute <op> operation.` | `data: null` (request in `subscribe`) | missing root |
| `The subscription selects no field.` / `The subscription field "<f>" is not defined.` / `Subscription field must return Async Iterable.` | `subscribe` `Err` | §6.8 |
| RLS `begin` / commit errors | `data: null` / appended | §11.4 |
| `the request's transaction was rolled back: <error>` | appended | a mutation under RLS whose transaction a database error aborted (§11.4) |
| `Cannot return null for non-nullable field <T>.<f>.` | field (propagates) | §6.4 |
| `Expected Iterable, but did not find one for field "<T>.<f>".` | field | list resolver returned a non-list |
| leaf coercion (`Int cannot represent …`, gqlize scalar messages) | field | §5.3 |
| argument coercion messages | field | §6.4 |
| `Invalid cursor` / `Cursor does not belong to the <name> connection` | field | §7.3 |
| `gqlize: "<M>.<f>" expects a "<T>" id, but the id given is a "<U>" id` + `GLOBAL_ID_TYPE_MISMATCH` | field | §8.2 |
| `gqlize: method "<M>.<m>" is exposed but has no implementation` | field | §6.3 |
| `gqlize: no override output resolver for "<M>.<f>"` | field | override without an output closure |
| `unknown model <name>` / `expected a row` | field | internal inconsistency (schema and engine registries differ) |
| `<Model> has no single primary key to label its rows by` (`CSV_UNSUPPORTED`) | field | `csvImport` |
| `CSV_*` codes | field | §10.4 |
| `Not permitted: …` | field | denied writes with `ScopeMiss::Throw`, post-write scope checks |
| ormize errors (`orm_error`: message + non-empty `extensions`) | field | writes, hooks, database |
| `gqlize: the generated / materialized schema is not a valid GraphQL schema: …` | `Err(String)` | `try_build`, `materialize_schema` |
| `gqlize: prefixIdCodec has no prefix for type "<T>". …` | `Err` from `encode` (id becomes null) | §8.1 |
| `gqlize: signedCursorCodec requires a secret — …` | `Err` | `SignedCursorCodec::new("")` |
| artifact errors (`stale`, format, missing extend fields, I/O, gzip, JSON) | `Err(String)` | §12 |

`engine::Error { message, extensions }` is a resolver error; the executor
adds locations and the path. `gql_error(message, &[(key, value)])` builds
one with extensions.

---

## 15. Invariants

- The printed SDL of every fixture equals gqlize's, byte for byte, and every
  fixture's schema passes `validate_schema`.
- Every fixture's artifact equals gqlize's, byte for byte, and gqlize's
  artifact materializes to the same SDL.
- Every case's response equals gqlize's (dates masked; list order compared
  unordered only where a fixture says so for a dialect).
- `errors` precede `data`; `data` is absent exactly when execution never
  started.
- Fields of an object execute serially in document order; nothing in a
  mutation operation runs concurrently with an earlier sibling.
- `node(id:)` never errors because of the id or the caller's rights.
- An unrecognised global id never errors; a recognised one of the wrong type
  always does, before any query for that field.
- An engine-served request never writes directly to a model a mutation
  plugin claims unless `Engine::direct` or `Request::direct` asks it to
  (both off by default).
- An executor serves its schema under the schema's own run-time options
  (`SchemaIr::runtime`).
- A request under RLS performs all its database work (methods included,
  extensions excepted) in one transaction carrying its role and settings; a
  failed write unit in a mutation leaves none of its writes; writes reported
  in `data` are committed or the response says they were rolled back.
- No `std::sync::Mutex` guard is held across `.await` (lint-enforced).
- No HTTP, no sandwich dependency, no SQL built outside ormize.

---

## 16. Known gaps and deviations

From ROADMAP.md and the code:

- **MySQL JOIN order**: gqlize's eager-loaded children come in the order
  MySQL's plan returns JOIN rows, which InnoDB's statistics change between
  runs, so gqlize itself is not deterministic. gqlize-rs sends the same SQL;
  those cases compare unordered on MySQL (`"compareOn": {"mysql":
  "unordered"}`).
- **Incremental delivery timing**: units run when found and graphql-js's work
  queue is replayed over them; the `defer_stream` goldens match, but
  graphql-js's order for truly concurrent database-bound work can differ
  from run to run. `defer_stream` runs on SQLite only.
- **MySQL deviations of gqlize itself** are documented per case
  (`"dialects": {"mysql": "…"}`) and not compared there.
- Custom directives have no execution behaviour (as in graphql-js).
- `ormize`'s `syncRowSecurity` live reconciliation is not ported; the
  `rls:sql` script covers it.
- **RLS scope** (deliberate, §11.4): gqlize wraps only calls on models whose
  `rls.enabled` is set, each in a transaction of its own; gqlize-rs runs the
  whole request in one transaction as the request's role as soon as an
  `RlsConfig` is configured, so models without policies are also read as
  that role (grant it access), and failure units are savepoints. A mutation
  whose transaction a database error aborted outside a savepoint is rolled
  back and says so, where gqlize would have kept its earlier entries.
  Extension resolvers run outside the transaction (they get the pool), and
  gqlize's `unscoped` methods under a `bypassRole` are not ported.
- **`csvImport` results** follow ormize's `write_import`: `count` / `ids`
  are the rows `after` returned, where gqlize runs `after` and ignores its
  result. They differ only for an `after` that drops a row or changes its
  key.
- **Nested creates into a `NOT NULL` foreign key** (deliberate, ormize
  760ad2c): gqlize (Sequelize) inserts a nested hasMany / hasOne child with
  a null key and links it after, and creates a belongsTo target after its
  source, so a `NOT NULL` key fails `notNull Violation: <Child>.<fk> cannot
  be null` for every caller. ormize writes the child with its parent's key,
  and creates a belongsTo target before its source under a create (see
  `docs/gqlize-spec/mutations.md` F1). The answers differ only where gqlize
  failed; the conformance goldens are unchanged. `tests/nested_create.rs`
  covers it.
- **PostGIS geometry** (§4.5): gqlize maps Sequelize `GEOMETRY` to
  `GQLTJson` with every operator; gqlize-rs adds `withinDistance` to a
  geometry field's where input, and ormize refuses the other operators
  (bar null checks) and ordering at run time. Postgres only. No conformance
  golden covers it (the real gqlize's goldens have no geometry column);
  `tests/geometry.rs` does.
- Unsupported gqlize options are simply absent from `SchemaOptions` (it is
  "the subset supported").

Fixed in this revision (no longer gaps): the executor takes the schema's
options itself (§6.1); `build_artifact` / `gqlize build` validate (§12);
`Engine::direct` / `Request::direct` for a plugin's executor (§9.2); an
`RlsConfig` alone activates RLS (§11.4); failed write units roll back under
RLS (§11.4); `iso_date` applies UTC offsets (§7.8); `gqlize -v` prints
`GQLIZE_VERSION` (§13).

---

## 17. Conformance and tests

The truth is the golden files, made by the real gqlize at the pinned commit
(`conformance/regen.sh`, `harness.ts`; never edited by hand: add a fixture
and regenerate). Fixtures carry JS functions as `{"$fn": "..."}` and GraphQL
types as `{"$type": "Int!"}`; the matching Rust closures live in
`tests/conformance/entities`. Fixture keys (`compareOn`, `dialects`,
`hideSuggestions`, `fragmentArguments`, `incrementalDirectives`,
`incremental`, `sdlTypes`, `thrown`) are described in
[conformance/README.md](../conformance/README.md).

| Test | Covers |
| --- | --- |
| `tests/conformance/main.rs` + `runtime.rs` | For each of `paging`, `filters`, `relations`, `mutations`, `softdelete`, `errors`, `perm_reader`, `perm_writer`, `perm_hidden`, `scope_rows`, `scope_throw`, `scope_more`, `scope_forged`, `deprecations`, `global_filters`, `btm`, `methods`, `where_operators`, `hooks`, `model_hooks`, `overrides`, `method_keys`, `apply`, `csv_export`, `csv_upload`, `find_hooks`, `method_io`, `instance_options`, `type_values`, `fragment_args`: SDL (and `validate_schema`), responses on SQLite, the artifact both ways, and responses on Postgres (`GQLIZE_PG_URL`) and MySQL (`GQLIZE_MYSQL_URL`) against `golden/postgres` and `golden/mysql`. Separately: `basic` (definitions and entities), `types`, definitions-vs-entities SDL checks, `extend`, `codecs` / `codecs_raw` (prefix and raw codecs), `scalars`, `one_of` (plus schema rules), `defer_stream` (incremental, SQLite only), `instance_options` (writable foreign keys). With `GQLIZE_PG_REPLICAS`, Postgres runs read through `Engine::with_read_replicas` and assert the replicas served reads. |
| `tests/validation.rs` | `validate()` against graphql-js for the `errors` fixture; `suggestionList` and `didYouMean`; subtle rules; invalid schemas failing `try_build` and `build_artifact` |
| `tests/subscriptions.rs` | Event streams through `subscribe`, `SingleFieldSubscriptionsRule`, a replaced query root and extra types |
| `tests/snapshot.rs` | Build an artifact, load it back, detect staleness (`load_schema`, `check`) |
| `tests/executor.rs` | `Executor::new` serving the schema's options (codec, CSV) whatever the engine was given, from a build and a materialized artifact; `direct` (engine and request) against a mutation plugin |
| `tests/cli.rs` | `build` / `print` / `check` with messages and exit codes, `-v`, usage errors, the config file |
| `tests/read_cache.rs` | Cached finds and counts until a write; `vary`, hook bypass, size limit; tags following relationships |
| `tests/rls_pg.rs` | Policies from `rls` declarations (installed with `rls:sql` DDL) enforced by Postgres per request role and settings; an `RlsConfig` with no RLS model still running requests (and methods) as the role; a failed mutation method rolled back while sibling fields keep their writes; an entry the database fails rolling back alone; an aborted transaction reported (`GQLIZE_PG_URL`) |
| `tests/geometry.rs` | PostGIS columns (§4.5): the field is `GQLTJson` and its where input has `withinDistance` (no database); with `GQLIZE_PG_URL` (a server with PostGIS available; the test creates the extension in its own database), GeoJSON round-trips byte for byte through create (variables, literals, a nested create), reads, `withinDistance` and null filters, and update, and equality filters and ordering by the column fail with ormize's messages |
| `tests/nested_create.rs` | SeaORM entities with a `NOT NULL` foreign key (a location's documents): documents created under a Location create and a Location update, and a Document created with its location (belongsTo), through GraphQL; the stored rows joined on the key, on SQLite and (with `GQLIZE_PG_URL`) Postgres |
| `tests/dates.rs` | A SeaORM entity with `DateTimeWithTimeZone`, `DateTime`, `Date`, `Time`, `Uuid` and `JsonBinary` columns: created and updated through GraphQL (offsets normalised to UTC), and filtered with every comparison operator, `in` / `notIn` and `between` / `notBetween`, on SQLite and (with `GQLIZE_PG_URL`, in a non-UTC session) Postgres, where a value that is not a date is the database's error |
| unit tests | lexer / parser messages, value printing (`gql`), codecs against goldens, JS number strings and ISO dates with UTC offsets (`values`) |

The Postgres and MySQL runs create and drop a database per test and skip
without their URL. Checks before handing back (AGENTS.md): `cargo fmt --all
--check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo
test`. Performance is measured separately against gqlize by `bench/run.sh`
(`examples/bench.rs`; [bench/README.md](../bench/README.md)), with charts in
`docs/bench/`; `examples/profile_query.rs` loops one workload query for a
profiler.
