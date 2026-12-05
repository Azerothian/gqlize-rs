/**
 * The gqlize reference harness: runs a gqlize-rs conformance fixture
 * through the real gqlize and prints the golden result as JSON.
 *
 *   regen.sh <fixture.json>...      (see README.md next to this file)
 *
 * A fixture is plain JSON, read by this harness and by the Rust tests alike:
 *
 *   {
 *     "definitions": [ gqlize Definition, with `type: "STRING"` (a Sequelize
 *                      DataTypes name) or `type: ["DECIMAL", 10, 2]` ],
 *     "ormize":      { Ormize constructor options },
 *     "schema":      { createSchema options (JSON-able only) },
 *     "permissions": { "role": "user", "rules": { role rules tree },
 *                      "options": { defaultDeny, defaults } }
 *                    (createRoleBasedPermissions; given to Ormize and
 *                    createSchema as `permission`),
 *     "seed":        [ { "model": "Item", "rows": [ { ... } ] } ],
 *     "cases":       [ { "name": "...", "query": "...", "variables": { },
 *                        "context": { merged into the GraphQL context,
 *                                     e.g. "user": { "id": 1 } } } ]
 *   }
 *
 * Cases run in order against one database, so a mutation case is seen by the
 * cases after it.
 *
 * Anywhere in a definition (and in `schema.extend`), `{ "$fn": "<js>" }` is a
 * function (its source is evaluated) and `{ "$type": "[Int!]" }` a GraphQL
 * type over the built-in scalars, so fixtures can declare methods, hooks and
 * operators. The Rust side reads the declarations and runs Rust closures.
 */
import { readFileSync } from "node:fs";
import { execSync } from "node:child_process";
import Sequelize from "sequelize";
import {
  graphql, printSchema, buildSchema, parse, validate,
  experimentalExecuteIncrementally, specifiedDirectives,
  GraphQLDeferDirective, GraphQLStreamDirective, GraphQLList, GraphQLNonNull,
  GraphQLString, GraphQLInt, GraphQLFloat, GraphQLBoolean, GraphQLID,
} from "graphql";
import { Ormize } from "@azerothian/ormize";
import { createSchema } from "@azerothian/gqlize";
import { snapshotSchema } from "@azerothian/gqlize/snapshot";
import * as gqlizeModule from "@azerothian/gqlize";
import { createRoleBasedPermissions } from "@azerothian/utilize";
import SequelizeAdapter from "@azerothian/ormize-adapter-sequelize";
import { BigIntType, DateType, IPType, JSONType, UploadType } from "@azerothian/graphql-types";

type Json = any;

// fixture functions (`$fn`) may use Sequelize's operators as `Op`
(globalThis as Json).Op = (Sequelize as Json).Op;
(globalThis as Json).Sequelize = Sequelize;
// and gqlize's exports (`gqlize.prefixIdCodec(...)`) as `gqlize`
(globalThis as Json).gqlize = gqlizeModule;

/** `"STRING"` → `Sequelize.STRING`; `["DECIMAL", 10, 2]` → `Sequelize.DECIMAL(10, 2)`. */
function dataType(t: Json): Json {
  const dt: Json = (Sequelize as Json).DataTypes;
  if (typeof t === "string") {
    if (!(t in dt)) throw new Error(`unknown Sequelize data type ${t}`);
    return dt[t];
  }
  if (Array.isArray(t)) {
    const [name, ...args] = t;
    if (!(name in dt)) throw new Error(`unknown Sequelize data type ${name}`);
    return dt[name](...args);
  }
  throw new Error(`bad type ${JSON.stringify(t)}`);
}

const SCALARS: Json = {
  String: GraphQLString, Int: GraphQLInt, Float: GraphQLFloat, Boolean: GraphQLBoolean, ID: GraphQLID,
  // gqlize's own scalars
  GQLTBigInt: BigIntType, GQLTDate: DateType, IP: IPType, GQLTJson: JSONType, GQLTUpload: UploadType,
};

