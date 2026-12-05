#!/bin/bash
# Regenerate golden files from the real gqlize.
#
#   GQLIZE_SRC=/path/to/gqlize regen.sh tests/conformance/fixtures/basic.json ...
#
# GQLIZE_SRC is a checkout of github.com/Azerothian/gqlize at the commit named in
# GQLIZE_COMMIT below, with `pnpm install` and `pnpm build` done (and sqlite3's
# native module built). The harness runs in node:24 with that checkout mounted.
set -euo pipefail
GQLIZE_COMMIT=1da633259e3f403a2247b7223a98fb773c061ac0
here=$(cd "$(dirname "$0")" && pwd)
crate=$(dirname "$here")
src=${GQLIZE_SRC:?set GQLIZE_SRC to a gqlize checkout}
actual=$(git -C "$src" rev-parse HEAD)
if [ "$actual" != "$GQLIZE_COMMIT" ]; then
  echo "gqlize checkout is at $actual, expected $GQLIZE_COMMIT" >&2
  exit 1
fi
image=${NODE_IMAGE:-node:24-bookworm}
for fixture in "$@"; do
  name=$(basename "$fixture" .json)
  out="$crate/tests/conformance/golden/$name.json"
  net=()
  if [ "${DIALECT:-sqlite}" = postgres ]; then
    # DIALECT=postgres PG=postgres://user:pass@127.0.0.1:port: per-dialect goldens
    mkdir -p "$crate/tests/conformance/golden/postgres"
    out="$crate/tests/conformance/golden/postgres/$name.json"
    net=(--network host -e HARNESS_DIALECT=postgres -e "HARNESS_PG=${PG:?set PG to a postgres:// url}")
  fi
  node_path=/src/examples/gqlize-basic/node_modules
  if [ "${DIALECT:-sqlite}" = mysql ]; then
    # DIALECT=mysql MYSQL=mysql://user:pass@127.0.0.1:port MYSQL_DRIVER=<dir with
    # node_modules/mysql2> (gqlize ships no MySQL driver)
    mkdir -p "$crate/tests/conformance/golden/mysql"
    out="$crate/tests/conformance/golden/mysql/$name.json"
    net=(--network host -e HARNESS_DIALECT=mysql -e "HARNESS_MYSQL=${MYSQL:?set MYSQL to a mysql:// url}"
      -v "${MYSQL_DRIVER:?set MYSQL_DRIVER}:/mysql-driver:ro")
    node_path="$node_path:/mysql-driver/node_modules"
  fi
  docker run --rm -u "$(id -u):$(id -g)" "${net[@]}" \
    -v "$src:/src:ro" -v "$here:/conformance:ro" -v "$crate/tests/conformance/fixtures:/fixtures:ro" \
    -e "NODE_PATH=$node_path" -e HOME=/tmp -e HARNESS_SQL="${HARNESS_SQL:-}" \
    -w /src/examples/gqlize-basic "$image" \
    node -r @swc-node/register /conformance/harness.ts "/fixtures/$name.json" > "$out.tmp" 2> "${SQL_LOG:-/dev/stderr}"
  mv "$out.tmp" "$out"
  echo "wrote $out"
done
