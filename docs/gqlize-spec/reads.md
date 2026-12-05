# gqlize reads (connections, relationships, node, ids, values)

From the source at `1da6332` plus runs of `examples/gqlize-basic` (Sequelize
6.37.8, sqlite3 6.0.1 = SQLite 3.52.0, graphql 17.0.2, graphql-relay 0.10.2).
Roots: GQ = `packages/gqlize/src`, OR = `packages/ormize/src`, SQ =
`packages/ormize-adapter-sequelize/src`, UT = `packages/utilize/src`.

## 0. Child order of a JOIN-loaded hasMany

A root list selecting `tasks { edges ... }` without paging on `tasks` folds it
into the root query as `LEFT OUTER JOIN`, ordered by the root order only. The
child order is the database's plan: with `LIMIT 100` SQLite 3.52 uses an
automatic covering index on `(itemId, <other used columns in table order>,
rowid)`, so children come out by `(name, done, id)`; with `LIMIT` ≤ 43, or a
root filter on the PK, it scans in id order. Separate per-parent queries
(mutation results, `node`, `tasks(last: N)`) sort by `id`. **gqlize-rs copies
this**: it sends the same Sequelize-shaped JOIN (ormize's
`Reader::list_eager`) and orders each JOINed collection by the rows the
database returned, so SQLite and Postgres match gqlize's child order. Only
MySQL remains a deviation: InnoDB's plan for the JOIN changes between runs
(statistics, hash join or index lookup), so gqlize itself is not
deterministic there, and those cases compare unordered on MySQL
(`"compareOn": {"mysql": "unordered"}`).

## 1. Connections

- **Names**: `capitalize(prefix)+capitalize(target)+capitalize(suffix)`; root
  list = the model name; nested = `<Target><AssocType><Rel>` (`TaskHasManyTasks`).
- **Cursor**: `base64(JSON.stringify([connection, index]))`, `index` the
  absolute zero-based position in the whole ordered result (nested cursors
  restart per parent). Decoding: lenient base64, `JSON.parse`, an array whose
  `[0]` is a string and `[1]` an integer or a string `parseInt` accepts; extra
  elements ignored; negatives accepted.
- **Errors** (no extensions): undecodable → `Invalid cursor`; another
  connection's cursor → `` Cursor does not belong to the <name> connection ``
  (only `after || before` is checked).
- **Page size** `clampPageSize(v)`: `parseInt`; not finite or `<= 0` → 100;
  else `min(n, 1000)`. Root `limit = clamp(first ?? last)`.
- **Root offset**: `after` → `index + 1`; `before` → `max(0, index -
  clamp(first ?? last))` and `limit = min(limit, before.index)`; `last`
  without `after`/`before` → count first, `offset = max(0, total - limit)`.
- **Count only**: no `edges` selected → no rows fetched, a COUNT, edges `[]`.
- **total**: count of root rows matching `where` (and required-include
  filters). Quirk: the separate COUNT (count-only, the `last` pre-count, the
  empty-page fallback) counts joined child rows when a hasMany include is
  required.
- **pageInfo** `pageOffset`: `after` → `index + 1`; `before` → `max(0, idx -
  min(clamp(first ?? last), idx))`; `last != null && !after` → `max(0, total -
  clamp(last))`; else 0. Edge `i` has index `i + pageOffset`. No edges → both
  flags false, cursors null; else `hasPreviousPage = firstIndex > 0`,
  `hasNextPage = lastIndex < total - 1`. (`first: 2, last: 1` overshoots:
  indices 5, 6 of 6.)

| args (6 rows) | LIMIT | indices | prev/next |
| --- | --- | --- | --- |
| none | 100 | 0–5 | F/F |
| `first:2` | 2 | 0,1 | F/T |
| `last:2` | count; `4, 2` | 4,5 | T/F |
| `after:i1, first:2` | `2, 2` | 2,3 | T/T |
| `before:i4, last:2` | `2, 2` | 2,3 | T/T |
| `before:i1, last:2` | `0, 1` | 0 | F/T |
| `before:i4` | `0, 4` | 0–3 | F/T |
| `after:i10` | `11, 100` | none | F/F |

