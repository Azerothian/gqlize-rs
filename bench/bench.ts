/**
 * The JS side of the gqlize vs gqlize-rs benchmark: the real gqlize
 * (Sequelize adapter, graphql-js), in process, no HTTP. Parsed and validated
 * documents are cached by source, as graphql-yoga (gqlize's server) does by
 * default and as gqlize-rs's executor does.
 *
 *   bench/run.sh            (runs this and examples/bench.rs, prints a table)
 *
 * Prints one JSON line per query: { impl, dialect, name, first, seq, conc, mem }.
 * BENCH_PG=postgres://user:pass@host:port runs on Postgres (a database of its
 * own, dropped afterwards); otherwise SQLite in memory. BENCH_PG_REPLICAS
 * (comma-separated postgres:// servers streaming from BENCH_PG's) sends reads
 * to them: Sequelize's `replication` option. BENCH_SQLITE_FILE=<path> runs
 * SQLite on that file, set up for concurrent writers: WAL, a 5 s busy timeout
 * on each connection, `BEGIN IMMEDIATE` (run Node with UV_THREADPOOL_SIZE
 * above the concurrency: node-sqlite3 waits on a lock on a pool thread).
 *
 * `mem` (Linux): the process's resident memory before a query's runs, its peak
 * over them (the kernel's high-water mark, reset per query) and after them,
 * in MiB.
 */
import { readFileSync, writeFileSync } from "node:fs";
import Sequelize from "sequelize";
import { parse, validate, execute } from "graphql";
import { Ormize } from "@azerothian/ormize";
import { createSchema } from "@azerothian/gqlize";
import SequelizeAdapter from "@azerothian/ormize-adapter-sequelize";

type Json = any;

function definition(def: Json): Json {
  const dt: Json = (Sequelize as Json).DataTypes;
  const define: Json = {};
  for (const [field, spec] of Object.entries<Json>(def.define || {})) {
    define[field] = { ...spec, type: dt[spec.type] };
  }
  return { ...def, define };
}

/** VmRSS / VmHWM in MiB. */
function memory() {
  const status = readFileSync("/proc/self/status", "utf8");
  const kb = (k: string) => Number(new RegExp(`^${k}:\\s+(\\d+)`, "m").exec(status)?.[1] ?? 0);
  return { rss: kb("VmRSS") / 1024, hwm: kb("VmHWM") / 1024 };
}

/** Reset the peak (VmHWM) to the current RSS. */
function resetPeak() {
  try { writeFileSync("/proc/self/clear_refs", "5"); } catch { /* not Linux */ }
}

function stats(lat: number[], seconds: number, errors = 0) {
  lat.sort((a, b) => a - b);
  const q = (p: number) => lat[Math.min(lat.length - 1, Math.floor(lat.length * p))];
  return { ops: lat.length / seconds, p50_us: q(0.5), p99_us: q(0.99), n: lat.length, errors };
}

