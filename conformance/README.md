# gqlize conformance

gqlize-rs is checked against the real gqlize, pinned to the commit in
`regen.sh` (`GQLIZE_COMMIT`).

- `tests/conformance/fixtures/<name>.json`: the input. gqlize-style
  definitions (column types are Sequelize `DataTypes` names), seed rows, and
  GraphQL cases run in order against one database.
- `tests/conformance/golden/<name>.json`: what gqlize produced for it: the
  printed SDL and the response to every case. Committed, so `cargo test` needs
  no Node.
- `harness.ts`: runs one fixture through gqlize (Sequelize on in-memory
  SQLite) and prints the golden JSON.

## Regenerating goldens

After adding or changing a fixture, or moving the gqlize pin:

```sh
# once: a gqlize checkout at GQLIZE_COMMIT, installed and built
git clone https://github.com/Azerothian/gqlize && cd gqlize
git checkout <GQLIZE_COMMIT>
pnpm install && pnpm build
# pnpm 11 skips unapproved build scripts: build sqlite3's native module
(cd node_modules/.pnpm/sqlite3@*/node_modules/sqlite3 && npx node-gyp rebuild)

# then, from the repository root
GQLIZE_SRC=/path/to/gqlize conformance/regen.sh tests/conformance/fixtures/<name>.json
```

`NODE_IMAGE` picks the Node 24 image (default `node:24-bookworm`). Review the
golden diff like code: it is gqlize's behaviour that the Rust side must match.

## Other databases

The same fixtures produce per-dialect goldens from gqlize on that database:

```sh
# Postgres: a fresh database per fixture, dropped afterwards
DIALECT=postgres PG=postgres://user:pass@127.0.0.1:5432 \
  GQLIZE_SRC=... conformance/regen.sh <fixture>...        # golden/postgres/
# MySQL (gqlize ships no MySQL driver: install mysql2 into MYSQL_DRIVER)
DIALECT=mysql MYSQL=mysql://root:pass@127.0.0.1:3306 MYSQL_DRIVER=/path/with/node_modules \
  GQLIZE_SRC=... conformance/regen.sh <fixture>...        # golden/mysql/
```

MySQL runs with `sql_mode` without `ONLY_FULL_GROUP_BY` (gqlize's count query
fails under it). The Rust side runs them with `GQLIZE_PG_URL` /
`GQLIZE_MYSQL_URL` set (each test creates and drops its own database). A case
may name a dialect it is not compared on, with the reason: `"dialects":
{"mysql": "..."}` (a documented deviation of gqlize itself there).
