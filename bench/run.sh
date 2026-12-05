#!/bin/bash
# gqlize (JS) vs gqlize-rs on the same workload, in process (no HTTP), each in
# a container with the same CPU and memory limits. Prints a markdown table.
#
#   GQLIZE_SRC=/path/to/gqlize bench/run.sh                 # SQLite in memory
#   GQLIZE_SRC=... BENCH_PG=postgres://u:p@127.0.0.1:5432 bench/run.sh
#
# GQLIZE_SRC is the checkout conformance/regen.sh uses (installed and built).
# CARGO runs cargo (default `cargo`); it must see this checkout at the same
# path. CPUS / MEMORY set the limits (default 4 / 8g).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
src=${GQLIZE_SRC:?set GQLIZE_SRC to a gqlize checkout}
image=${NODE_IMAGE:-node:24-bookworm}
cpus=${CPUS:-4}; mem=${MEMORY:-8g}
dialect=sqlite; [ -n "${BENCH_PG:-}" ] && dialect=postgres
out="$here/results"; mkdir -p "$out"

(cd "$root" && ${CARGO:-cargo} build --release --example bench --features postgres)
bin=${BENCH_BIN:-$root/target/release/examples/bench}

echo "gqlize (js) on $dialect..." >&2
docker run --rm --network host --cpus "$cpus" --memory "$mem" -u "$(id -u):$(id -g)" \
  -v "$src:/src:ro" -v "$here:/bench:ro" -e HOME=/tmp -e BENCH_PG="${BENCH_PG:-}" \
  -e NODE_ENV=production \
  -e NODE_PATH=/src/packages/gqlize/node_modules:/src/examples/gqlize-basic/node_modules \
  -w /src/packages/gqlize "$image" \
  ./node_modules/.bin/tsx /bench/bench.ts /bench/workload.json > "$out/$dialect-js.jsonl"

echo "gqlize-rs on $dialect..." >&2
${RUN_RS:-docker run --rm --network host --cpus "$cpus" --memory "$mem" -u "$(id -u):$(id -g)" -v "$(dirname "$bin"):/b:ro" -v "$here:/bench:ro" -e BENCH_PG="${BENCH_PG:-}" ${RS_IMAGE:-debian:bookworm-slim} /b/bench} /bench/workload.json \
  > "$out/$dialect-rs.jsonl"

python3 "$here/compare.py" "$out/$dialect-js.jsonl" "$out/$dialect-rs.jsonl" | tee "$out/$dialect.md"
