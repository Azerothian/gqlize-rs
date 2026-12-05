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

Each query runs in a process of its own (an allocator keeps what an earlier
query took), so `mem` (resident memory before, peak and after, from
`/proc/self/status`, the peak reset per query through `clear_refs`) is that
query's alone.

SQLite runs on a WAL file in a tmpfs of each run's own, with a pool of
connections on both sides; gqlize also gets a busy timeout per connection,
`BEGIN IMMEDIATE` and `UV_THREADPOOL_SIZE=64`, without which its concurrent
writes fail (`SQLITE_BUSY`). `SQLITE=memory` runs it in memory on one
connection instead, where gqlize fails every concurrent mutation (Sequelize
shares one connection for `:memory:`, transactions included).

Read replicas: `bench/pg-replicas.sh up` starts a throwaway primary with two
synchronous streaming replicas (`synchronous_commit = remote_apply`) and
prints their URLs; `BENCH_PG_REPLICAS=<replica>,<replica>` sends reads to
them (Sequelize's `replication` on the gqlize side,
`Engine::with_read_replicas` on gqlize-rs's). `bench/pg-replicas.sh down`
removes it.

`python3 bench/charts.py bench/results docs/bench` draws the README's charts
(light and dark SVG per setup) and prints its tables.

Results land in `bench/results/` (ignored by git). The Diesel build links
libpq and libsqlite3: run the Rust side in an image that has them
(`RS_IMAGE`), or set `ADAPTERS="seaorm-entities seaorm"`.
