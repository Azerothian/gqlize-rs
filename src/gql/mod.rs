//! A port of the parts of graphql-js 17 that decide what goes on the wire:
//! the lexer and parser (syntax errors), the specified validation rules,
//! value coercion, the executor (null propagation, gqlize's serial mutation
//! selection sets) and introspection, over the schema IR.

pub mod coerce;
pub mod fragment_args;
pub mod introspection;
pub mod lexer;
pub mod meta;
pub mod parser;
pub mod scalars;
pub mod validate;

use serde_json::{Map, Value};

use parser::{ObjectField, Value as AstValue, ValueNode};

/// A path segment of a field error.
#[derive(Debug, Clone, PartialEq)]
pub enum PathSeg {
    Key(String),
    Index(usize),
}

/// A GraphQL error as graphql-js serialises it.
#[derive(Debug, Clone, PartialEq)]
pub struct GqlError {
    pub message: String,
    /// `(line, column)`, 1-based, columns in UTF-16 code units.
    pub locations: Vec<(usize, usize)>,
    pub path: Option<Vec<PathSeg>>,
    /// Boxed: errors travel in `Result`s, and are rare.
    pub extensions: Option<Box<Map<String, Value>>>,
}

/// graphql-js `getLocation`.
pub fn location(source: &str, offset: usize) -> (usize, usize) {
    let mut line = 1;
    let mut line_start = 0;
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < offset.min(bytes.len()) {
        match bytes[i] {
            b'\n' => {
                line += 1;
                line_start = i + 1;
            }
            b'\r' => {
                if bytes.get(i + 1) == Some(&b'\n') && i + 1 < offset {
                    i += 1;
                }
                line += 1;
                line_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let col = source
        .get(line_start..offset)
        .map(|s| s.encode_utf16().count())
        .unwrap_or(0)
        + 1;
    (line, col)
}

impl GqlError {
    pub fn new(message: impl Into<String>) -> Self {
        GqlError {
            message: message.into(),
            locations: Vec::new(),
            path: None,
            extensions: None,
        }
    }

    /// An error located at source offsets.
    pub fn at(source: &str, message: impl Into<String>, offsets: &[usize]) -> Self {
        GqlError {
            message: message.into(),
            locations: offsets.iter().map(|o| location(source, *o)).collect(),
            path: None,
            extensions: None,
        }
    }

    /// graphql-js `syntaxError`.
    pub fn syntax(source: &str, offset: usize, description: String) -> Self {
        Self::at(source, format!("Syntax Error: {description}"), &[offset])
    }

    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("message".into(), Value::String(self.message.clone()));
        if !self.locations.is_empty() {
            o.insert(
                "locations".into(),
                Value::Array(
                    self.locations
                        .iter()
                        .map(|(l, c)| serde_json::json!({ "line": l, "column": c }))
                        .collect(),
                ),
            );
        }
        if let Some(path) = &self.path {
            o.insert(
                "path".into(),
                Value::Array(
                    path.iter()
                        .map(|s| match s {
                            PathSeg::Key(k) => Value::String(k.clone()),
                            PathSeg::Index(i) => Value::from(*i),
                        })
                        .collect(),
                ),
            );
        }
        if let Some(ext) = &self.extensions {
            if !ext.is_empty() {
                o.insert("extensions".into(), Value::Object((**ext).clone()));
            }
        }
        Value::Object(o)
    }
}

/// graphql-js `print()` for a value literal.
pub fn print_value(v: &ValueNode) -> String {
    match &v.value {
        AstValue::Variable(n) => format!("${}", n.value),
        AstValue::Int(s) | AstValue::Float(s) => s.clone(),
        AstValue::String { value, block } => {
            if *block {
                crate::ir::print_block_string_pub(value)
            } else {
                crate::ir::print_string_pub(value)
            }
        }
        AstValue::Boolean(b) => b.to_string(),
        AstValue::Null => "null".into(),
        AstValue::Enum(e) => e.clone(),
        AstValue::List(items) => format!(
            "[{}]",
            items.iter().map(print_value).collect::<Vec<_>>().join(", ")
        ),
        AstValue::Object(fields) => {
            if fields.is_empty() {
                "{}".into()
            } else {
                format!(
                    "{{ {} }}",
                    fields
                        .iter()
                        .map(|f: &ObjectField| format!(
                            "{}: {}",
                            f.name.value,
                            print_value(&f.value)
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parser::parse;
    use super::*;

    fn syntax_message(src: &str) -> (String, (usize, usize)) {
        let e = parse(src).unwrap_err();
        (e.message, e.locations[0])
    }

    #[test]
    fn graphql_js_syntax_errors() {
        assert_eq!(
            syntax_message("{"),
            ("Syntax Error: Expected Name, found <EOF>.".into(), (1, 2))
        );
        assert_eq!(
            syntax_message("{}"),
            ("Syntax Error: Expected Name, found \"}\".".into(), (1, 2))
        );
        assert_eq!(
            syntax_message(""),
            ("Syntax Error: Unexpected <EOF>.".into(), (1, 1))
        );
        assert_eq!(
            syntax_message("{ a(x: 'y') }"),
            (
                "Syntax Error: Unexpected single quote character ('), did you mean to use a double quote (\")?".into(),
                (1, 8)
            )
        );
        assert_eq!(
            syntax_message("query { a } x"),
            ("Syntax Error: Unexpected Name \"x\".".into(), (1, 13))
        );
        assert_eq!(
            syntax_message("{ a(x: 01) }"),
            (
                "Syntax Error: Invalid number, unexpected digit after 0: \"1\".".into(),
                (1, 9)
            )
        );
        assert_eq!(
            syntax_message("{ a(x: \"abc) }"),
            ("Syntax Error: Unterminated string.".into(), (1, 15))
        );
        assert_eq!(
            syntax_message("fragment on on X { a }"),
            ("Syntax Error: Unexpected Name \"on\".".into(), (1, 10))
        );
        assert_eq!(
            syntax_message("{ ..f }"),
            (
                "Syntax Error: Unexpected \"..\", did you mean \"...\"?".into(),
                (1, 3)
            )
        );
    }

    #[test]
    fn prints_values_like_graphql_js() {
        let doc =
            parse("{ a(x: { books: { create: [{ title: \"Ghost\", year: 3 }] }, e: [], o: {} }) }")
                .unwrap();
        let parser::Definition::Operation(op) = &doc.definitions[0] else {
            panic!()
        };
        let parser::Selection::Field(f) = &op.selection_set.selections[0] else {
            panic!()
        };
        assert_eq!(
            print_value(&f.arguments[0].value),
            "{ books: { create: [{ title: \"Ghost\", year: 3 }] }, e: [], o: {} }"
        );
        assert_eq!(location("a\nbc", 3), (2, 2));
    }
}
