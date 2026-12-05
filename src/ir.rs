//! The schema as data, and a port of graphql-js's `printSchema`.
//!
//! gqlize's wire contract includes the printed SDL, so it is reproduced
//! exactly: types appear in the order graphql-js collects them (depth first
//! from the root types, a field's type before its arguments), and descriptions
//! print as graphql-js prints block strings.

use indexmap::IndexMap;

/// A type reference: `Name`, `[T]`, `T!`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeRef {
    Named(String),
    List(Box<TypeRef>),
    NonNull(Box<TypeRef>),
}

impl TypeRef {
    pub fn named(name: impl Into<String>) -> Self {
        TypeRef::Named(name.into())
    }
    pub fn list(self) -> Self {
        TypeRef::List(Box::new(self))
    }
    pub fn non_null(self) -> Self {
        TypeRef::NonNull(Box::new(self))
    }
    pub fn named_type(&self) -> &str {
        match self {
            TypeRef::Named(n) => n,
            TypeRef::List(t) | TypeRef::NonNull(t) => t.named_type(),
        }
    }
}

impl std::fmt::Display for TypeRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TypeRef::Named(n) => f.write_str(n),
            TypeRef::List(t) => write!(f, "[{t}]"),
            TypeRef::NonNull(t) => write!(f, "{t}!"),
        }
    }
}

/// An argument or input field.
#[derive(Debug, Clone)]
pub struct InputValue {
    pub name: String,
    pub description: Option<String>,
    pub ty: TypeRef,
    pub deprecation: Option<String>,
    /// The default value as a GraphQL literal (`false`, `"No longer supported"`).
    pub default: Option<String>,
}

impl InputValue {
    pub fn new(name: impl Into<String>, ty: TypeRef) -> Self {
        InputValue {
            name: name.into(),
            description: None,
            ty,
            deprecation: None,
            default: None,
        }
    }
    pub fn desc(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    pub fn maybe_desc(mut self, d: Option<String>) -> Self {
        self.description = d;
        self
    }
}

/// An output field, with what resolves it.
#[derive(Debug, Clone)]
pub struct Field<R> {
    pub name: String,
    pub description: Option<String>,
    pub args: Vec<InputValue>,
    pub ty: TypeRef,
    pub deprecation: Option<String>,
    pub resolve: R,
}

#[derive(Debug, Clone)]
pub struct EnumValue {
    pub name: String,
    pub description: Option<String>,
    pub deprecation: Option<String>,
    /// The internal value when it is not the name (graphql-js `value`):
    /// `["name", "ASC"]` for an order-by value, the raw value of a
    /// sanitized ENUM value. Carried by schema artifacts.
    pub value: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub enum TypeDef<R> {
    Object {
        name: String,
        description: Option<String>,
        interfaces: Vec<String>,
        fields: Vec<Field<R>>,
    },
    Interface {
        name: String,
        description: Option<String>,
        fields: Vec<Field<R>>,
    },
    Input {
        name: String,
        description: Option<String>,
        fields: Vec<InputValue>,
        /// graphql-js `isOneOf` (`@oneOf`): exactly one field, non-null.
        one_of: bool,
    },
    Enum {
        name: String,
        description: Option<String>,
        values: Vec<EnumValue>,
    },
    Scalar {
        name: String,
        description: Option<String>,
    },
}

impl<R> TypeDef<R> {
    pub fn name(&self) -> &str {
        match self {
            TypeDef::Object { name, .. }
            | TypeDef::Interface { name, .. }
            | TypeDef::Input { name, .. }
            | TypeDef::Enum { name, .. }
            | TypeDef::Scalar { name, .. } => name,
        }
    }
}

/// A directive definition.
#[derive(Debug, Clone)]
pub struct DirectiveDef {
    pub name: String,
    pub description: Option<String>,
    pub locations: Vec<String>,
    pub args: Vec<InputValue>,
    pub repeatable: bool,
}

impl DirectiveDef {
    /// graphql-js's `GraphQLDeferDirective` (experimental: a schema with it
    /// runs through [`crate::exec::Executor::execute_incrementally`]).
    pub fn defer() -> Self {
        DirectiveDef {
            name: "defer".into(),
            description: Some(
                "Directs the executor to defer this fragment when the `if` argument is true or undefined.".into(),
            ),
            locations: vec!["FRAGMENT_SPREAD".into(), "INLINE_FRAGMENT".into()],
            args: vec![
                InputValue {
                    default: Some("true".into()),
                    ..InputValue::new("if", TypeRef::named("Boolean").non_null())
                        .desc("Deferred when true or undefined.")
                },
                InputValue::new("label", TypeRef::named("String")).desc("Unique name"),
            ],
            repeatable: false,
        }
    }

