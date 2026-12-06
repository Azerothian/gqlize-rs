# gqlize mutation engine (Sequelize adapter, SQLite first)

Paths: **G** = `packages/gqlize/src`, **O** = `packages/ormize/src`,
**S** = `packages/ormize-adapter-sequelize/src`, **U** = `packages/utilize/src`,
**SQ** = Sequelize 6.37.8 `lib`. Scope, RLS, global filters and the read
cache are left out here; where they hook in is named.

## A. `Mutation.models.<Model>(...)`

- **A1** Type `[<Model>]` (nullable list, nullable items). Args, each present
  only when allowed and its input exists: `create: [<M>RequiredInput]`,
  `update: [<M>UpdateInput{where, limit, input}]`, `select: [<M>SelectInput]`,
  `delete: [<M>Filter]`, `restore: [<M>Filter]` (soft-deleting models),
  `apply`, `createCsv`/`updateCsv`/`deleteCsv`, `csv`. `Mutation.models`
  resolves to `{}` (G/graphql/resolvers/misc.ts:6-10).
- **A2** Fixed processing order whatever the argument order: `create`,
  `update`, `delete`, `restore`, `select`, then `createCsv`, `updateCsv`,
  `deleteCsv` (G/graphql/resolvers/mutation.ts:71-120). Entries of each list
  run strictly in sequence.
- **A3** Returns one flat array, concatenated in that order: per create entry
  at most one row (empty input adds nothing, C6); per update entry its matched
  rows in `findAll` order; per delete filter its deleted rows; per restore
  filter its restored rows; per select entry its found rows; CSV rows last. No
  de-duplication. Each top-level row then passes `definition.after(...)`
  (type `MUTATION_CREATE` for create, `MUTATION_UPDATE` for
  update/restore/select, `MUTATION_DELETE` for delete); a truthy `.override`
  replaces the row (G/graphql/utils/after.ts:5-27). Runs after the entry
  commits; nested rows get no `after`.
- **A4** Rows are the in-memory instances, never re-read. Create: processed
  input + JS defaults + JS timestamps + autoincrement id (no RETURNING on
  SQLite; DB defaults/triggers not reflected). Update: the instance after
  `update`. Delete: pre-delete values (soft delete: `deletedAt`/`updatedAt`
  set). Restore: `deletedAt = null`, new `updatedAt`. Nested belongsTo
  `set`/`create`/`remove` change the root instance's FK in place.
  Relationship fields below returned rows are fresh queries after commit.
- **A5** One transaction **per argument entry** (`create[i]`, `update[i]`,
  each delete filter, ...); nested writes join it. No request- or field-level
  transaction (O/engine/mutations.ts:89-129, O/engine/transactions.ts:79-97).
- **A6** A throw in an entry rolls that entry back. Earlier entries stay
  committed. The field errors: `{"errors":[{"message":<msg>,"locations":[..],
  "path":["models","<M>"]}],"data":{"models":{"<M>":null}}}` (earlier rows
  are not returned). Later entries/arguments of that field don't run; sibling
  fields still do.

## B. Input processing

- **B1** `processInputs` (O/engine/mutations.ts:135-198): keep `input[key]`
  for keys of `getFields` (attribute order) that are `!== undefined` and
  structurally writable (no meta, or `writable === true`, or neither PK nor FK
  — U/gate.ts:377-385); relationship and unknown keys drop. Then
  `definition.override[key].input(value, args, context, info, model)` may set
  keys. Then scope `set` (no-op without scopes).
- **B2** Field meta (S/introspection.ts:79-160): `allowNull` only when
  explicitly `true`; `foreignKey = !!references` (associations set it unless
  `constraints: false`); `autoPopulated = autoIncrement || defaultValue !==
  undefined || type._isChanged` — every DATE / DATEONLY column counts.
- **B3** Create input field required = `!(allowNull || autoPopulated)`;
  timestamps (DATE) are optional create inputs; PK/FK only with `writable`
  (typed `ID`). Update input: all optional.
