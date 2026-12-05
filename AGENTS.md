# AGENTS.md

`gqlize`: the GraphQL projection of the gqlize port. See README.md.

- It must match gqlize on the wire, byte for byte. Its truth is the golden
  files in `tests/conformance/golden`, made by the real gqlize
  (`conformance/regen.sh`, pinned commit). Never edit a golden by hand; add a
  fixture and regenerate. Fixtures carry JS functions as `{"$fn": "..."}` and
  GraphQL types as `{"$type": "Int!"}`; the matching Rust closures live in
  `tests/conformance/entities`. `ROADMAP.md` tracks the phases.
- GraphQL-free model logic (registry, filters, reads, writes, permissions,
  scopes, RLS, hooks, CSV reading and planning, the read cache) belongs in
  ormize-rs, pinned here by `rev`. This crate is only the GraphQL
  projection: no HTTP, no sandwich (serving lives in parton-rs).
- The conformance tests also run on Postgres and MySQL with
  `GQLIZE_PG_URL` / `GQLIZE_MYSQL_URL` (`scheme://user:pass@host:port`; each
  test creates and drops its own database), and `tests/rls_pg.rs` needs
  `GQLIZE_PG_URL`. They skip without. With `GQLIZE_PG_REPLICAS` too
  (comma-separated servers streaming from it: `bench/pg-replicas.sh up`), the
  Postgres runs read through `Engine::with_read_replicas` and check the
  replicas served reads. Use throwaway servers of your own
  (MySQL without `ONLY_FULL_GROUP_BY`), and remove them afterwards.
- Never hold a `std::sync::Mutex` guard across `.await`
  (`clippy::await_holding_lock` is denied).
- Checks before handing back: `cargo fmt --all --check`,
  `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test`.
