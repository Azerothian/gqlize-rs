# gqlize vs gqlize-rs

`run.sh` runs one workload (`workload.json`: the `basic` models, 200 items x
10 tasks, six operations) through the real gqlize (`bench.ts`: Sequelize,
graphql-js `graphql()`) and through gqlize-rs (`examples/bench.rs`:
`Executor::execute`) once per `ADAPTERS` entry: `seaorm-entities` (SeaORM
entities), `seaorm` (the workload's definitions on ormize's SeaORM adapter)
and `diesel` (the same on its Diesel adapter), in process (no HTTP), each in a container with the same
CPU and memory limits (`CPUS`, default 4; `MEMORY`, default 8g). Per
operation: `warmup` runs, then `seconds` one at a time (ops/s, p50, p99), then
`seconds` with `concurrency` requests in flight. The first response of each
side must match (the `same response` column).

```sh
GQLIZE_SRC=/path/to/gqlize bench/run.sh                    # SQLite in memory
GQLIZE_SRC=/path/to/gqlize BENCH_PG=postgres://u:p@127.0.0.1:5432 bench/run.sh
```

Results land in `bench/results/` (ignored by git). The Diesel build links
libpq and libsqlite3: run the Rust side in an image that has them
(`RS_IMAGE`), or set `ADAPTERS="seaorm-entities seaorm"`.