    /// graphql-js's `GraphQLStreamDirective` (experimental, as [`Self::defer`]).
    pub fn stream() -> Self {
        DirectiveDef {
            name: "stream".into(),
            description: Some(
                "Directs the executor to stream plural fields when the `if` argument is true or undefined.".into(),
            ),
            locations: vec!["FIELD".into()],
            args: vec![
                InputValue {
                    default: Some("0".into()),
                    ..InputValue::new("initialCount", TypeRef::named("Int").non_null())
                        .desc("Number of items to return immediately")
                },
                InputValue {
                    default: Some("true".into()),
                    ..InputValue::new("if", TypeRef::named("Boolean").non_null())
                        .desc("Stream when true or undefined.")
                },
                InputValue::new("label", TypeRef::named("String")).desc("Unique name"),
            ],
            repeatable: false,
        }
    }
}

/// A whole schema: the roots, every named type (including built-in scalars
/// and introspection types, which the printer leaves out), and directives.
#[derive(Debug, Clone)]
pub struct SchemaIr<R> {
    /// The run-time options the schema was built with (permission, codecs,
    /// CSV limits): what [`crate::exec::Executor::new`] runs its engine under.
    pub runtime: crate::schema::Runtime,
    /// The schema's own description (gqlize `options.root.description`).
    pub description: Option<String>,
    pub query: String,
    pub mutation: Option<String>,
    pub subscription: Option<String>,
    /// Types the schema holds whether or not a root reaches them (graphql-js
    /// `types`; gqlize `options.root.types`).
    pub orphans: Vec<String>,
    pub types: TypeMap<R>,
    pub directives: Vec<DirectiveDef>,
}

/// The schema's named types, by name. Looked up for every field executed,
/// so hashed with FxHash rather than SipHash (names are not attacker-chosen
/// keys: the map is built from the schema and never grows at run time).
pub type TypeMap<R> = IndexMap<String, TypeDef<R>, rustc_hash::FxBuildHasher>;

const BUILTIN_SCALARS: &[&str] = &["String", "Int", "Float", "Boolean", "ID"];

impl<R> SchemaIr<R> {
    /// Named types in graphql-js's collection order, built-in scalars left out.
    pub fn ordered_types(&self) -> Vec<&TypeDef<R>> {
        self.type_order()
            .keys()
            .filter(|n| !BUILTIN_SCALARS.contains(n) && !n.starts_with("__"))
            .filter_map(|n| self.types.get(*n))
            .collect()
    }