- **B4** Global ids. Global keys: PK and FK fields without `ignoreGlobalKey`.
  Create decodes after `processInputs` via `replaceIdDeep` (string leaves under
  global-key fields). Update decodes top-level input global keys before
  `processInputs` (null → null; strings/numbers decoded; unrecognised kept
  as-is). Every `where`, nested too, decodes against the target model. The
  relay codec accepts `^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$`
  decoding to non-empty `type` and `id`; anything else passes through as a
  raw key (never an error — it just matches nothing). Wrong type:
  `GraphQLError` `gqlize: "<Model>.<field>" expects a "<Type>" id, but the id
  given is a "<Other>" id`, `extensions {code: "GLOBAL_ID_TYPE_MISMATCH",
  field, expected, received}`; `<Model>` is the root field's model even for
  nested filters (G/utils/decode-id.ts:40-53, G/manager.ts:316).

## C. create (O/engine/mutations.ts:349-398)

1. Open/join the transaction.
2. `processInputs` (B1).
3. Decode global ids (B4).
4. `definition.before({params, args, context, info, modelDefinition,
   type: MUTATION_CREATE})` must return the values.
5. `apply` transforms. Errors: `ormize: "<M>.<name>" is not exposed as an
   instance-method transform.`, `ormize: instance-method transform
   "<M>.<name>" is not allowed.`, `ormize: instance-method transform
   "<M>.<name>" is exposed but the model declares no such instance method.`
6. **Empty input** (no keys left): insert nothing, no nested writes, `[]`.
7. Insert (`Model.create`): `updatedAt` always now (client value overwritten),
   `createdAt` now only if falsy. Validation first: `notNull Violation:
   <Model>.<field> cannot be null` for `allowNull === false` columns
   (several joined with `",\n"`). INSERT every attribute with a defined value.
8. **Nested writes after the insert**, from the original raw input tree. A
   belongsTo `create`/`set` inserts the root with FK NULL, then UPDATEs it.
9. Scope re-check (no-op), return `[row]`.
10. A nested create runs the target's `before` itself (raw input) and again
    inside `processCreate`.

## D. update `{where, limit, input}` (O/engine/mutations.ts:400-468)

1. `input = args.input || {}`; decode global keys (B4).
2. `where` decoded; missing → `{}` = every row.
3. `definition.before(... MUTATION_UPDATE)`.
4. `findAll({where, limit})`, no ORDER BY (rowid order on SQLite); `limit`
   → `LIMIT n` (0 → none; null → no limit); paranoid excludes soft-deleted.
5. Per row (concurrently, results in findAll order): `processInputs` (with
   `model`), transforms, then `instance.update(values)` if non-empty: save only
   **changed** fields plus `updatedAt = now`; nothing changed → no SQL, no
   bump. `UPDATE t SET <changed>, updatedAt=? WHERE pk=?`.
6. Nested writes after all row writes, sequentially in row order.
7. Return the matched rows (possibly `[]`; no match is not an error).

## E. delete, restore, select

- **E1 delete** per filter: decode, `findAll` (no limit/order; paranoid skips
  deleted), then serially per row: `before(... MUTATION_DELETE)` (must return
  the row), `destroy()` (paranoid: `UPDATE SET deletedAt=?, updatedAt=? WHERE
  pk=?` if not yet deleted; else `DELETE FROM t WHERE pk=?`). `{}`/null deletes
  all. No match → `[]`.
- **E2 cascades** (hard delete, SQLite): Sequelize runs `PRAGMA
  FOREIGN_KEYS=ON`. hasMany/hasOne child FK: `ON DELETE SET NULL` if nullable
  else `CASCADE`; belongsTo: `SET NULL` if nullable else `NO ACTION`; `ON
  UPDATE CASCADE`. First-declared association wins. Injected FKs are nullable
  → usually SET NULL. Blocked: `SQLITE_CONSTRAINT: FOREIGN KEY constraint
  failed`.
- **E3 restore**: `findAll(paranoid: false, where AND deletedAt IS NOT NULL)`,
  per row `before(... MUTATION_UPDATE)` then `UPDATE SET deletedAt=NULL,
  updatedAt=now`. Errors (direct calls): `restore is not available for <M>:
  the model does not soft delete`, `restore is not supported by the adapter
  backing <M>`.
- **E4 select**: `findAll({where, limit})`, scalars in `input` ignored, per row
  nested writes; returns found rows.

## F. Nested relationship verbs (O/relationship-mutations.ts:491-591)

- **F0** Associations in registration order (not input key order); skipped if
  `!input[name]`. Verb order within one: `create`, `update`, `delete`,
  `remove`, `add`, `set`, `restore`, `select`. `create`/`update`/`delete`/`add`
  run when truthy; `remove`/`set`/`restore`/`select` when not null. Singular =
  belongsTo/hasOne. Every filter is id-decoded against the target. Parent's
  transaction.
