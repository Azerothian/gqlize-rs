#!/bin/bash
# A throwaway Postgres primary with streaming read replicas, for the replica
# tests and benchmark.
#
#   bench/pg-replicas.sh up      # primary on 127.0.0.1:$PORT, replicas on $PORT+1...
#   bench/pg-replicas.sh down    # remove the containers, volumes and network
#
# Replication is synchronous up to applying each change on every replica
# (`synchronous_commit = remote_apply`, all replicas named in
# `synchronous_standby_names`): a commit returns once the replicas show it, so
# a read on a replica right after a write sees it. REPLICAS (default 2), PORT
# (default 32783), IMAGE (default postgres:18), NAME (default gqlize-pg) and
# LABEL (a docker label for everything it creates) change the setup.
set -euo pipefail
name=${NAME:-gqlize-pg}
image=${IMAGE:-postgres:18}
port=${PORT:-32783}
replicas=${REPLICAS:-2}
label=(${LABEL:+--label "$LABEL"})
net="$name-net"

down() {
  docker rm -fv "$name" $(seq -f "$name-replica%g" 1 "$replicas") >/dev/null 2>&1 || true
  docker network rm "$net" >/dev/null 2>&1 || true
}

wait_ready() {
  for _ in $(seq 120); do
    docker exec "$1" pg_isready -q -U postgres 2>/dev/null && return 0
    sleep 1
  done
  echo "$1 did not start" >&2
  exit 1
}

up() {
  down
  docker network create "${label[@]}" "$net" >/dev/null
  # asynchronous until the replicas stream: a synchronous primary with no
  # standby waits on every commit
  docker run -d --name "$name" --network "$net" "${label[@]}" -m 2g \
    -e POSTGRES_PASSWORD=pw -p "127.0.0.1:$port:5432" "$image" \
    -c wal_level=replica -c max_wal_senders=16 -c max_replication_slots=16 \
    -c max_connections=300 >/dev/null
  wait_ready "$name"
  sleep 2
  docker exec "$name" psql -U postgres -qc "CREATE ROLE repl WITH REPLICATION LOGIN PASSWORD 'pw'"
  docker exec "$name" bash -c 'echo "host replication repl all scram-sha-256" >> "$PGDATA/pg_hba.conf"'
  docker exec "$name" psql -U postgres -qc "SELECT pg_reload_conf()" >/dev/null
  standbys=()
  for i in $(seq "$replicas"); do
    r="$name-replica$i"
    docker run -d --name "$r" --network "$net" "${label[@]}" -m 2g \
      -e PGPASSWORD=pw -p "127.0.0.1:$((port + i)):5432" --entrypoint bash "$image" -c "
        set -e
        D=/var/lib/postgresql/data/replica
        mkdir -p \$D && chown -R postgres:postgres /var/lib/postgresql && chmod 700 \$D
        gosu postgres pg_basebackup -h $name -U repl -D \$D -R -X stream -C -S replica$i \
          -d 'application_name=replica$i'
        exec gosu postgres postgres -D \$D -c hot_standby=on -c max_connections=300 \
          -c max_wal_senders=16 -c max_replication_slots=16" >/dev/null
    wait_ready "$r"
    standbys+=("replica$i")
  done
  list=$(IFS=,; echo "${standbys[*]}")
  docker exec "$name" psql -U postgres -qc "ALTER SYSTEM SET synchronous_standby_names = 'FIRST $replicas ($list)'" \
    -c "ALTER SYSTEM SET synchronous_commit = 'remote_apply'" -c "SELECT pg_reload_conf()" >/dev/null
  for _ in $(seq 60); do
    n=$(docker exec "$name" psql -U postgres -tAc "SELECT count(*) FROM pg_stat_replication WHERE sync_state = 'sync'")
    [ "$n" = "$replicas" ] && break
    sleep 1
  done
  docker exec "$name" psql -U postgres -tAc \
    "SELECT application_name || ' ' || state || ' ' || sync_state FROM pg_stat_replication ORDER BY 1" >&2
  echo "GQLIZE_PG_URL=postgres://postgres:pw@127.0.0.1:$port"
  urls=()
  for i in $(seq "$replicas"); do urls+=("postgres://postgres:pw@127.0.0.1:$((port + i))"); done
  echo "GQLIZE_PG_REPLICAS=$(IFS=,; echo "${urls[*]}")"
}

case "${1:-}" in
  up) up ;;
  down) down ;;
  *) echo "usage: $0 up|down" >&2; exit 2 ;;
esac