### Nested hasMany (`buildIncludeMapFromSelection`)

Only root lists eager-load (auto-include); `node`, mutation results and
deeper nested lists resolve per parent.

- `countOnly` (no `edges`) and not `required` → per-parent count.
- `paginated` = any of first/last/after/before; `isLastOnly` = `last > 0`
  alone. `separate = hasMany && !required && ((paginated && !isLastOnly) ||
  separate === true)`.
- `paginated && !separate && !required` → per-parent query.
- Eager-loaded (joined or separate): limit `clamp(first ?? last)` if set,
  else 100 when separate; offset from `after` / `before` as for the root. A
  joined load with `first`/`last` is sliced in memory. `total` = number of
  loaded rows **unless `first` or `last` is set**, then `count(target WHERE fk
  = parent AND where)` — so `tasks(after: c)` reports the page length.
- Per-parent: `WHERE fk = ? ORDER BY <orderBy>, pk LIMIT off, n`; `total` =
  that parent's filtered count; `last` alone counts first.

## 2. Ordering

`orderBy` values `<field>ASC|DESC`; ORDER BY the list in order, then the PK
`ASC` unless the last entry's column is the PK. On a joined nested hasMany,
`orderBy` is hoisted after the root order with no PK tiebreaker; separate and
per-parent loads get their own order plus the PK.

## 3. Relationships

- belongsTo: eager LEFT JOIN on root lists; otherwise `SELECT ... WHERE pk =
  fk`; a null FK is null without a query.
- A plan that fails to build (e.g. an id mismatch in a nested where) is
  dropped; relations then resolve per parent (and the nested field errors).

## 4. `required` / `include`

- Root `required` is ignored.
- `tasks(required: true)` on a root list: parents without a match (under the
  nested `where`) drop; `total` counts matching parents. Not on a root list
  (node, mutation result): no effect.
- `item(required: true)` on a root list: INNER JOIN (parents with no item
  drop). Otherwise ignored.
- `include` merges with the selection plan: `required = a || b`, `separate =
  a || b`, `where = {and: [a, b]}`, the selection's `orderBy` wins. Sequelize
  defaults `required` to `!!where` and the where is always at least `{}`, so an
  explicit `include` entry **is required (filters parents) unless
  `required: false`** or the relation is also selected with `edges` (the
  selection sets `required: false`). `separate: true` → a batched query, no
  parent filter. Nested `include` → nested join.

## 5. `node(id:)`

Decode with the id codec; malformed, unknown type, denied model, no PK, or no
row → `null` (never an error). Fetch `WHERE pk = '<id>' LIMIT 1`.

## 6. Global ids

- Output: every PK/FK is `base64(<Type>:<value>)`, `<Type>` the FK target or
  the model; a null (or `""`) value → `null`.
- In `where`: see `filters.md` §3. Mismatch errors the field before any query
  (`data: {"models": {"Task": null}}`); in a nested where the plan is dropped
  and each parent's nested field errors at its own path.
- graphql puts `errors` before `data`.

## 7. Output values (SQLite)

| type | GraphQL | output |
| --- | --- | --- |
| BOOLEAN | Boolean | 1/0 → true/false |
| DATE | GQLTDate | `toISOString()`: `2026-12-05T01:02:03.456Z` |
| DATEONLY, TIME, UUID, STRING, TEXT, CHAR | String | as stored |
| DECIMAL, BIGINT | String | SQLite returns a number → `String(n)` (`"10.50"` → `"10.5"`); Postgres returns exact strings |
| INTEGER... | Int | number |
| FLOAT, DOUBLE, REAL | Float | number |
| JSON | GQLTJson | parsed JSON |
| ENUM | `<Model><Field>Enum` | the sanitised member name |