- **F1 create**: target `before`, full `processCreate` (its own nested writes;
  no `apply`), then link — hasMany `UPDATE child SET fk=<parent key>,
  updatedAt=now WHERE pk IN (child)` (child inserted with FK NULL first);
  belongsTo: set parent FK, `UPDATE parent SET fk=?, updatedAt=? WHERE pk=?`
  (skipped if unchanged); hasOne: null the old child's FK, save the new child
  with `fk = parent`. Empty-input create links `undefined`. *Port
  difference (ormize 760ad2c):* a hasMany / hasOne child is inserted with
  `fk = parent` already (so a `NOT NULL` key passes validation; the link
  after only runs if a create hook moved it), and under a create a
  belongsTo target is created before its source, whose insert carries the
  target's key; gqlize fails both on a `NOT NULL` key.
- **F2 update** `{where, input}`: relationship getter (hasMany merges `fk =
  parent`; belongsTo `findOne` on `targetKey = parent.fk`); values =
  `processInputs(target, input, "update")`; quirk: with a target `before`, it
  is called with the RAW input; then per target `update` (D5) and nested
  writes. Undefined `input` throws a TypeError.
- **F3** Nested update never decodes global ids in input values.
- **F4 delete** per filter `f`: targets = getter(where f); per target: nested
  writes with the parent's whole input tree, target `before`, then
  `processDelete(target, f)` — a root delete of **every** target row matching
  `f`, not only related ones (if at least one related row matched).
- **F5 remove**: singular `true` → set FK null (belongsTo: parent; hasOne: old
  child), `false` nothing. hasMany per filter: `findAll(target, where)` over
  the whole table, then `UPDATE child SET fk=NULL, updatedAt=now WHERE
  fk=<parent> AND pk IN (rows)`. Never deletes.
- **F6 add** (hasMany): per filter `findAll` over the whole table, then
  `UPDATE child SET fk=<parent>, updatedAt=now WHERE pk IN (rows)` (steals
  rows from other parents).
- **F7 set**: singular → `findAll(where, LIMIT 1)`; belongsTo sets the parent
  FK to found or null; hasOne unlinks old, links new. hasMany: concatenate
  matches of every filter, then: children not in the set → `UPDATE SET
  fk=NULL, updatedAt=now WHERE pk IN (...)`; new ones → `UPDATE SET
  fk=<parent>, updatedAt=now WHERE pk IN (...)`. `set: []` unlinks all.
- **F8 restore**: getter with `paranoid: false` and `where`, keep rows with a
  truthy `deletedAt`, restore each (E3).
- **F9 select**: getter with `where`, per row nested writes, nothing written.
- **F10** belongsToMany: `ThroughInputError` checks, `'<Source>.<rel>': <msg>`.

## G. Serial execution

The graphql patch makes every selection set of a mutation operation run
serially: `mutation { models { A(...) B(...) } }` finishes A (with its whole
subtree) before B starts; B sees A's committed writes; separate transactions;
B still runs if A failed.

## H. Errors

- No match is never an error for update/delete/select/restore.
- `notNull Violation: <Model>.<field> cannot be null` (joined `",\n"`).
- Other SQLite constraint failures → `Validation error` (`UniqueConstraintError`).
- `SQLITE_CONSTRAINT: FOREIGN KEY constraint failed`.
- Other DB errors: the raw driver message.
- Scope: `Not permitted: '<op>' on '<M>' is out of scope for this principal.`
  (only with `onScopeMiss: "throw"`), `Not permitted: this '<op>' would leave a
  '<M>' row outside the scope this principal may reach.`

## I. Timestamps

- create: `createdAt` now unless the client gave a truthy value; `updatedAt`
  always now. SQLite storage `YYYY-MM-DD HH:MM:SS.SSS +00:00`.
- instance update: `updatedAt` now only when something changed; client
  `updatedAt` ignored, client `createdAt` written.
- bulk relationship writes set `updatedAt` on the affected children;
  belongsTo set/remove on the parent only when the FK changed; hasOne set on
  both children.
- soft delete sets `deletedAt` + `updatedAt`; restore `deletedAt = NULL` +
  `updatedAt`.
