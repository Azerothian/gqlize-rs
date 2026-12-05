//! A port of graphql-js 17.0.2's `validate()` with `specifiedRules`: the same
//! rules, run in parallel over one traversal (with `TypeInfo`), so errors
//! come out in the order, and with the messages and locations, graphql-js
//! gives them.

mod overlap;
mod rules;
pub(crate) mod suggest;
mod types;
mod values;

use std::collections::HashMap;

use crate::gql::parser::{
    Definition, Document, FragmentDefinition, FragmentSpread, Name, OperationDefinition,
    OperationType, Selection, SelectionSet, TypeNode, Value, ValueNode,
};
use crate::gql::GqlError;
use crate::schema::Schema;

pub use suggest::{did_you_mean, natural_compare, suggestion_list, with_hidden_suggestions};
pub use values::print as print_value;

use types::{Meta, Sch, Ty, TypeInfo};

/// graphql-js's default `maxErrors`.
const MAX_ERRORS: usize = 100;

/// graphql-js `validate(schema, document)` with the specified rules.
pub fn validate(schema: &Schema, doc: &Document, source: &str) -> Vec<GqlError> {
    let meta = Meta::new();
    let sch = Sch::new(schema, &meta);
    let mut fragments = HashMap::new();
    for d in &doc.definitions {
        if let Definition::Fragment(f) = d {
            // `fragments[name] = def`: the last definition of a name wins
            fragments.insert(f.name.value.as_str(), f);
        }
    }
    let cx = Ctx {
        sch: &sch,
        source,
        errors: Vec::new(),
        aborted: false,
        fragments,
    };
    let mut parallel = Parallel {
        skipping: vec![None; 0],
        rules: rules::specified_rules(&cx, doc),
        depth: 0,
        cx,
    };
    parallel.skipping = vec![None; parallel.rules.len()];
    let mut ti = TypeInfo::new(&sch);
    walk(&mut ti, &mut parallel, Node::Document(doc));
    let mut errors = parallel.cx.errors;
    if parallel.cx.aborted {
        errors.push(GqlError::new(
            "Too many validation errors, error limit reached. Validation aborted.",
        ));
    }
    errors
}

/// Where a directive is applied (`DirectiveLocation`).
type DirectiveLocation = &'static str;

