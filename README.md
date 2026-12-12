# gqlize-rs

A Rust port of [gqlize](https://github.com/Azerothian/gqlize), wire-compatible:
the same SDL byte for byte and the same responses (graphql-js's validation,
errors and null propagation included), proven by differential tests against
the real gqlize on SQLite, Postgres and MySQL.

- Rust-first SeaORM entities or gqlize-style definitions, through
  [ormize-rs](https://github.com/Azerothian/ormize-rs) (the model layer,
  re-exported as `gqlize::ormize`).
- Queries, mutations, relationship verbs, permissions, row scopes, Postgres
  RLS; CSV export, uploads and multi-file imports; id / cursor codecs; the
  read cache.
- `options.root`: extra types, a schema description, custom directives,
  replaced roots, and a `Subscription` root (`Executor::subscribe` returns a
  stream of responses).
- graphql-js 17's extras: OneOf input objects, fragment arguments,
  `hideSuggestions`, and `@defer` / `@stream` (`Executor::execute_incrementally`).
- Schema artifacts in gqlize's own format (`snapshot`, gzip; they load in
  either), sorted SDL, and the `gqlize` CLI (`build`, `print`, `check`,
  `rls:sql`, gqlize's config file and profiles) as `gqlize::cli::main` for
  your own binary.

No HTTP server: `Executor::execute` takes a request and returns a response.
[parton-rs](https://github.com/Azerothian/parton-rs)'s `parton-gqlize` serves
it as a sandwich slice over axum (POST/GET, multipart uploads, GraphiQL,
`graphql-transport-ws`).

```rust,ignore
use std::sync::Arc;
use gqlize::{engine::Engine, exec::{Executor, Request}, ormize::describe, Models, SchemaOptions};

# mod note { /* a SeaORM entity */ }
# async fn run(conn: sea_orm::DatabaseConnection) {
let registry = Arc::new(Models::new().model(describe::<note::Entity>("Note")).registry().unwrap());
let options = SchemaOptions { csv: Some(Default::default()), ..Default::default() };
let schema = gqlize::try_build(&registry, &options).unwrap();
// the executor runs the engine under the schema's own options (permission,
// codecs, CSV limits): there is no second place to pass them
let exec = Executor::new(schema, Arc::new(Engine::new(registry, conn)));
let response = exec.execute(Request::new("{ models { Note { edges { node { id body } } } } }")).await;
# }
```

Status and known deviations: [ROADMAP.md](ROADMAP.md). How the goldens are
made: [conformance/README.md](conformance/README.md).

## Postgres poolers

gqlize-rs works behind PgBouncer or Supavisor in transaction mode through
ormize's helpers: where the pooler has no prepared statement support, build
the engine with `Engine::with_pool` on
`ormize::adapter::sea_orm::connect_for_transaction_pooling(opts)` (models
from SeaORM entities included), or on Diesel's
`connect_for_transaction_pooling::<AsyncPgConnection>(url)` with the
`diesel-postgres-pooling` feature. See ormize's
[Postgres poolers](https://github.com/Azerothian/ormize-rs#postgres-poolers-pgbouncer-supavisor).

## Performance

The same workload through the real gqlize (Sequelize, graphql-js) and through
gqlize-rs on three database setups, with gqlize-rs on ormize's SeaORM adapter
(SeaORM entities, and gqlize definitions) and on its Diesel adapter
(definitions). 200 items × 10 tasks; per query, 200 warm-up runs, then 5 s
one request at a time and 5 s with 16 in flight; each run in its own
4-CPU / 8 GB container and its own process, so its memory is that query's
alone. Every run's first response matches gqlize's, byte for byte.

- **Throughput**: gqlize-rs is 1–9× gqlize one request at a time on SQLite
  and 3.5–14× with 16 in flight. On Postgres one at a time the round trip
  dominates: roughly even on small reads (0.7–1.2×), ahead on the 100-row
  page and on writes; with 16 in flight 2–4×. The Diesel adapter is the
  fastest on SQLite reads under concurrency.
- **Memory**: a gqlize-rs process peaks at 20–30 MiB for most queries
  (90–140 MiB for the 20 × 10 nested read, which holds every row and its
  JSON at once); gqlize's Node process at 250–450 MiB.
- **Read replicas**: `Engine::with_read_replicas` sends reads outside a
  transaction to replicas (round robin) and the rest to the primary, as
  Sequelize's `replication` does; the benchmark runs both that way against a
  primary with two synchronous replicas (`bench/pg-replicas.sh`), and the
  conformance suite passes with its Postgres reads on the replicas.
- SQLite runs on a file (WAL, in a tmpfs). gqlize needs three settings there
  to take concurrent writes, which the benchmark gives it: a busy timeout on
  each connection, `BEGIN IMMEDIATE`, and a libuv pool larger than the
  concurrency (node-sqlite3 waits on a lock on a pool thread, so 16 waiting
  transactions starve the 4-thread default). On an in-memory database it
  fails every concurrent mutation outright: Sequelize shares one connection
  for `:memory:`, transactions included (`cannot start a transaction within
  a transaction`).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/bench/sqlite-dark.svg">
  <img alt="gqlize vs gqlize-rs on SQLite (a WAL file on tmpfs, pool of 10): speed-up one at a time and with 16 in flight, and peak memory" src="docs/bench/sqlite-light.svg">
</picture>

<details><summary>SQLite (a WAL file on tmpfs, pool of 10): the numbers</summary>

| ops/s, one at a time | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 407 | 1564 | 1506 | 2230 |
| page of 100 + total | 127 | 450 | 440 | 482 |
| filter + sort | 262 | 597 | 562 | 672 |
| nested 20x10 + back-ref | 43 | 88 | 94 | 108 |
| introspection | 215 | 218 | 230 | 227 |
| create (mutation) | 272 | 1618 | 2136 | 2515 |

| ops/s, 16 in flight | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 544 | 4601 | 4879 | 7681 |
| page of 100 + total | 166 | 908 | 922 | 1307 |
| filter + sort | 344 | 1267 | 1394 | 2122 |
| nested 20x10 + back-ref | 47 | 165 | 186 | 212 |
| introspection | 209 | 863 | 854 | 864 |
| create (mutation) | 373 | 1992 | 3057 | 2673 |

| peak memory (MiB) | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 281 | 23 | 24 | 23 |
| page of 100 + total | 318 | 27 | 27 | 27 |
| filter + sort | 295 | 25 | 25 | 27 |
| nested 20x10 + back-ref | 395 | 126 | 117 | 134 |
| introspection | 379 | 25 | 25 | 25 |
| create (mutation) | 272 | 23 | 24 | 26 |

</details>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/bench/postgres-dark.svg">
  <img alt="gqlize vs gqlize-rs on Postgres (pool of 10): speed-up one at a time and with 16 in flight, and peak memory" src="docs/bench/postgres-light.svg">
</picture>

<details><summary>Postgres (pool of 10): the numbers</summary>

| ops/s, one at a time | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 525 | 508 | 521 | 477 |
| page of 100 + total | 169 | 256 | 236 | 247 |
| filter + sort | 261 | 279 | 269 | 271 |
| nested 20x10 + back-ref | 58 | 63 | 55 | 65 |
| introspection | 214 | 217 | 223 | 226 |
| create (mutation) | 261 | 439 | 446 | 364 |

| ops/s, 16 in flight | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 877 | 1933 | 2252 | 2412 |
| page of 100 + total | 359 | 1029 | 974 | 1114 |
| filter + sort | 676 | 1469 | 1143 | 1674 |
| nested 20x10 + back-ref | 71 | 154 | 170 | 178 |
| introspection | 215 | 890 | 878 | 878 |
| create (mutation) | 564 | 2281 | 2197 | 2149 |

| peak memory (MiB) | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 271 | 20 | 21 | 24 |
| page of 100 + total | 361 | 23 | 24 | 29 |
| filter + sort | 293 | 21 | 21 | 25 |
| nested 20x10 + back-ref | 350 | 99 | 92 | 135 |
| introspection | 421 | 23 | 23 | 26 |
| create (mutation) | 246 | 20 | 20 | 24 |

</details>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/bench/postgres-replicas-dark.svg">
  <img alt="gqlize vs gqlize-rs on Postgres, reads on 2 synchronous replicas: speed-up one at a time and with 16 in flight, and peak memory" src="docs/bench/postgres-replicas-light.svg">
</picture>

<details><summary>Postgres, reads on 2 synchronous replicas: the numbers</summary>

| ops/s, one at a time | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 572 | 489 | 479 | 411 |
| page of 100 + total | 172 | 256 | 258 | 221 |
| filter + sort | 222 | 263 | 261 | 245 |
| nested 20x10 + back-ref | 57 | 68 | 67 | 64 |
| introspection | 211 | 218 | 220 | 220 |
| create (mutation) | 192 | 268 | 278 | 286 |

| ops/s, 16 in flight | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 1027 | 2364 | 2591 | 2824 |
| page of 100 + total | 344 | 1071 | 895 | 1016 |
| filter + sort | 595 | 1562 | 1686 | 1678 |
| nested 20x10 + back-ref | 67 | 192 | 176 | 192 |
| introspection | 211 | 849 | 818 | 839 |
| create (mutation) | 557 | 1610 | 1618 | 1429 |

| peak memory (MiB) | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 294 | 21 | 21 | 25 |
| page of 100 + total | 358 | 24 | 24 | 30 |
| filter + sort | 302 | 21 | 21 | 25 |
| nested 20x10 + back-ref | 346 | 97 | 101 | 141 |
| introspection | 453 | 23 | 23 | 27 |
| create (mutation) | 246 | 20 | 20 | 24 |

</details>

Reproduce with `bench/run.sh` (see `bench/README.md`); `bench/charts.py`
draws these charts from its results. Timings vary with the machine; the
ratios are what to compare.

## Commands

```sh
cargo test                                   # SQLite
GQLIZE_PG_URL=postgres://user:pass@127.0.0.1:5432 \
GQLIZE_MYSQL_URL=mysql://user:pass@127.0.0.1:3306 \
  cargo test                                 # also Postgres and MySQL
cargo clippy --all-targets --all-features -- -D warnings
```
