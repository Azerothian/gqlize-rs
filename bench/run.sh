#!/bin/bash
# gqlize (JS) vs gqlize-rs on the same workload, in process (no HTTP), each in
# a container with the same CPU and memory limits. Prints a markdown table.
#
#   GQLIZE_SRC=/path/to/gqlize bench/run.sh                 # SQLite in memory
#   GQLIZE_SRC=... BENCH_PG=postgres://u:p@127.0.0.1:5432 bench/run.sh
#   GQLIZE_SRC=... BENCH_PG=... BENCH_PG_REPLICAS=postgres://...,postgres://... bench/run.sh
#                                   (reads on replicas: bench/pg-replicas.sh up)
#
# GQLIZE_SRC is the checkout conformance/regen.sh uses (installed and built).
# CARGO runs cargo (default `cargo`); it must see this checkout at the same
# path. CPUS / MEMORY set the limits (default 4 / 8g). ADAPTERS lists the
# gqlize-rs runs (`BENCH_ADAPTER`s; default `seaorm-entities seaorm diesel`);
# the Diesel build links libpq and libsqlite3, so RS_IMAGE needs them.
#
# SQLite runs on a file in a tmpfs of each run's own (WAL, a pool of
# connections; for gqlize also a busy timeout, `BEGIN IMMEDIATE` and a libuv
# pool above the concurrency, without which its concurrent writes fail).
# SQLITE=memory runs it in memory instead (one connection), where gqlize
# fails every concurrent mutation: Sequelize shares one connection for
# `:memory:`, transactions included.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
src=${GQLIZE_SRC:?set GQLIZE_SRC to a gqlize checkout}
image=${NODE_IMAGE:-node:24-bookworm}
cpus=${CPUS:-4}; mem=${MEMORY:-8g}
dialect=sqlite; [ -n "${BENCH_PG:-}" ] && dialect=postgres
sqlite_args=()
if [ -z "${BENCH_PG:-}" ] && [ "${SQLITE:-file}" = file ]; then
  sqlite_args=(--tmpfs "/data:uid=$(id -u)" -e BENCH_SQLITE_FILE=/data/bench.sqlite -e UV_THREADPOOL_SIZE=64)
fi
[ -n "${BENCH_PG:-}" ] && [ -n "${BENCH_PG_REPLICAS:-}" ] && dialect=postgres-replicas
out="$here/results"; mkdir -p "$out"

adapters=${ADAPTERS:-seaorm-entities seaorm diesel}
(cd "$root" && ${CARGO:-cargo} build --release --example bench --features postgres,diesel)
bin=${BENCH_BIN:-$root/target/release/examples/bench}

# one process per query: its memory is that query's alone (an allocator keeps
# what an earlier query took)
mapfile -t queries < <(python3 -c 'import json,sys; [print(q["name"]) for q in json.load(open(sys.argv[1]))["queries"]]' "$here/workload.json")

echo "gqlize (js) on $dialect..." >&2
: > "$out/$dialect-js.jsonl"
for q in "${queries[@]}"; do
  docker run --rm --network host --cpus "$cpus" --memory "$mem" -u "$(id -u):$(id -g)" \
    -v "$src:/src:ro" -v "$here:/bench:ro" -e HOME=/tmp -e BENCH_PG="${BENCH_PG:-}" \
    -e BENCH_PG_REPLICAS="${BENCH_PG_REPLICAS:-}" -e BENCH_ONLY="$q" -e NODE_ENV=production "${sqlite_args[@]}" \
    -e NODE_PATH=/src/packages/gqlize/node_modules:/src/examples/gqlize-basic/node_modules \
    -w /src/packages/gqlize "$image" \
    ./node_modules/.bin/tsx /bench/bench.ts /bench/workload.json >> "$out/$dialect-js.jsonl"
done

rs_out=()
for adapter in $adapters; do
  echo "gqlize-rs ($adapter) on $dialect..." >&2
  : > "$out/$dialect-rs-$adapter.jsonl"
  for q in "${queries[@]}"; do
    ${RUN_RS:-docker run --rm --network host --cpus "$cpus" --memory "$mem" -u "$(id -u):$(id -g)" -v "$(dirname "$bin"):/b:ro" -v "$here:/bench:ro" -e BENCH_PG="${BENCH_PG:-}" -e BENCH_PG_REPLICAS="${BENCH_PG_REPLICAS:-}" -e BENCH_ADAPTER="$adapter" -e BENCH_ONLY="$q" "${sqlite_args[@]}" ${RS_IMAGE:-debian:bookworm-slim} /b/bench} /bench/workload.json \
      >> "$out/$dialect-rs-$adapter.jsonl"
  done
  rs_out+=("$out/$dialect-rs-$adapter.jsonl")
done

python3 "$here/compare.py" "$out/$dialect-js.jsonl" "${rs_out[@]}" | tee "$out/$dialect.md"
