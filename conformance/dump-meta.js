// Dump graphql-js's introspection types and specified directives as JSON.
const g = require("/src/examples/gqlize-basic/node_modules/graphql");
const tref = (t) => String(t);
const arg = (a) => ({
  name: a.name,
  description: a.description ?? null,
  type: tref(a.type),
  defaultValue: a.default !== undefined ? JSON.stringify(a.default.value !== undefined ? a.default.value : a.default.literal) : (a.defaultValue === undefined ? null : JSON.stringify(a.defaultValue)),
  deprecationReason: a.deprecationReason ?? null,
});
const types = g.introspectionTypes.map((t) => {
  const o = { name: t.name, description: t.description ?? null };
  if (g.isObjectType(t)) {
    o.kind = "OBJECT";
    o.fields = Object.values(t.getFields()).map((f) => ({
      name: f.name,
      description: f.description ?? null,
      args: f.args.map(arg),
      type: tref(f.type),
      deprecationReason: f.deprecationReason ?? null,
    }));
  } else if (g.isEnumType(t)) {
    o.kind = "ENUM";
    o.values = t.getValues().map((v) => ({ name: v.name, description: v.description ?? null, deprecationReason: v.deprecationReason ?? null }));
  }
  return o;
});
const directives = g.specifiedDirectives.map((d) => ({
  name: d.name,
  description: d.description ?? null,
  locations: d.locations,
  args: d.args.map(arg),
  isRepeatable: d.isRepeatable,
}));
const meta = {
  schemaField: { name: "__schema", description: g.SchemaMetaFieldDef.description, type: tref(g.SchemaMetaFieldDef.type), args: g.SchemaMetaFieldDef.args.map(arg) },
  typeField: { name: "__type", description: g.TypeMetaFieldDef.description, type: tref(g.TypeMetaFieldDef.type), args: g.TypeMetaFieldDef.args.map(arg) },
  typenameField: { name: "__typename", description: g.TypeNameMetaFieldDef.description, type: tref(g.TypeNameMetaFieldDef.type), args: [] },
  scalars: g.specifiedScalarTypes.map((s) => ({ name: s.name, description: s.description ?? null, specifiedByURL: s.specifiedByURL ?? null })),
};
process.stdout.write(JSON.stringify({ graphql: g.version, types, directives, meta }, null, 2) + "\n");
