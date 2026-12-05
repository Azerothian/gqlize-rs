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

## Commands

```sh
cargo test                                   # SQLite
GQLIZE_PG_URL=postgres://user:pass@127.0.0.1:5432 \
GQLIZE_MYSQL_URL=mysql://user:pass@127.0.0.1:3306 \
  cargo test                                 # also Postgres and MySQL
cargo clippy --all-targets --all-features -- -D warnings
```