    /// graphql-js `lexicographicSortSchema`: every type, field, argument,
    /// input field, enum value and interface in natural order, and the
    /// types printed in that order.
    pub fn sorted(&self) -> Self
    where
        R: Clone,
    {
        use crate::gql::validate::suggest::natural_compare;
        let mut types: Vec<TypeDef<R>> = self.types.values().cloned().collect();
        for t in types.iter_mut() {
            match t {
                TypeDef::Object {
                    interfaces, fields, ..
                } => {
                    interfaces.sort_by(|a, b| natural_compare(a, b));
                    fields.sort_by(|a, b| natural_compare(&a.name, &b.name));
                    for f in fields.iter_mut() {
                        f.args.sort_by(|a, b| natural_compare(&a.name, &b.name));
                    }
                }
                TypeDef::Interface { fields, .. } => {
                    fields.sort_by(|a, b| natural_compare(&a.name, &b.name));
                    for f in fields.iter_mut() {
                        f.args.sort_by(|a, b| natural_compare(&a.name, &b.name));
                    }
                }
                TypeDef::Input { fields, .. } => {
                    fields.sort_by(|a, b| natural_compare(&a.name, &b.name))
                }
                TypeDef::Enum { values, .. } => {
                    values.sort_by(|a, b| natural_compare(&a.name, &b.name))
                }
                TypeDef::Scalar { .. } => {}
            }
        }
        types.sort_by(|a, b| natural_compare(a.name(), b.name()));
        SchemaIr {
            runtime: self.runtime.clone(),
            description: self.description.clone(),
            query: self.query.clone(),
            mutation: self.mutation.clone(),
            subscription: self.subscription.clone(),
            orphans: types.iter().map(|t| t.name().to_string()).collect(),
            types: types
                .into_iter()
                .map(|t| (t.name().to_string(), t))
                .collect(),
            directives: self.directives.clone(),
        }
    }

    /// The `GraphQLSchema` constructor's collection: the orphan types (each
    /// moved to the end and walked), then the query, mutation and
    /// subscription roots.
    pub fn type_order(&self) -> IndexMap<&str, ()> {
        let mut seen: IndexMap<&str, ()> = self.orphans.iter().map(|o| (o.as_str(), ())).collect();
        for o in &self.orphans {
            seen.shift_remove(o.as_str());
            self.collect(o, &mut seen);
        }
        let roots = std::iter::once(self.query.as_str())
            .chain(self.mutation.as_deref())
            .chain(self.subscription.as_deref());
        for root in roots {
            self.collect(root, &mut seen);
        }
        for d in &self.directives {
            for a in &d.args {
                self.collect(a.ty.named_type(), &mut seen);
            }
        }
        seen
    }

    fn collect<'a>(&'a self, name: &'a str, seen: &mut IndexMap<&'a str, ()>) {
        if seen.contains_key(name) {
            return;
        }
        seen.insert(name, ());
        match self.types.get(name) {
            Some(TypeDef::Object {
                interfaces, fields, ..
            }) => {
                for i in interfaces {
                    self.collect(i, seen);
                }
                for f in fields {
                    self.collect(f.ty.named_type(), seen);
                    for a in &f.args {
                        self.collect(a.ty.named_type(), seen);
                    }
                }
            }
            Some(TypeDef::Interface { fields, .. }) => {
                for f in fields {
                    self.collect(f.ty.named_type(), seen);
                    for a in &f.args {
                        self.collect(a.ty.named_type(), seen);
                    }
                }
            }
            Some(TypeDef::Input { fields, .. }) => {
                for f in fields {
                    self.collect(f.ty.named_type(), seen);
                }
            }
            _ => {}
        }
    }

