# gqlize `where` filters (Sequelize adapter)

Read from the source at `1da6332` (paths under `packages/`). [tested] = pinned
by `gqlize/__tests__/where-operators.test.ts`; [derived] = traced through
Sequelize 6.37.8, untested upstream.

## Pipeline

- The argument is `GQLTQuery<Model>Where`: one `GQLTQuery<Model>Where<field>`
  per exposed field (PK/FK typed `ID`), then `or`, `and` (`[GQLTQuery<Model>Where]`),
  then isolated `whereOperators`.
- graphql coercion: keys in **schema order** (fields, `or`, `and`, isolated;
  inside a field the operator order of the type), a scalar for a list type
  becomes a one-element list, an `ID` literal `5` becomes `"5"`.
- `where: null` / missing / `{}`: no client condition.
- Global ids decode first (§3), then `iLike` lowering and the Postgres-only
  check (§1), then Op mapping, then `whereOperators` expanders (§4).

## 1. Operators

| op | SQLite | Postgres | `null` |
| --- | --- | --- | --- |
| eq | `C = v` | | `C IS NULL` |
| ne | `C != v` | | `C IS NOT NULL` |
| gt / gte / lt / lte | `>`, `>=`, `<`, `<=` | | `C > NULL` (nothing) |
| not | `null` → `IS NOT NULL`; `true`/`false` → `IS NOT 1` / `IS NOT 0`; else rewritten to `!=` | `IS NOT true` | `IS NOT NULL` [tested] |
| is | `C IS v` | `IS 'x'` is a PG syntax error | `IS NULL` [tested] |
| like / notLike | `LIKE v` / `NOT LIKE v` | | `LIKE NULL` |
| iLike / notILike | lowered to `LIKE` / `NOT LIKE` on every non-postgres dialect | `ILIKE` / `NOT ILIKE` | (all-null quirk, below) |
| startsWith / endsWith / substring | `LIKE 'v%'`, `'%v'`, `'%v%'` — **no escaping**, `%`/`_` stay wildcards, no ESCAPE clause | | `LIKE 'null%'` (stringified) |
| in | `IN (a, b)`; `[]` → `IN (NULL)` (nothing) | | TypeError |
| notIn | `NOT IN (a, b)`; `[]` → condition dropped | | TypeError |
| between / notBetween | only `[0]` and `[1]` read; missing → `NULL` | | TypeError |
| contains, contained, overlap, adjacent, strictLeft, strictRight, noExtendRight, noExtendLeft (and the opt-in regex ops) | `Error: gqlize: the "<op>" operator requires the postgres dialect` [tested] | `@>`, `<@`, `&&`, `-\|-`, `<<`, `>>`, `&<`, `&>` (regex: `~`, `!~`, `~*`, `!~*`) | |

- SQLite `LIKE` is ASCII case-insensitive; Postgres `LIKE` case-sensitive.
- Values are inlined literals: strings quoted, booleans `1`/`0` (SQLite) or
  `true`/`false`, dates `'YYYY-MM-DD HH:mm:ss.SSS +00:00'`, decoded ids are
  strings (`C = '5'`).
- Quirks [derived]: `like` + `iLike` in one object on non-postgres keeps only
  `iLike`'s value; an operator object whose values are all `null` skips the
  dialect pass (raw driver errors such as `near "ILIKE": syntax error`).

## 2. Combination

- Several operators on one field: `(C op1 v1 AND C op2 v2)`, schema order.
- Several fields: AND, no outer parens; operator keys (`or`/`and` groups)
  render before field keys.
- `and` / `or`: each element's keys AND-ed (parenthesised when two or more);
  empty elements dropped; result wrapped in parens. Nothing left: `and` is
  omitted (everything), `or` renders `0 = 1` (nothing). So `or: []` matches
  nothing and `and: []` everything.
- `field: null` → `C IS NULL`. `and: null` / `or: null` crash (TypeError).
  `field: {}` → `Invalid value {}`.
- Paranoid models: `deletedAt IS NULL AND (<client>)`; `deleted: INCLUDE`
  drops it; `deleted: ONLY` → `<client> AND deletedAt IS NOT NULL`.
- Scope / global / engine-required filters wrap as `{and: [client, other]}`.

## 3. Id fields

- Global keys: `primaryKey || foreignKey`, not `ignoreGlobalKey`; expected
  type `foreignTarget || model`.
- Under a global key (at any depth, under `and`/`or` too) every string leaf is
  decoded — every operator, every list element. Numbers and null untouched.
- Root where decodes against the root model; `include[].where` and nested
  connection args against their target model.
- Relay codec: a value not matching
  `^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$`, or
  decoding to an empty type or id, passes through raw (never an error).
- Mismatch: `GraphQLError` `gqlize: "<Def>.<field>" expects a "<Expected>" id,
  but the id given is a "<Received>" id`, `extensions {code:
  "GLOBAL_ID_TYPE_MISMATCH", field: "<Def>.<field>", expected, received}`;
  `<Def>` is the model whose where is decoded. A root `where` mismatch errors
  the whole list field before any query.

## 4. Relationships, `whereOperators`, computed filters

- Clients cannot filter on relationships in `where` (no such input fields);
  quantifier filters (`some` / `none` / `every` / `is` / `isNot`) exist only for
  scope and engine filters: `pk IN (SELECT ... WHERE [NOT] EXISTS (...))`.
- `definition.whereOperators` (isolated fields, type `whereOperatorTypes[k]`
  or `Boolean`): handler `(memo, options, value)` returns a fragment merged
  into the where.
- Computed filters from `expose.instanceMethods.query[m].where`: `"column"`
  borrows that column's type and expands to `{column: value}`; the object form
  `{type, operators, resolve}`.

## 5. `include[].where`

- Same pipeline as the root where; goes into the JOIN `ON` (paranoid targets
  add `deletedAt IS NULL` there), or the WHERE of the batched query on the
  `separate` path.
- `required: true` → `INNER JOIN` (parents without a match drop); under the
  root LIMIT with a hasMany include Sequelize uses a correlated
  `(SELECT ... WHERE (<include where> AND <join>) LIMIT 1) IS NOT NULL` filter
  on the root subquery.
- An explicit include and a selection field on the same relation merge wheres
  as `{and: [explicit, selection]}`.

## 6. Validation

Unknown fields/operators and wrong value types are GraphQL validation errors
(graphql 17 wording, e.g. `Expected value of type "GQLTQueryProbeWherelabel"
not to include unknown field "foo", found: {...}.`). After validation: the
dialect error, the id mismatch, TypeErrors for null list operators, raw driver
errors. Only the id mismatch carries `extensions.code`.
