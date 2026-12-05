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
let schema = gqlize::try_build(&registry, &SchemaOptions::default()).unwrap();
let exec = Executor::new(schema, Arc::new(Engine::new(registry, conn)));
let response = exec.execute(Request::new("{ models { Note { edges { node { id body } } } } }")).await;
# }
```

Status and known deviations: [ROADMAP.md](ROADMAP.md). How the goldens are
made: [conformance/README.md](conformance/README.md).

## Performance

The same workload through the real gqlize (Sequelize, graphql-js) and through
gqlize-rs on three database setups, with gqlize-rs on ormize's SeaORM adapter
(SeaORM entities, and gqlize definitions) and on its Diesel adapter
(definitions). 200 items × 10 tasks; per query, 200 warm-up runs, then 5 s
one request at a time and 5 s with 16 in flight; each run in its own
4-CPU / 8 GB container and its own process, so its memory is that query's
alone. Every run's first response matches gqlize's, byte for byte.

- **Throughput**: gqlize-rs is 1–6× gqlize one request at a time on SQLite
  and 1.5–9× with 16 in flight. On Postgres one at a time the round trip
  dominates: roughly even on small reads (0.7–1.2×), ahead on the 100-row
  page and on writes; with 16 in flight 2–4×. The Diesel adapter is the
  fastest under concurrency on SQLite (it runs SQLite on blocking threads
  directly).
- **Memory**: a gqlize-rs process peaks at 20–30 MiB for most queries
  (90–170 MiB for the 20 × 10 nested read, which holds every row and its
  JSON at once); gqlize's Node process at 250–450 MiB.
- **Read replicas**: `Engine::with_read_replicas` sends reads outside a
  transaction to replicas (round robin) and the rest to the primary, as
  Sequelize's `replication` does; the benchmark runs both that way against a
  primary with two synchronous replicas (`bench/pg-replicas.sh`), and the
  conformance suite passes with its Postgres reads on the replicas.
- gqlize fails every concurrent mutation on in-memory SQLite (`SQLITE_ERROR:
  cannot start a transaction within a transaction`), so that cell has no
  ratio.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/bench/sqlite-dark.svg">
  <img alt="gqlize vs gqlize-rs on SQLite (in memory, one connection): speed-up one at a time and with 16 in flight, and peak memory" src="docs/bench/sqlite-light.svg">
</picture>

<details><summary>SQLite (in memory, one connection): the numbers</summary>

| ops/s, one at a time | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 484 | 1472 | 1572 | 2316 |
| page of 100 + total | 143 | 423 | 451 | 522 |
| filter + sort | 297 | 621 | 622 | 711 |
| nested 20x10 + back-ref | 37 | 106 | 103 | 106 |
| introspection | 218 | 231 | 227 | 221 |
| create (mutation) | 373 | 1527 | 2166 | 2377 |

| ops/s, 16 in flight | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 611 | 1270 | 1170 | 5465 |
| page of 100 + total | 180 | 392 | 381 | 1428 |
| filter + sort | 362 | 541 | 541 | 1012 |
| nested 20x10 + back-ref | 44 | 99 | 93 | 200 |
| introspection | 208 | 884 | 854 | 866 |
| create (mutation) | fails | 1489 | 2049 | 2678 |

| peak memory (MiB) | gqlize | SeaORM entities | SeaORM | Diesel |
| --- | ---: | ---: | ---: | ---: |
| small list | 289 | 22 | 22 | 21 |
| page of 100 + total | 332 | 25 | 25 | 26 |
| filter + sort | 272 | 23 | 22 | 24 |
| nested 20x10 + back-ref | 360 | 154 | 170 | 129 |
| introspection | 376 | 24 | 24 | 23 |
| create (mutation) | 247 | 21 | 21 | 22 |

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
