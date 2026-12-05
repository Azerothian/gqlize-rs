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
- **SeaORM queries throughout**: every read and write goes through SeaORM's
  query API (`DynEntity`), on any SeaORM backend (SQLite, Postgres, MySQL).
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
| 5 | Wire extras: id / cursor codecs (`codec.rs`: relay, prefix, raw ids; relay, plain, signed, fallback cursors; `node` omitted without types; `codecs`, `codecs_raw`), gqlize's scalars in declared types (`GQLTBigInt`, `IP`, `GQLTJson`, `GQLTDate`, `GQLTUpload`; `scalars`); CSV (GraphQL-free half in `ormize::csv`: csv-parse's reader with its messages and line numbers, limits, header paths, row planning, `@ref` imports, one transaction per upload): connection `csv` export (`csv_export`), `createCsv` / `updateCsv` / `deleteCsv` and `csvImport` (`csv_upload`, every `CSV_*` code), multipart over HTTP with a preflight-header guard (`tests/http_upload.rs`); schema artifacts (`snapshot.rs`: `snapshot_schema` / `materialize_schema`, fingerprints by bucket, `build_artifact`, `load_schema` with `on_mismatch`, `check` with `strict`; every fixture round-trips, `tests/snapshot.rs`) | done |
| 8 | Instance options: `writableForeignKeys` (`Models::writable_foreign_keys`, `Registry::writable_foreign_keys`), `globalHooks` (`Models::global_hook`: after a model's own hooks, handed the model's name; `instance_options`), `validate` (`try_build` / `validate_schema` with graphql-js's messages, `skip_validation`; every fixture's schema validated; `tests/validation.rs`), `cache` (`ormize::cache`: generation-tagged entries in a `CacheStore`, `MemoryCacheStore` LRU, TTL and per-model `cache: false` / `{ttl}`, `max_entry_size`, `exclude`, find / count hook bypass, `vary`, `dedupe` of concurrent identical reads, reads tagged by every model their filters reach and writes invalidating the models their verbs reach; `tests/read_cache.rs`) | done |
| 9 | `options.root` / `options.subscriptions` and the CLI: a `Subscription` root (`extend_subscription`, `SubscriptionField` source streams, `Executor::subscribe` as graphql-js `subscribe`, `SingleFieldSubscriptionsRule`), served over a websocket (served by parton-rs) by `GqlizeSlice` with the `graphql-transport-ws` protocol (`Origin` checked, `ws_origins`); extra types (`types`, `json_object_type`), a schema `description`, custom directive definitions (printed, introspected, validated), replaced query / mutation roots (`root_query` / `root_mutation`), all carried by artifacts; `lexicographicSortSchema` (`Schema::sorted`); gzip artifacts; the `gqlize` command line (`parton_gqlize::cli`: `build`, `print`, `check`, `rls:sql` with gqlize's flags, messages and exit codes; an app runs it from a binary of its own, as `examples/library-graphql/src/bin/gqlize.rs` does) | done: `tests/subscriptions.rs`, `tests/ws.rs`, `tests/cli.rs` |
| 6 | Serving (now in [parton-rs](https://github.com/Azerothian/parton-rs)'s `parton-gqlize`): `GqlizeSlice` on the SeaORM and axum slices (entities registered on `DB_SCHEMA`, executor built on `DB_READY`, `POST` / `GET` GraphQL over HTTP, GraphiQL, request context from the request parts, `onScopeMiss`), example `examples/library-graphql` | done: `examples/library-graphql/tests/api.rs` (over a socket) |
| 7 | Backends: every fixture runs on Postgres and MySQL too (`pg_responses` / `mysql_responses`, against per-dialect goldens the real gqlize produced on that database: `golden/postgres`, `golden/mysql`; `GQLIZE_PG_URL` / `GQLIZE_MYSQL_URL`, skipped without), with dialect fixes in the filter compiler (typed comparison values, `IS` literals, `ARRAY[...]` / range literals, backend placeholders, the database's own error messages); Postgres RLS enforced at runtime (each request in a transaction with its settings and role: `RlsConfig`, `GqlizeSlice::rls`) | done: `tests/rls_pg.rs`; MySQL deviations of gqlize itself documented per case (`dialects.mysql`) |

## Known gaps (tracked)

- **Nested JOIN order** (by design): gqlize returns eager-loaded hasMany
  children in SQLite's plan order; gqlize-rs orders by primary key. Cases
  marked `"compare": "unordered"` with a `deviation` note.
- **graphql-js parts not ported** (unreachable from gqlize schemas): OneOf
  input objects, fragment arguments, `@defer` / `@stream`
  execution, `hideSuggestions`.
- **Scope values in forged creates**: gqlize compares a scope's forced
  `set` value with the client's before decoding its global ids; parton
  compares after decoding (a writable foreign key sent as a global id of the
  forced row is accepted rather than refused).
- **Schema artifacts** are parton's own format (gqlize's IR shape, but the
  bindings name parton's resolvers), so an artifact does not move between
  gqlize and gqlize-rs. The CLI has no config file (`-c` is accepted and
  ignored): models are compiled in, so the app passes them to `cli::main`.
- **Read cache**: reads inside a transaction (a write's own reads, every
  Postgres RLS request) are never cached.
- **CSV uploads over HTTP** arrive as text: a `GQLTUpload` variable holds the
  file's contents (UTF-8), not a stream; a file is read whole (16 MiB cap on
  the request).
- **DECIMAL / BIGINT on SQLite**: gqlize's Sequelize returns JS numbers
  (`"10.5"`); SeaORM decimals keep scale (`"10.50"`).

Each phase adds fixtures for its behaviour, regenerates goldens from gqlize,
and is done when every golden matches.