/// An AST node, as graphql-js's visitor reaches it (names left out: no rule
/// visits them).
#[derive(Clone, Copy)]
enum Node<'a> {
    Document(&'a Document),
    Operation(&'a OperationDefinition),
    Fragment(&'a FragmentDefinition),
    /// A type-system definition (its contents are not kept).
    TypeSystem,
    VariableDefinition(&'a crate::gql::parser::VariableDefinition),
    /// A `Variable` node; the name's `pos` is the `$`.
    Variable(&'a Name),
    NamedType(&'a Name),
    ListType(&'a TypeNode),
    NonNullType(&'a TypeNode),
    SelectionSet(&'a SelectionSet),
    Field(&'a crate::gql::parser::Field),
    Argument(&'a crate::gql::parser::Argument),
    /// An argument of a fragment spread (`experimentalFragmentArguments`).
    FragmentArgument(&'a crate::gql::parser::Argument),
    FragmentSpread(&'a FragmentSpread),
    InlineFragment(&'a crate::gql::parser::InlineFragment),
    Directive(&'a crate::gql::parser::Directive, DirectiveLocation),
    /// Any value but a variable.
    Value(&'a ValueNode),
    ObjectField(&'a crate::gql::parser::ObjectField),
}

fn value_node(v: &ValueNode) -> Node<'_> {
    match &v.value {
        Value::Variable(n) => Node::Variable(n),
        _ => Node::Value(v),
    }
}

fn type_node(t: &TypeNode) -> Node<'_> {
    match t {
        TypeNode::Named(n) => Node::NamedType(n),
        TypeNode::List(..) => Node::ListType(t),
        TypeNode::NonNull(..) => Node::NonNullType(t),
    }
}

fn operation_location(op: OperationType) -> DirectiveLocation {
    match op {
        OperationType::Query => "QUERY",
        OperationType::Mutation => "MUTATION",
        OperationType::Subscription => "SUBSCRIPTION",
    }
}

/// A node's children in `QueryDocumentKeys` order.
fn children(n: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    match n {
        Node::Document(d) => {
            for def in &d.definitions {
                out.push(match def {
                    Definition::Operation(o) => Node::Operation(o),
                    Definition::Fragment(f) => Node::Fragment(f),
                    Definition::TypeSystem { .. } => Node::TypeSystem,
                });
            }
        }
        Node::Operation(o) => {
            out.extend(o.variables.iter().map(Node::VariableDefinition));
            let loc = operation_location(o.operation);
            out.extend(o.directives.iter().map(|d| Node::Directive(d, loc)));
            out.push(Node::SelectionSet(&o.selection_set));
        }
        Node::VariableDefinition(v) => {
            out.push(Node::Variable(&v.variable));
            out.push(type_node(&v.ty));
            if let Some(d) = &v.default {
                out.push(value_node(d));
            }
            out.extend(
                v.directives
                    .iter()
                    .map(|d| Node::Directive(d, "VARIABLE_DEFINITION")),
            );
        }
        Node::ListType(TypeNode::List(t, _)) | Node::NonNullType(TypeNode::NonNull(t, _)) => {
            out.push(type_node(t))
        }
        Node::SelectionSet(s) => {
            for sel in &s.selections {
                out.push(match sel {
                    Selection::Field(f) => Node::Field(f),
                    Selection::FragmentSpread(f) => Node::FragmentSpread(f),
                    Selection::InlineFragment(f) => Node::InlineFragment(f),
                });
            }
        }
        Node::Field(f) => {
            out.extend(f.arguments.iter().map(Node::Argument));
            out.extend(f.directives.iter().map(|d| Node::Directive(d, "FIELD")));
            if let Some(s) = &f.selection_set {
                out.push(Node::SelectionSet(s));
            }
        }
        Node::Argument(a) | Node::FragmentArgument(a) => out.push(value_node(&a.value)),
        Node::FragmentSpread(f) => {
            out.extend(f.arguments.iter().map(Node::FragmentArgument));
            out.extend(
                f.directives
                    .iter()
                    .map(|d| Node::Directive(d, "FRAGMENT_SPREAD")),
            );
        }
        Node::InlineFragment(f) => {
            if let Some(t) = &f.type_condition {
                out.push(Node::NamedType(t));
            }
            out.extend(
                f.directives
                    .iter()
                    .map(|d| Node::Directive(d, "INLINE_FRAGMENT")),
            );
            out.push(Node::SelectionSet(&f.selection_set));
        }
        Node::Fragment(f) => {
            out.extend(f.variables.iter().map(Node::VariableDefinition));
            out.push(Node::NamedType(&f.type_condition));
            out.extend(
                f.directives
                    .iter()
                    .map(|d| Node::Directive(d, "FRAGMENT_DEFINITION")),
            );
            out.push(Node::SelectionSet(&f.selection_set));
        }
        Node::Directive(d, _) => out.extend(d.arguments.iter().map(Node::Argument)),
        Node::Value(v) => match &v.value {
            Value::List(items) => out.extend(items.iter().map(value_node)),
            Value::Object(fields) => out.extend(fields.iter().map(Node::ObjectField)),
            _ => {}
        },
        Node::ObjectField(f) => out.push(value_node(&f.value)),
        _ => {}
    }
    out
}

/// A visitor over the document, with `TypeInfo` kept up to date around it
/// (`visitWithTypeInfo`).
trait Visitor<'a> {
    /// `false` skips the node's children (and its `leave`).
    fn enter(&mut self, ti: &TypeInfo<'a>, n: Node<'a>) -> bool;
    fn leave(&mut self, ti: &TypeInfo<'a>, n: Node<'a>);
    fn aborted(&self) -> bool {
        false
    }
}

fn walk<'a>(ti: &mut TypeInfo<'a>, v: &mut dyn Visitor<'a>, n: Node<'a>) {
    ti.enter(n);
    if !v.enter(ti, n) {
        ti.leave(n);
        return;
    }
    if v.aborted() {
        return;
    }
    for c in children(n) {
        walk(ti, v, c);
        if v.aborted() {
            return;
        }
    }
    v.leave(ti, n);
    ti.leave(n);
}

/// A validation rule's visitor.
trait Rule<'a> {
    /// `false` skips the node's children for this rule.
    fn enter(&mut self, _cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, _n: Node<'a>) -> bool {
        true
    }
    fn leave(&mut self, _cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, _n: Node<'a>) {}
}

/// `visitInParallel`.
struct Parallel<'a> {
    rules: Vec<Box<dyn Rule<'a> + 'a>>,
    /// The depth of the node each rule is skipping, if any.
    skipping: Vec<Option<usize>>,
    depth: usize,
    cx: Ctx<'a>,
}

impl<'a> Visitor<'a> for Parallel<'a> {
    fn enter(&mut self, ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        self.depth += 1;
        for (i, rule) in self.rules.iter_mut().enumerate() {
            if self.skipping[i].is_none() && !rule.enter(&mut self.cx, ti, n) {
                self.skipping[i] = Some(self.depth);
            }
        }
        true
    }

    fn leave(&mut self, ti: &TypeInfo<'a>, n: Node<'a>) {
        for (i, rule) in self.rules.iter_mut().enumerate() {
            match self.skipping[i] {
                None => rule.leave(&mut self.cx, ti, n),
                Some(d) if d == self.depth => self.skipping[i] = None,
                Some(_) => {}
            }
        }
        self.depth -= 1;
    }

    fn aborted(&self) -> bool {
        self.cx.aborted
    }
}

/// A variable used in an operation or fragment (`getVariableUsages`).
#[derive(Clone)]
struct Usage<'a> {
    node: &'a Name,
    ty: Option<Ty<'a>>,
    has_default: bool,
    /// The parent input type is a OneOf input object (`parentType.isOneOf`).
    parent_one_of: Option<&'a str>,
    /// The fragment's own variable it names (`fragmentVariableDefinition`).
    fragment_var: Option<&'a crate::gql::parser::VariableDefinition>,
}

/// `ValidationContext`.
struct Ctx<'a> {
    sch: &'a Sch<'a>,
    source: &'a str,
    errors: Vec<GqlError>,
    aborted: bool,
    fragments: HashMap<&'a str, &'a FragmentDefinition>,
}

impl<'a> Ctx<'a> {
    fn report(&mut self, message: String, offsets: &[usize]) {
        if self.aborted {
            return;
        }
        if self.errors.len() >= MAX_ERRORS {
            self.aborted = true;
            return;
        }
        self.errors
            .push(GqlError::at(self.source, message, offsets));
    }

    fn fragment(&self, name: &str) -> Option<&'a FragmentDefinition> {
        self.fragments.get(name).copied()
    }

    /// The offset of a variable's name, given the offset of its `$`.
    fn variable_name_pos(&self, dollar: usize) -> usize {
        let b = self.source.as_bytes();
        let mut i = dollar + 1;
        while i < b.len() {
            match b[i] {
                b' ' | b'\t' | b'\n' | b'\r' | b',' => i += 1,
                b'#' => {
                    while i < b.len() && b[i] != b'\n' && b[i] != b'\r' {
                        i += 1;
                    }
                }
                0xEF if b.get(i + 1) == Some(&0xBB) && b.get(i + 2) == Some(&0xBF) => i += 3,
                _ => break,
            }
        }
        i
    }

    /// `getFragmentSpreads`.
    fn fragment_spreads(&self, set: &'a SelectionSet) -> Vec<&'a FragmentSpread> {
        let mut spreads = Vec::new();
        let mut sets = vec![set];
        while let Some(set) = sets.pop() {
            for sel in &set.selections {
                match sel {
                    Selection::FragmentSpread(s) => spreads.push(s),
                    Selection::Field(f) => {
                        if let Some(s) = &f.selection_set {
                            sets.push(s);
                        }
                    }
                    Selection::InlineFragment(f) => sets.push(&f.selection_set),
                }
            }
        }
        spreads
    }

    /// `getRecursivelyReferencedFragments`.
    fn recursively_referenced_fragments(
        &self,
        op: &'a OperationDefinition,
    ) -> Vec<&'a FragmentDefinition> {
        let mut fragments = Vec::new();
        let mut collected: Vec<&str> = Vec::new();
        let mut nodes = vec![&op.selection_set];
        while let Some(node) = nodes.pop() {
            for spread in self.fragment_spreads(node) {
                let name = spread.name.value.as_str();
                if !collected.contains(&name) {
                    collected.push(name);
                    if let Some(f) = self.fragment(name) {
                        fragments.push(f);
                        nodes.push(&f.selection_set);
                    }
                }
            }
        }
        fragments
    }

    /// `getVariableUsages` of an operation or fragment definition.
    fn variable_usages(&self, node: Node<'a>) -> Vec<Usage<'a>> {
        struct Collect<'a> {
            usages: Vec<Usage<'a>>,
            in_fragment: bool,
            fragment: Option<&'a FragmentDefinition>,
        }
        impl<'a> Visitor<'a> for Collect<'a> {
            fn enter(&mut self, ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
                match n {
                    Node::VariableDefinition(_) => false,
                    Node::Variable(v) => {
                        self.usages.push(Usage {
                            node: v,
                            ty: ti.input_type().cloned(),
                            has_default: !self.in_fragment && ti.default_value(),
                            fragment_var: self.fragment.and_then(|f| {
                                f.variables.iter().find(|d| d.variable.value == v.value)
                            }),
                            parent_one_of: match ti.parent_input_type() {
                                Some(Ty::Named(crate::ir::TypeDef::Input {
                                    name,
                                    one_of: true,
                                    ..
                                })) => Some(name.as_str()),
                                _ => None,
                            },
                        });
                        true
                    }
                    _ => true,
                }
            }
            fn leave(&mut self, _ti: &TypeInfo<'a>, _n: Node<'a>) {}
        }
        let mut c = Collect {
            usages: Vec::new(),
            in_fragment: matches!(node, Node::Fragment(_)),
            fragment: match node {
                Node::Fragment(f) => Some(f),
                _ => None,
            },
        };
        let mut ti = TypeInfo::new(self.sch);
        ti.set_fragments(self.fragments.clone());
        walk(&mut ti, &mut c, node);
        c.usages
    }

    /// `getRecursiveVariableUsages`.
    fn recursive_variable_usages(&self, op: &'a OperationDefinition) -> Vec<Usage<'a>> {
        let mut usages = self.variable_usages(Node::Operation(op));
        for f in self.recursively_referenced_fragments(op) {
            usages.extend(self.variable_usages(Node::Fragment(f)));
        }
        usages
    }
}