/** `"[Int!]!"` → the graphql-js type. */
function gqlType(s: string): Json {
  s = s.trim();
  if (s.endsWith("!")) return new GraphQLNonNull(gqlType(s.slice(0, -1)));
  if (s.startsWith("[") && s.endsWith("]")) return new GraphQLList(gqlType(s.slice(1, -1)));
  if (!(s in SCALARS)) throw new Error(`$type: unknown type ${s}`);
  return SCALARS[s];
}

/** `{$fn}` → a function, `{$type}` → a GraphQL type, recursively. */
function revive(v: Json): Json {
  if (Array.isArray(v)) return v.map(revive);
  if (v && typeof v === "object") {
    if (typeof v.$fn === "string") return new Function(`return (${v.$fn});`)();
    if (typeof v.$type === "string") return gqlType(v.$type);
    const out: Json = {};
    for (const [k, x] of Object.entries(v)) out[k] = revive(x);
    return out;
  }
  return v;
}

function definition(def: Json): Json {
  const define: Json = {};
  for (const [field, spec] of Object.entries<Json>(def.define || {})) {
    define[field] = { ...revive(spec), type: dataType(spec.type) };
  }
  return { ...revive(def), define };
}

async function main() {
  const path = process.argv[2];
  const fixture = JSON.parse(readFileSync(path, "utf8"));

  // `sdlTypes`: named types (a OneOf input, say) `$type` may name
  if (fixture.sdlTypes) {
    const extra = buildSchema(fixture.sdlTypes, { assumeValidSDL: true });
    for (const [name, type] of Object.entries(extra.getTypeMap())) {
      if (!name.startsWith("__") && !(name in SCALARS)) SCALARS[name] = type;
    }
  }
  const permission = fixture.permissions
    ? createRoleBasedPermissions(fixture.permissions.role, fixture.permissions.rules, fixture.permissions.options || {})
    : undefined;
  const orm: Json = new Ormize({ ...revive(fixture.ormize || {}), ...(permission ? { permission } : {}) });
  // HARNESS_SQL=1 logs every statement Sequelize runs to stderr (debugging only)
  const logging = process.env.HARNESS_SQL ? (sql: string) => process.stderr.write(sql + "\n") : false;
  // HARNESS_DIALECT=postgres + HARNESS_PG=postgres://user:pass@host:port runs
  // the fixture in a fresh database of its own, dropped afterwards
  let dropDb: (() => Promise<void>) | undefined;
  let connection: Json = { dialect: "sqlite", storage: ":memory:", logging };
  if (process.env.HARNESS_DIALECT === "postgres") {
    const url = new URL(process.env.HARNESS_PG || "postgres://localhost:5432");
    const dbName = `gq_${path.replace(/^.*\//, "").replace(/\.json$/, "").replace(/[^a-z0-9_]/gi, "_")}_${process.pid}`;
    const admin = new (Sequelize as Json)(`${url.protocol}//${url.username}:${url.password}@${url.host}/postgres`, { logging: false });
    await admin.query(`CREATE DATABASE "${dbName}"`);
    dropDb = async () => {
      await admin.query(`DROP DATABASE IF EXISTS "${dbName}" WITH (FORCE)`);
      await admin.close();
    };
    connection = {
      dialect: "postgres", host: url.hostname, port: Number(url.port || 5432),
      database: dbName, username: decodeURIComponent(url.username), password: decodeURIComponent(url.password), logging,
    };
  }
  if (process.env.HARNESS_DIALECT === "mysql") {
    const url = new URL(process.env.HARNESS_MYSQL || "mysql://localhost:3306");
    const dbName = `gq_${path.replace(/^.*\//, "").replace(/\.json$/, "").replace(/[^a-z0-9_]/gi, "_")}_${process.pid}`;
    const base = { host: url.hostname, port: Number(url.port || 3306), username: decodeURIComponent(url.username), password: decodeURIComponent(url.password) };
    const admin = new (Sequelize as Json)({ dialect: "mysql", ...base, logging: false });
    await admin.query(`CREATE DATABASE \`${dbName}\``);
    dropDb = async () => {
      await admin.query(`DROP DATABASE IF EXISTS \`${dbName}\``);
      await admin.close();
    };
    connection = { dialect: "mysql", ...base, database: dbName, logging };
  }
  orm.registerAdapter(new SequelizeAdapter({}, connection), "sqlite");
  for (const def of fixture.definitions) {
    await orm.addDefinition(definition(def));
  }
  await orm.initialise();
  await orm.sync();
  for (const { model, rows } of fixture.seed || []) {
    for (const row of rows) {
      await orm.models[model].create(row);
    }
  }

  const schemaOptions: Json = { ...revive(fixture.schema || {}), ...(permission ? { permission } : {}) };
  // `incrementalDirectives`: @defer and @stream in the schema (graphql-js
  // leaves them out of `specifiedDirectives`)
  if (fixture.incrementalDirectives) {
    schemaOptions.root = {
      ...(schemaOptions.root || {}),
      directives: [...specifiedDirectives, GraphQLDeferDirective, GraphQLStreamDirective],
    };
  }
  const schema = await createSchema(orm, schemaOptions);
  const cases = [];
  for (const c of fixture.cases || []) {
    if (process.env.HARNESS_SQL) process.stderr.write(`-- case: ${c.name}\n`);
    if (c.incremental) {
      // experimentalExecuteIncrementally: the initial result, then each
      // subsequent payload as the async iterator yields it
      const document = parse(c.query);
      const errors = validate(schema, document);
      if (errors.length) {
        cases.push({ name: c.name, response: JSON.parse(JSON.stringify({ errors })) });
        continue;
      }
      const result: Json = await experimentalExecuteIncrementally({
        schema, document, variableValues: c.variables, operationName: c.operationName,
        contextValue: { instance: orm, ...(c.context || {}) },
      });
      if (!("initialResult" in result)) {
        cases.push({ name: c.name, response: JSON.parse(JSON.stringify(result)) });
        continue;
      }
      const subsequent = [];
      for await (const payload of result.subsequentResults) subsequent.push(payload);
      cases.push({ name: c.name, response: JSON.parse(JSON.stringify({ initial: result.initialResult, subsequent })) });
      continue;
    }
    let response: Json;
    try {
      response = await graphql({
      schema,
      source: c.query,
      variableValues: c.variables,
      operationName: c.operationName,
      contextValue: { instance: orm, ...(c.context || {}) },
      ...(c.hideSuggestions ? { hideSuggestions: true } : {}),
      ...(c.fragmentArguments ? { experimentalFragmentArguments: true } : {}),
    } as Json);
    } catch (e) {
      // graphql-js throws (rather than answering) on a misconfigured
      // execution, e.g. @defer in a schema run without incremental delivery
      response = { thrown: String((e as Error)?.message || e) };
    }
    cases.push({ name: c.name, response: JSON.parse(JSON.stringify(response)) });
  }

  let commit = "unknown";
  try {
    commit = execSync("git -C /src rev-parse HEAD").toString().trim();
  } catch { /* not a git checkout */ }
  // gqlize's own schema artifact (`snapshotSchema`, as `gqlize build` writes
  // it), SQLite runs only: the artifact does not depend on the database
  let artifact: Json = undefined;
  if (!process.env.HARNESS_DIALECT) {
    try {
      artifact = JSON.parse(JSON.stringify(snapshotSchema(schema, { scalars: SCALARS })));
    } catch (e) {
      artifact = { error: String((e as Error)?.message || e) };
    }
  }
  process.stdout.write(JSON.stringify({ gqlize: commit, sdl: printSchema(schema), artifact, cases }, null, 2) + "\n");
  await orm.close?.();
  await dropDb?.();
}

main().catch((e) => {
  process.stderr.write(String(e?.stack || e) + "\n");
  process.exit(1);
});