    /// The SDL, exactly as graphql-js's `printSchema` prints it.
    pub fn sdl(&self) -> String {
        let mut parts = Vec::new();
        let default_roots = self.query == "Query"
            && self.mutation.as_deref().is_none_or(|m| m == "Mutation")
            && self
                .subscription
                .as_deref()
                .is_none_or(|m| m == "Subscription");
        if !default_roots || self.description.is_some() {
            let mut s = print_description(self.description.as_deref(), "", true);
            s.push_str("schema {\n");
            s.push_str(&format!("  query: {}\n", self.query));
            if let Some(m) = &self.mutation {
                s.push_str(&format!("  mutation: {m}\n"));
            }
            if let Some(m) = &self.subscription {
                s.push_str(&format!("  subscription: {m}\n"));
            }
            s.push('}');
            parts.push(s);
        }
        for d in self
            .directives
            .iter()
            .filter(|d| !is_specified_directive(&d.name))
        {
            parts.push(print_directive(d));
        }
        for t in self.ordered_types() {
            parts.push(print_type(t));
        }
        parts.join("\n\n")
    }
}

/// graphql-js `isSpecifiedDirective`.
pub fn is_specified_directive(name: &str) -> bool {
    matches!(
        name,
        "include" | "skip" | "deprecated" | "specifiedBy" | "oneOf"
    )
}

/// graphql-js `printDirective`.
fn print_directive(d: &DirectiveDef) -> String {
    format!(
        "{}directive @{}{}{} on {}",
        print_description(d.description.as_deref(), "", true),
        d.name,
        print_args(&d.args, ""),
        if d.repeatable { " repeatable" } else { "" },
        d.locations.join(" | ")
    )
}

fn print_type<R>(t: &TypeDef<R>) -> String {
    match t {
        TypeDef::Scalar { name, description } => {
            format!(
                "{}scalar {name}",
                print_description(description.as_deref(), "", true)
            )
        }
        TypeDef::Object {
            name,
            description,
            interfaces,
            fields,
        } => {
            let implements = if interfaces.is_empty() {
                String::new()
            } else {
                format!(" implements {}", interfaces.join(" & "))
            };
            format!(
                "{}type {name}{implements}{}",
                print_description(description.as_deref(), "", true),
                print_fields(fields)
            )
        }
        TypeDef::Interface {
            name,
            description,
            fields,
        } => format!(
            "{}interface {name}{}",
            print_description(description.as_deref(), "", true),
            print_fields(fields)
        ),
        TypeDef::Input {
            name,
            description,
            fields,
            one_of,
        } => {
            let items: Vec<String> = fields
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    format!(
                        "{}  {}",
                        print_description(f.description.as_deref(), "  ", i == 0),
                        print_input_value(f)
                    )
                })
                .collect();
            format!(
                "{}input {name}{}{}",
                print_description(description.as_deref(), "", true),
                if *one_of { " @oneOf" } else { "" },
                print_block(&items)
            )
        }
        TypeDef::Enum {
            name,
            description,
            values,
        } => {
            let items: Vec<String> = values
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    format!(
                        "{}  {}{}",
                        print_description(v.description.as_deref(), "  ", i == 0),
                        v.name,
                        print_deprecated(v.deprecation.as_deref())
                    )
                })
                .collect();
            format!(
                "{}enum {name}{}",
                print_description(description.as_deref(), "", true),
                print_block(&items)
            )
        }
    }
}

fn print_fields<R>(fields: &[Field<R>]) -> String {
    let items: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            format!(
                "{}  {}{}: {}{}",
                print_description(f.description.as_deref(), "  ", i == 0),
                f.name,
                print_args(&f.args, "  "),
                f.ty,
                print_deprecated(f.deprecation.as_deref())
            )
        })
        .collect();
    print_block(&items)
}

fn print_block(items: &[String]) -> String {
    if items.is_empty() {
        String::new()
    } else {
        format!(" {{\n{}\n}}", items.join("\n"))
    }
}

fn print_args(args: &[InputValue], indentation: &str) -> String {
    if args.is_empty() {
        return String::new();
    }
    if args.iter().all(|a| a.description.is_none()) {
        let inner: Vec<String> = args.iter().map(print_input_value).collect();
        return format!("({})", inner.join(", "));
    }
    let inner: Vec<String> = args
        .iter()
        .enumerate()
        .map(|(i, a)| {
            format!(
                "{}  {indentation}{}",
                print_description(
                    a.description.as_deref(),
                    &format!("  {indentation}"),
                    i == 0
                ),
                print_input_value(a)
            )
        })
        .collect();
    format!("(\n{}\n{indentation})", inner.join("\n"))
}

fn print_input_value(v: &InputValue) -> String {
    let default = v
        .default
        .as_ref()
        .map(|d| format!(" = {d}"))
        .unwrap_or_default();
    format!(
        "{}: {}{default}{}",
        v.name,
        v.ty,
        print_deprecated(v.deprecation.as_deref())
    )
}

const DEFAULT_DEPRECATION_REASON: &str = "No longer supported";

