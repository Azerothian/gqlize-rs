# gqlize-rs roadmap

Goal: gqlize on the wire. A gqlize client (queries, mutations, codegen from
the SDL, schema checks, error handling) cannot tell gqlize-rs from gqlize.
Proven by differential tests against gqlize `1da6332`
(`conformance/README.md`).

## Architecture (decided with the user)

- **Rust-first models**: SeaORM entities, described for gqlize with
  `ormize::describe::<Entity>("Name")` (relationships by SeaORM
  relation, comments, ignored fields, renames, paranoid, timestamps). The
  gqlize registry is derived from the entities. gqlize-style JSON definitions
  are still read (fixtures; `Registry::new`) and must print the same SDL.
- **Queries through ormize's adapters**: every read and write is a
  sea-query statement run on an `ormize::adapter::Connection`; gqlize-rs
  runs on SeaORM's (`Engine::new` takes a `DatabaseConnection` and keeps it
  as `Engine::pool`), on SQLite, Postgres or MySQL. Extend resolvers get
  both (`ExtendCall::conn`, `ExtendCall::pool`).
- **Split like gqlize/ormize**: the GraphQL-free model layer (registry,
  filters, reads, the mutation engine, permissions, scopes, RLS, hooks) lives
  in [ormize-rs](https://github.com/Azerothian/ormize-rs) (`ormize`); gqlize-rs is only the GraphQL projection
  (schema, SDL, execution, global ids, cursors, connections).

## Phases

| Phase | Scope | Status |
| --- | --- | --- |
| 0 | Harness, fixtures, goldens; definitions; registry; schema IR; `printSchema` port | done |
| 1 | Read path: connections, `where` (every operator), `orderBy` + PK tiebreaker, paging, `total`, nested lists (eager / separate / per-parent rules), `required`, `include`, `node`, global ids | done: `basic`, `paging`, `filters`, `relations` |
| 2 | Mutations: create/update/delete/restore/select, nested verbs, argument order, per-entry transactions, serial model fields | done: `mutations` |
| 2b | Soft delete + timestamps (`deleted`, `restore`, `GQLTDeletedFilter`, non-null `deletedAt` quirk) | done: `softdelete` |
| G | graphql-js port: lexer/parser with positions, value printer, the specified validation rules with exact messages (`src/gql/validate`), variable/argument coercion (`gql/coerce.rs`), executor (null bubbling, serial mutation selection sets per gqlize's patch, `errors` before `data`; `exec.rs`), introspection from the IR. async-graphql is gone. | done: `errors` (syntax, validation, operation selection, variables, directives, fragments, introspection), `tests/validation.rs` |
| 3 | Permissions (in ormize): build-time gates and the visible-models fixpoint (`permission.rs`, `Gates`, `RoleBased` = `createRoleBasedPermissions`), row `scope` at every read and write chokepoint with `set`, post-write re-checks, nested-verb scopes, `__via` and relationship quantifiers, `onScopeMiss` (`scope.rs`, `filter.rs`); Postgres RLS: `compileRlsPolicies`, the policy compiler with hop functions, `rls:sql` DDL, per-transaction settings (`rls/`) | done: `perm_reader`, `perm_writer`, `perm_hidden`, `scope_rows`, `scope_throw`, `scope_more`; RLS goldens in ormize `tests/rls`. RLS *enforcement* (opening each transaction with the settings and role) is wired with the Postgres backend in phase 7; `syncRowSecurity`'s live reconciliation is covered by the `rls:sql` script |
| 4 | Model features: `belongsToMany` (plain join tables and through mode; `btm`), deprecations, global filters (`global_filters`), Sequelize's default foreign keys (`default_keys`), class and instance methods (`methods`), `whereOperators` (`where_operators`), `options.extend` (`extend`), `before` / `after` with `Events` (`hooks`), Sequelize-style model hooks: validate / create / update / save / destroy / restore (`model_hooks`) and find / count (`beforeFind`, `afterFind`, `beforeCount`, `afterCount`, with gqlize's JOIN-include and window-count rules; `find_hooks`), `override` (`overrides`), exposed-method `orderBy` / `where` / `fields` and gqlize's read projection (`method_keys`), exposed-method `input` / `include` (root lists only, as gqlize; `method_io`; an instance method's Rust closure plays `output`'s part), `apply` transforms (`apply`). Fixtures carry JS as `{"$fn"}` and GraphQL types as `{"$type"}`. | done |
| 5 | Wire extras: id / cursor codecs (`codec.rs`: relay, prefix, raw ids; relay, plain, signed, fallback cursors; `node` omitted without types; `codecs`, `codecs_raw`), gqlize's scalars in declared types (`GQLTBigInt`, `IP`, `GQLTJson`, `GQLTDate`, `GQLTUpload`; `scalars`); CSV (GraphQL-free half in `ormize::csv`: csv-parse's reader with its messages and line numbers, limits, header paths, row planning, `@ref` imports, one transaction per upload): connection `csv` export (`csv_export`), `createCsv` / `updateCsv` / `deleteCsv` and `csvImport` (`csv_upload`, every `CSV_*` code), multipart over HTTP with a preflight-header guard (served by parton-rs, its `tests/http_upload.rs`); schema artifacts (`snapshot.rs`: `snapshot_schema` / `materialize_schema`, fingerprints by bucket, `build_artifact`, `load_schema` with `on_mismatch`, `check` with `strict`; every fixture round-trips, `tests/snapshot.rs`) | done |
| 8 | Instance options: `writableForeignKeys` (`Models::writable_foreign_keys`, `Registry::writable_foreign_keys`), `globalHooks` (`Models::global_hook`: after a model's own hooks, handed the model's name; `instance_options`), `validate` (`try_build` / `validate_schema` with graphql-js's messages, `skip_validation`; every fixture's schema validated; `tests/validation.rs`), `cache` (`ormize::cache`: generation-tagged entries in a `CacheStore`, `MemoryCacheStore` LRU, TTL and per-model `cache: false` / `{ttl}`, `max_entry_size`, `exclude`, find / count hook bypass, `vary`, `dedupe` of concurrent identical reads, reads tagged by every model their filters reach and writes invalidating the models their verbs reach; `tests/read_cache.rs`) | done |
| 9 | `options.root` / `options.subscriptions` and the CLI: a `Subscription` root (`extend_subscription`, `SubscriptionField` source streams, `Executor::subscribe` as graphql-js `subscribe`, `SingleFieldSubscriptionsRule`), served over a websocket by parton-rs's `GqlizeSlice` (the `graphql-transport-ws` protocol, `Origin` checked, `ws_origins`; its tests live there); extra types (`types`, `json_object_type`), a schema `description`, custom directive definitions (printed, introspected, validated), replaced query / mutation roots (`root_query` / `root_mutation`), all carried by artifacts; `lexicographicSortSchema` (`Schema::sorted`); gzip artifacts; the `gqlize` command line (`gqlize::cli`: `build`, `print`, `check`, `rls:sql` with gqlize's flags, messages and exit codes; an app runs it from a binary of its own, as parton-rs's `examples/library-graphql/src/bin/gqlize.rs` does) | done: `tests/subscriptions.rs`, `tests/cli.rs` (the websocket's `tests/ws.rs` is in parton-rs) |
| 6 | Serving (now in [parton-rs](https://github.com/Azerothian/parton-rs)'s `parton-gqlize`): `GqlizeSlice` on the SeaORM and axum slices (entities registered on `DB_SCHEMA`, executor built on `DB_READY`, `POST` / `GET` GraphQL over HTTP, GraphiQL, request context from the request parts, `onScopeMiss`), example `examples/library-graphql` | done: `examples/library-graphql/tests/api.rs` (over a socket) |
| 7 | Backends: every fixture runs on Postgres and MySQL too (`pg_responses` / `mysql_responses`, against per-dialect goldens the real gqlize produced on that database: `golden/postgres`, `golden/mysql`; `GQLIZE_PG_URL` / `GQLIZE_MYSQL_URL`, skipped without), with dialect fixes in the filter compiler (typed comparison values, `IS` literals, `ARRAY[...]` / range literals, backend placeholders, the database's own error messages); Postgres RLS enforced at runtime (each request in a transaction with its settings and role: `RlsConfig`, `GqlizeSlice::rls`) | done: `tests/rls_pg.rs`; MySQL deviations of gqlize itself documented per case (`dialects.mysql`) |
| 10 | Closing the gaps: graphql-js OneOf input objects (`@oneOf`, `one_of`), `experimentalFragmentArguments` (`fragment_args`), `hideSuggestions`, and 17's incremental delivery (`@defer` / `@stream` through `Executor::execute_incrementally`, with `DirectiveDef::defer()` / `stream()` in `options.directives`; graphql-js's payload batching replayed: `defer_stream`); gqlize's own artifact format (fingerprint, bindings, ledger; artifacts move both ways) and its CLI config file (`-c`, profiles); Sequelize-shaped eager JOINs (gqlize's child order), batched relationship reads (a per-request DataLoader) and join-row counts; scope values compared before id decoding (`scope_forged`); Sequelize's DECIMAL / BIGINT / REAL values per dialect (`type_values`); the read cache inside RLS read transactions; CSV uploads over HTTP as bytes up to the CSV limit (non-UTF-8 as base64) | done |

## Known gaps (tracked)

- **MySQL JOIN order**: gqlize's eager-loaded children come in the order
  MySQL's plan returns the JOIN rows, which InnoDB's statistics change from
  run to run (a hash join or an index lookup), so gqlize itself is not
  deterministic there. gqlize-rs sends the same SQL; those cases compare
  unordered on MySQL (`"compareOn": {"mysql": "unordered"}`).
- **Incremental delivery timing**: graphql-js delivers deferred and streamed
  work as its promises settle. gqlize-rs runs each unit when it is found and
  replays graphql-js's work queue over them: work that waited on nothing
  goes out together, work that waited on a query goes out one unit per
  payload (with the units started alongside it that share its batched
  loads). The `defer_stream` goldens match; graphql-js's own order for
  database-bound work that is truly concurrent can differ from run to run.
  `defer_stream` runs on SQLite only.

- **Postgres RLS scope**: gqlize opens a transaction per resolver call on
  an RLS-enabled model; gqlize-rs runs the whole request in one transaction
  as the request's role once an `RlsConfig` is set (failure units are
  savepoints), so models without policies are read as that role too. See
  `docs/specifications.md` §11.4 and §16.

Each phase adds fixtures for its behaviour, regenerates goldens from gqlize,
and is done when every golden matches.
