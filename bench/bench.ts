/**
 * The JS side of the gqlize vs gqlize-rs benchmark: the real gqlize
 * (Sequelize adapter, graphql-js), in process, no HTTP. Parsed and validated
 * documents are cached by source, as graphql-yoga (gqlize's server) does by
 * default and as gqlize-rs's executor does.
 *
 *   bench/run.sh            (runs this and examples/bench.rs, prints a table)
 *
 * Prints one JSON line per query: { impl, dialect, name, first, seq, conc }.
 * BENCH_PG=postgres://user:pass@host:port runs on Postgres (a database of its
 * own, dropped afterwards); otherwise SQLite in memory.
 */
import { readFileSync } from "node:fs";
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

function stats(lat: number[], seconds: number, errors = 0) {
  lat.sort((a, b) => a - b);
  const q = (p: number) => lat[Math.min(lat.length - 1, Math.floor(lat.length * p))];
  return { ops: lat.length / seconds, p50_us: q(0.5), p99_us: q(0.99), n: lat.length, errors };
}

async function main() {
  const w = JSON.parse(readFileSync(process.argv[2], "utf8"));
  const orm: Json = new Ormize({});
  let dialect = "sqlite";
  let connection: Json = { dialect: "sqlite", storage: ":memory:", logging: false };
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
  }
  orm.registerAdapter(new SequelizeAdapter({}, connection), "sqlite");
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

  for (const q of w.queries) {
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
    process.stdout.write(JSON.stringify({ impl: "gqlize (js)", dialect, name: q.name, first, seq, conc }) + "\n");
  }
  await orm.close?.();
  await dropDb?.();
}

main().catch((e) => {
  process.stderr.write(String(e?.stack || e) + "\n");
  process.exit(1);
});