async function main() {
  const w = JSON.parse(readFileSync(process.argv[2], "utf8"));
  const orm: Json = new Ormize({});
  let dialect = "sqlite";
  // BENCH_SQLITE_FILE: a SQLite file (WAL) instead of an in-memory database
  // (Sequelize shares one connection among everything on `:memory:`,
  // transactions included, so concurrent transactions collide there)
  const file = process.env.BENCH_PG ? undefined : process.env.BENCH_SQLITE_FILE;
  let connection: Json = { dialect: "sqlite", storage: file || ":memory:", logging: false };
  // a deferred BEGIN takes the write lock only at its first write, so two
  // transactions that read first deadlock (SQLite fails one at once rather
  // than wait): take it up front
  if (file) connection.transactionType = "IMMEDIATE";
  let dropDb: (() => Promise<void>) | undefined;
  if (process.env.BENCH_PG) {
    dialect = "postgres";
    const url = new URL(process.env.BENCH_PG);
    const dbName = `bench_js_${process.pid}`;
    const admin = new (Sequelize as Json)(`${url.protocol}//${url.username}:${url.password}@${url.host}/postgres`, { logging: false });
    await admin.query(`CREATE DATABASE "${dbName}"`);
    dropDb = async () => {
      await admin.query(`DROP DATABASE IF EXISTS "${dbName}" WITH (FORCE)`);
      await admin.close();
    };
    connection = {
      dialect: "postgres", host: url.hostname, port: Number(url.port || 5432), database: dbName,
      username: decodeURIComponent(url.username), password: decodeURIComponent(url.password),
      logging: false, pool: { max: Number(process.env.BENCH_POOL || 10) },
    };
    const replicas = (process.env.BENCH_PG_REPLICAS || "").split(",").filter(Boolean);
    if (replicas.length) {
      dialect = "postgres+replicas";
      const server = (u: URL) => ({
        host: u.hostname, port: Number(u.port || 5432),
        username: decodeURIComponent(u.username), password: decodeURIComponent(u.password),
      });
      connection.replication = { write: server(url), read: replicas.map((r) => server(new URL(r))) };
    }
  }
  const adapter: Json = new SequelizeAdapter({}, connection);
  if (file) {
    // what a SQLite deployment sets: wait on a locked database (5 s, sqlx's
    // default) rather than fail, and WAL (readers beside a writer). Sequelize
    // opens a connection per transaction on a file, without running hooks:
    // configure each as it opens.
    const cm: Json = adapter.sequelize.connectionManager;
    const getConnection = cm.getConnection.bind(cm);
    const seen = new WeakSet<object>();
    cm.getConnection = async (options: Json) => {
      const conn: Json = await getConnection(options);
      if (!seen.has(conn)) {
        seen.add(conn);
        conn.configure("busyTimeout", 5000);
        await new Promise<void>((resolve, reject) =>
          conn.run("PRAGMA journal_mode = WAL", (err: unknown) => (err ? reject(err) : resolve())));
      }
      return conn;
    };
  }
  orm.registerAdapter(adapter, "sqlite");
  for (const def of w.definitions) await orm.addDefinition(definition(def));
  await orm.initialise();
  await orm.sync();
  for (let i = 1; i <= w.items; i++) {
    await orm.models.Item.create({ label: `item-${i}` });
  }
  for (let i = 1; i <= w.items; i++) {
    for (let j = 1; j <= w.tasksPerItem; j++) {
      await orm.models.Task.create({ name: `task-${i}-${j}`, done: j % 2 === 0, itemId: i });
    }
  }
  const schema = await createSchema(orm, {});
  // what a server does per request: parse, validate, execute
  // graphql-yoga's useParserCache + useValidationCache
  const documents = new Map<string, Json>();
  const exec = async (query: string): Promise<Json> => {
    let entry = documents.get(query);
    if (!entry) {
      const document = parse(query);
      entry = { document, errors: validate(schema, document) };
      documents.set(query, entry);
    }
    if (entry.errors.length) return { errors: entry.errors };
    return execute({ schema, document: entry.document, contextValue: { instance: orm } });
  };
  const run = async (query: string) => {
    const r: Json = await exec(query);
    if (r.errors) throw new Error(JSON.stringify(r.errors));
    return r;
  };

  // BENCH_ONLY=<name part>: matching operations only
  const only = process.env.BENCH_ONLY || "";
  for (const q of w.queries.filter((q: Json) => q.name.includes(only))) {
    resetPeak();
    const before = memory();
    const first = JSON.parse(JSON.stringify(await run(q.query)));
    for (let i = 0; i < w.warmup; i++) await run(q.query);
    // sequential: one request at a time
    const lat: number[] = [];
    let end = performance.now() + w.seconds * 1000;
    while (performance.now() < end) {
      const t = performance.now();
      await run(q.query);
      lat.push((performance.now() - t) * 1000);
    }
    const seq = stats(lat, w.seconds);
    // concurrent: `concurrency` requests in flight
    // (a failed request counts as an error, not a completed one)
    const clat: number[] = [];
    let errors = 0;
    let sample: Json;
    end = performance.now() + w.seconds * 1000;
    await Promise.all(Array.from({ length: w.concurrency }, async () => {
      while (performance.now() < end) {
        const t = performance.now();
        const r: Json = await exec(q.query);
        if (r.errors) { errors++; sample ??= r.errors[0]?.message; continue; }
        clat.push((performance.now() - t) * 1000);
      }
    }));
    const conc = { ...stats(clat, w.seconds, errors), ...(sample ? { sample } : {}) };
    const after = memory();
    // (the kernel's high-water mark trails the RSS by a few pages)
    const mem = { before_mb: before.rss, peak_mb: Math.max(after.hwm, before.rss, after.rss), after_mb: after.rss };
    process.stdout.write(JSON.stringify({ impl: "gqlize (js)", dialect, name: q.name, first, seq, conc, mem }) + "\n");
  }
  await orm.close?.();
  await dropDb?.();
}

main().catch((e) => {
  process.stderr.write(String(e?.stack || e) + "\n");
  process.exit(1);
});
