//! Executing graphql-js `experimentalFragmentArguments`.
//!
//! graphql-js resolves a fragment's variables while it collects fields: a
//! spread's arguments (or the variables' defaults) are the values the
//! fragment's own `$variables` take inside it, and anything else is an
//! operation variable. A valid document can spread a fragment only once per
//! selection set with given arguments (`OverlappingFieldsCanBeMergedRule`
//! refuses two spreads of it with different ones), so the same result comes
//! from rewriting the document for a request, after validation (with its
//! coerced variables, which decide whether an operation variable a spread
//! passes was provided): each spread of a
//! fragment that declares variables becomes an inline fragment on its type
//! condition, its selections with those variables replaced
//! (`replaceVariables`): by the argument, else the default; a variable given
//! neither is not provided, so an argument that is just that variable is
//! left out (its own default applies), a list item becomes `null` and an
//! object field is dropped.

use std::collections::HashMap;

use serde_json::{Map, Value as Json};

use crate::gql::parser::{
    Argument, Definition, Directive, Document, Field, FragmentDefinition, InlineFragment,
    ObjectField, OperationDefinition, Selection, SelectionSet, Value, ValueNode,
};

/// A fragment's variables: the value each takes, or `None` when it is not
/// provided.
type Subst = HashMap<String, Option<ValueNode>>;

type Fragments<'d> = HashMap<&'d str, &'d FragmentDefinition>;

/// What the rewrite reads: the fragments, and the operation's coerced
/// variables.
struct Cx<'d> {
    fragments: Fragments<'d>,
    variables: &'d Map<String, Json>,
}

/// The document with fragment arguments resolved for a request whose
/// coerced operation variables are `variables`, or `None` when no fragment
/// declares variables (nothing to do).
pub fn expand(doc: &Document, variables: &Map<String, Json>) -> Option<Document> {
    let fragments: Fragments = doc
        .definitions
        .iter()
        .filter_map(|d| match d {
            Definition::Fragment(f) => Some((f.name.value.as_str(), f)),
            _ => None,
        })
        .collect();
    if fragments.values().all(|f| f.variables.is_empty()) {
        return None;
    }
    let cx = Cx {
        fragments,
        variables,
    };
    let definitions = doc
        .definitions
        .iter()
        .map(|d| match d {
            Definition::Operation(o) => Definition::Operation(OperationDefinition {
                selection_set: selection_set(&o.selection_set, &cx, None, 0),
                ..o.clone()
            }),
            Definition::Fragment(f) => Definition::Fragment(FragmentDefinition {
                selection_set: selection_set(&f.selection_set, &cx, None, 0),
                ..f.clone()
            }),
            other => other.clone(),
        })
        .collect();
    Some(Document { definitions })
}

/// Fragment spreads nest at most this deep (cycles are refused by
/// validation; this only bounds a pathological document).
const MAX_DEPTH: usize = 64;

fn selection_set(
    set: &SelectionSet,
    fragments: &Cx,
    subst: Option<&Subst>,
    depth: usize,
) -> SelectionSet {
    SelectionSet {
        selections: set
            .selections
            .iter()
            .map(|s| selection(s, fragments, subst, depth))
            .collect(),
        ..set.clone()
    }
}

fn selection(s: &Selection, fragments: &Cx, subst: Option<&Subst>, depth: usize) -> Selection {
    match s {
        Selection::Field(f) => Selection::Field(Field {
            arguments: arguments(&f.arguments, subst),
            directives: directives(&f.directives, subst),
            selection_set: f
                .selection_set
                .as_ref()
                .map(|set| selection_set(set, fragments, subst, depth)),
            ..f.clone()
        }),
        Selection::InlineFragment(i) => Selection::InlineFragment(InlineFragment {
            directives: directives(&i.directives, subst),
            selection_set: selection_set(&i.selection_set, fragments, subst, depth),
            ..i.clone()
        }),
        Selection::FragmentSpread(spread) => {
            let Some(fragment) = fragments
                .fragments
                .get(spread.name.value.as_str())
                .filter(|f| !f.variables.is_empty() && depth < MAX_DEPTH)
            else {
                let mut spread = spread.clone();
                spread.directives = directives(&spread.directives, subst);
                return Selection::FragmentSpread(spread);
            };
            let inner: Subst = fragment
                .variables
                .iter()
                .map(|v| {
                    let name = v.variable.value.clone();
                    let given = spread
                        .arguments
                        .iter()
                        .rev()
                        .find(|a| a.name.value == name)
                        .filter(|a| match &a.value.value {
                            // an operation variable the request did not
                            // provide: the fragment variable's default
                            Value::Variable(n) => {
                                subst.is_some_and(|s| s.contains_key(&n.value))
                                    || fragments.variables.contains_key(&n.value)
                            }
                            _ => true,
                        })
                        .and_then(|a| value(&a.value, subst));
                    (name, given.or_else(|| v.default.clone()))
                })
                .collect();
            Selection::InlineFragment(InlineFragment {
                type_condition: Some(fragment.type_condition.clone()),
                directives: directives(&spread.directives, subst),
                selection_set: selection_set(
                    &fragment.selection_set,
                    fragments,
                    Some(&inner),
                    depth + 1,
                ),
                pos: spread.pos,
            })
        }
    }
}

fn arguments(args: &[Argument], subst: Option<&Subst>) -> Vec<Argument> {
    args.iter()
        .filter_map(|a| {
            Some(Argument {
                value: value(&a.value, subst)?,
                ..a.clone()
            })
        })
        .collect()
}

fn directives(list: &[Directive], subst: Option<&Subst>) -> Vec<Directive> {
    list.iter()
        .map(|d| Directive {
            arguments: arguments(&d.arguments, subst),
            ..d.clone()
        })
        .collect()
}

/// A value with the fragment's variables replaced; `None` when it is a
/// variable that is not provided.
fn value(v: &ValueNode, subst: Option<&Subst>) -> Option<ValueNode> {
    let Some(subst) = subst else {
        return Some(v.clone());
    };
    match &v.value {
        Value::Variable(n) => match subst.get(&n.value) {
            Some(given) => given.clone(),
            None => Some(v.clone()),
        },
        Value::List(items) => Some(ValueNode {
            value: Value::List(
                items
                    .iter()
                    .map(|i| {
                        value(i, Some(subst)).unwrap_or(ValueNode {
                            value: Value::Null,
                            pos: i.pos,
                        })
                    })
                    .collect(),
            ),
            pos: v.pos,
        }),
        Value::Object(fields) => Some(ValueNode {
            value: Value::Object(
                fields
                    .iter()
                    .filter_map(|f| {
                        Some(ObjectField {
                            value: value(&f.value, Some(subst))?,
                            ..f.clone()
                        })
                    })
                    .collect(),
            ),
            pos: v.pos,
        }),
        _ => Some(v.clone()),
    }
}