fn print_deprecated(reason: Option<&str>) -> String {
    match reason {
        None => String::new(),
        Some(r) if r == DEFAULT_DEPRECATION_REASON => " @deprecated".into(),
        Some(r) => format!(" @deprecated(reason: {})", print_string(r)),
    }
}

fn print_description(description: Option<&str>, indentation: &str, first_in_block: bool) -> String {
    let Some(d) = description else {
        return String::new();
    };
    let block = if is_printable_as_block_string(d) {
        print_block_string(d)
    } else {
        print_string(d)
    };
    let prefix = if !indentation.is_empty() && !first_in_block {
        format!("\n{indentation}")
    } else {
        indentation.to_string()
    };
    format!(
        "{prefix}{}\n",
        block.replace('\n', &format!("\n{indentation}"))
    )
}

/// graphql-js `isPrintableAsBlockString`.
fn is_printable_as_block_string(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    let mut is_empty_line = true;
    let mut has_indent = false;
    let mut has_common_indent = true;
    let mut seen_non_empty_line = false;
    for c in value.chars() {
        match c as u32 {
            0x00..=0x08 | 0x0b | 0x0c | 0x0e | 0x0f | 0x0d => return false,
            0x0a => {
                if is_empty_line && !seen_non_empty_line {
                    return false;
                }
                seen_non_empty_line = true;
                is_empty_line = true;
                has_indent = false;
            }
            0x09 | 0x20 => {
                has_indent = has_indent || is_empty_line;
            }
            _ => {
                has_common_indent = has_common_indent && has_indent;
                is_empty_line = false;
            }
        }
    }
    if is_empty_line {
        return false;
    }
    if has_common_indent && seen_non_empty_line {
        return false;
    }
    true
}

fn is_white_space(c: Option<char>) -> bool {
    matches!(c, Some(' ' | '\t'))
}

/// graphql-js `printBlockString`.
fn print_block_string(value: &str) -> String {
    let escaped = value.replace("\"\"\"", "\\\"\"\"");
    let lines: Vec<&str> = escaped
        .split("\r\n")
        .flat_map(|l| l.split(['\n', '\r']))
        .collect();
    let is_single_line = lines.len() == 1;
    let force_leading_new_line = lines.len() > 1
        && lines[1..]
            .iter()
            .all(|l| l.is_empty() || is_white_space(l.chars().next()));
    let has_trailing_triple_quotes = escaped.ends_with("\\\"\"\"");
    let has_trailing_quote = value.ends_with('"') && !has_trailing_triple_quotes;
    let has_trailing_slash = value.ends_with('\\');
    let force_trailing_newline = has_trailing_quote || has_trailing_slash;
    let print_as_multiple_lines = !is_single_line
        || value.encode_utf16().count() > 70
        || force_trailing_newline
        || force_leading_new_line
        || has_trailing_triple_quotes;
    let mut result = String::new();
    let skip_leading_new_line = is_single_line && is_white_space(value.chars().next());
    if (print_as_multiple_lines && !skip_leading_new_line) || force_leading_new_line {
        result.push('\n');
    }
    result.push_str(&escaped);
    if print_as_multiple_lines || force_trailing_newline {
        result.push('\n');
    }
    format!("\"\"\"{result}\"\"\"")
}

/// graphql-js `printString`: a JSON-style string literal.
fn print_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) => {
                out.push_str(&format!("\\u{:04X}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// graphql-js `printBlockString` (for printing value literals).
pub fn print_block_string_pub(value: &str) -> String {
    print_block_string(value)
}

/// graphql-js `printString`.
pub fn print_string_pub(value: &str) -> String {
    print_string(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_strings_match_graphql_js() {
        assert_eq!(print_block_string(""), "\"\"\"\"\"\"");
        assert_eq!(print_block_string("short"), "\"\"\"short\"\"\"");
        let long = "x".repeat(71);
        assert_eq!(print_block_string(&long), format!("\"\"\"\n{long}\n\"\"\""));
        assert_eq!(
            print_block_string("ends with \""),
            "\"\"\"\nends with \"\n\"\"\""
        );
    }
}
