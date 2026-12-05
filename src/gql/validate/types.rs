//! The schema as graphql-js's validator sees it (`GraphQLSchema` type map,
//! type predicates, `typeComparators`) and a port of `TypeInfo`.

use std::fmt;

use indexmap::IndexMap;

use crate::gql::parser::{TypeNode, Value};
use crate::ir::{DirectiveDef, Field, InputValue, TypeDef, TypeRef};
use crate::schema::{Resolve, Schema};

use super::Node;

pub(super) type TDef = TypeDef<Resolve>;

/// A GraphQL type: a named type of the schema, or a list / non-null wrapper.
#[derive(Clone, Debug)]
pub(super) enum Ty<'a> {
    Named(&'a TDef),
    List(Box<Ty<'a>>),
    NonNull(Box<Ty<'a>>),
}

impl<'a> Ty<'a> {
    /// `getNamedType`.
    pub fn named(&self) -> &'a TDef {
        match self {
            Ty::Named(t) => t,
            Ty::List(t) | Ty::NonNull(t) => t.named(),
        }
    }

    /// `getNullableType`.
    pub fn nullable(&self) -> &Ty<'a> {
        match self {
            Ty::NonNull(t) => t,
            t => t,
        }
    }

    /// `isInputType`.
    pub fn is_input(&self) -> bool {
        is_input_def(self.named())
    }

    /// `isOutputType`.
    pub fn is_output(&self) -> bool {
        is_output_def(self.named())
    }
}

impl fmt::Display for Ty<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Named(t) => f.write_str(t.name()),
            Ty::List(t) => write!(f, "[{t}]"),
            Ty::NonNull(t) => write!(f, "{t}!"),
        }
    }
}

pub(super) fn is_input_def(t: &TDef) -> bool {
    matches!(
        t,
        TypeDef::Scalar { .. } | TypeDef::Enum { .. } | TypeDef::Input { .. }
    )
}

pub(super) fn is_output_def(t: &TDef) -> bool {
    !matches!(t, TypeDef::Input { .. })
}

pub(super) fn is_composite(t: &TDef) -> bool {
    matches!(t, TypeDef::Object { .. } | TypeDef::Interface { .. })
}

pub(super) fn is_leaf(t: &TDef) -> bool {
    matches!(t, TypeDef::Scalar { .. } | TypeDef::Enum { .. })
}

pub(super) fn is_abstract(t: &TDef) -> bool {
    matches!(t, TypeDef::Interface { .. })
}

pub(super) fn is_object(t: &TDef) -> bool {
    matches!(t, TypeDef::Object { .. })
}

/// An object's or interface's own fields.
pub(super) fn own_fields(t: &TDef) -> Option<&[Field<Resolve>]> {
    match t {
        TypeDef::Object { fields, .. } | TypeDef::Interface { fields, .. } => Some(fields),
        _ => None,
    }
}

/// A field definition and the name of the type that defines it (`None` for
/// the `__schema` / `__type` / `__typename` meta fields, which graphql-js
/// prints as `<meta>`).
#[derive(Clone, Copy, Debug)]
pub(super) struct FieldRef<'a> {
    pub def: &'a Field<Resolve>,
    pub parent: Option<&'a str>,
}

impl fmt::Display for FieldRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.parent.unwrap_or("<meta>"), self.def.name)
    }
}

/// The meta fields' definitions.
pub(super) struct Meta {
    pub schema: Field<Resolve>,
    pub type_: Field<Resolve>,
    pub typename: Field<Resolve>,
}

impl Meta {
    pub fn new() -> Self {
        Meta {
            schema: crate::gql::meta::schema_field().clone(),
            type_: crate::gql::meta::type_field().clone(),
            typename: crate::gql::meta::typename_field().clone(),
        }
    }
}

const BUILTIN_SCALARS: &[&str] = &["String", "Int", "Float", "Boolean", "ID"];

/// The schema as `GraphQLSchema` holds it: the type map (the types reachable
/// from the roots, the directives and `__Schema`, as graphql-js collects
/// them), the directives and the meta fields.
pub(super) struct Sch<'a> {
    pub ir: &'a Schema,
    pub types: IndexMap<&'a str, &'a TDef>,
    pub meta: &'a Meta,
}

impl<'a> Sch<'a> {
    pub fn new(ir: &'a Schema, meta: &'a Meta) -> Self {
        let mut reachable: IndexMap<&'a str, ()> = IndexMap::new();
        let mut roots: Vec<&'a str> = vec![ir.query.as_str()];
        if let Some(m) = &ir.mutation {
            roots.push(m);
        }
        for d in &ir.directives {
            for a in &d.args {
                roots.push(a.ty.named_type());
            }
        }
        roots.push("__Schema");
        for r in roots {
            collect(ir, r, &mut reachable);
        }
        let mut types = IndexMap::new();
        for (name, def) in &ir.types {
            // Built-in scalars are only in graphql-js's type map when used.
            if !BUILTIN_SCALARS.contains(&name.as_str()) || reachable.contains_key(name.as_str()) {
                types.insert(name.as_str(), def);
            }
        }
        Sch { ir, types, meta }
    }

    pub fn get(&self, name: &str) -> Option<&'a TDef> {
        self.types.get(name).copied()
    }

    pub fn directive(&self, name: &str) -> Option<&'a DirectiveDef> {
        self.ir.directives.iter().find(|d| d.name == name)
    }

    /// `typeFromAST`.
    pub fn type_from_ast(&self, t: &TypeNode) -> Option<Ty<'a>> {
        Some(match t {
            TypeNode::Named(n) => Ty::Named(self.get(&n.value)?),
            TypeNode::List(t, _) => Ty::List(Box::new(self.type_from_ast(t)?)),
            TypeNode::NonNull(t, _) => Ty::NonNull(Box::new(self.type_from_ast(t)?)),
        })
    }

    /// A schema type reference as a type.
    pub fn type_from_ref(&self, t: &TypeRef) -> Option<Ty<'a>> {
        Some(match t {
            TypeRef::Named(n) => Ty::Named(self.ir.types.get(n)?),
            TypeRef::List(t) => Ty::List(Box::new(self.type_from_ref(t)?)),
            TypeRef::NonNull(t) => Ty::NonNull(Box::new(self.type_from_ref(t)?)),
        })
    }

    /// `getRootType`.
    pub fn root(&self, op: crate::gql::parser::OperationType) -> Option<&'a TDef> {
        use crate::gql::parser::OperationType::*;
        match op {
            Query => self.get(&self.ir.query),
            Mutation => self.ir.mutation.as_deref().and_then(|m| self.get(m)),
            Subscription => self.ir.subscription.as_deref().and_then(|m| self.get(m)),
        }
    }

    /// `schema.getField`: meta fields included.
    pub fn field(&self, parent: &'a TDef, name: &str) -> Option<FieldRef<'a>> {
        match name {
            "__schema" => (parent.name() == self.ir.query).then_some(FieldRef {
                def: &self.meta.schema,
                parent: None,
            }),
            "__type" => (parent.name() == self.ir.query).then_some(FieldRef {
                def: &self.meta.type_,
                parent: None,
            }),
            "__typename" => Some(FieldRef {
                def: &self.meta.typename,
                parent: None,
            }),
            _ => own_fields(parent)?
                .iter()
                .find(|f| f.name == name)
                .map(|def| FieldRef {
                    def,
                    parent: Some(parent.name()),
                }),
        }
    }

    /// `schema.getPossibleTypes` for an interface: its implementations.
    pub fn possible_types(&self, abstract_type: &TDef) -> Vec<&'a TDef> {
        self.types
            .values()
            .copied()
            .filter(|t| matches!(t, TypeDef::Object { interfaces, .. } if interfaces.iter().any(|i| i == abstract_type.name())))
            .collect()
    }

    /// `schema.isSubType(abstractType, maybeSubType)`.
    pub fn is_sub_type(&self, abstract_type: &TDef, maybe_sub: &TDef) -> bool {
        is_abstract(abstract_type)
            && matches!(maybe_sub, TypeDef::Object { interfaces, .. } if interfaces.iter().any(|i| i == abstract_type.name()))
    }

    /// The interfaces an object implements.
    pub fn interfaces(&self, t: &TDef) -> Vec<&'a TDef> {
        match t {
            TypeDef::Object { interfaces, .. } => {
                interfaces.iter().filter_map(|i| self.get(i)).collect()
            }
            _ => Vec::new(),
        }
    }

    /// `doTypesOverlap`.
    pub fn do_types_overlap(&self, a: &TDef, b: &TDef) -> bool {
        if a.name() == b.name() {
            return true;
        }
        if is_abstract(a) {
            if is_abstract(b) {
                return self
                    .possible_types(a)
                    .iter()
                    .any(|t| self.is_sub_type(b, t));
            }
            return self.is_sub_type(a, b);
        }
        if is_abstract(b) {
            return self.is_sub_type(b, a);
        }
        false
    }

    /// `isTypeSubTypeOf`.
    pub fn is_type_sub_type_of(&self, maybe_sub: &Ty<'a>, sup: &Ty<'a>) -> bool {
        match (maybe_sub, sup) {
            (Ty::Named(a), Ty::Named(b)) if a.name() == b.name() => true,
            (Ty::NonNull(a), Ty::NonNull(b)) => self.is_type_sub_type_of(a, b),
            (_, Ty::NonNull(_)) => false,
            (Ty::NonNull(a), _) => self.is_type_sub_type_of(a, sup),
            (Ty::List(a), Ty::List(b)) => self.is_type_sub_type_of(a, b),
            (_, Ty::List(_)) => false,
            (Ty::List(_), _) => false,
            (Ty::Named(a), Ty::Named(b)) => {
                is_abstract(b) && is_composite(a) && self.is_sub_type(b, a)
            }
        }
    }
}

fn collect<'a>(ir: &'a Schema, name: &'a str, seen: &mut IndexMap<&'a str, ()>) {
    if seen.contains_key(name) {
        return;
    }
    seen.insert(name, ());
    match ir.types.get(name) {
        Some(TypeDef::Object {
            interfaces, fields, ..
        }) => {
            for i in interfaces {
                collect(ir, i, seen);
            }
            for f in fields {
                collect(ir, f.ty.named_type(), seen);
                for a in &f.args {
                    collect(ir, a.ty.named_type(), seen);
                }
            }
        }
        Some(TypeDef::Interface { fields, .. }) => {
            for f in fields {
                collect(ir, f.ty.named_type(), seen);
                for a in &f.args {
                    collect(ir, a.ty.named_type(), seen);
                }
            }
        }
        Some(TypeDef::Input { fields, .. }) => {
            for f in fields {
                collect(ir, f.ty.named_type(), seen);
            }
        }
        _ => {}
    }
}

/// A port of graphql-js `TypeInfo` (fragment arguments included).
pub(super) struct TypeInfo<'a> {
    sch: &'a Sch<'a>,
    /// The document's fragments (`getFragmentSignatureByName`).
    fragments: std::collections::HashMap<&'a str, &'a crate::gql::parser::FragmentDefinition>,
    /// The fragment a spread being visited names (`getFragmentSignature`).
    fragment_signature: Option<&'a crate::gql::parser::FragmentDefinition>,
    type_stack: Vec<Option<Ty<'a>>>,
    parent_type_stack: Vec<Option<&'a TDef>>,
    input_type_stack: Vec<Option<Ty<'a>>>,
    field_def_stack: Vec<Option<FieldRef<'a>>>,
    default_value_stack: Vec<bool>,
    directive: Option<&'a DirectiveDef>,
    argument: Option<&'a InputValue>,
}

impl<'a> TypeInfo<'a> {
    pub fn new(sch: &'a Sch<'a>) -> Self {
        TypeInfo {
            sch,
            fragments: Default::default(),
            fragment_signature: None,
            type_stack: Vec::new(),
            parent_type_stack: Vec::new(),
            input_type_stack: Vec::new(),
            field_def_stack: Vec::new(),
            default_value_stack: Vec::new(),
            directive: None,
            argument: None,
        }
    }

    pub fn get_type(&self) -> Option<&Ty<'a>> {
        self.type_stack.last().and_then(|t| t.as_ref())
    }
    pub fn parent_type(&self) -> Option<&'a TDef> {
        self.parent_type_stack.last().copied().flatten()
    }
    pub fn input_type(&self) -> Option<&Ty<'a>> {
        self.input_type_stack.last().and_then(|t| t.as_ref())
    }
    pub fn parent_input_type(&self) -> Option<&Ty<'a>> {
        let n = self.input_type_stack.len();
        if n < 2 {
            return None;
        }
        self.input_type_stack[n - 2].as_ref()
    }
    pub fn field_def(&self) -> Option<FieldRef<'a>> {
        self.field_def_stack.last().copied().flatten()
    }
    pub fn default_value(&self) -> bool {
        self.default_value_stack.last().copied().unwrap_or(false)
    }
    pub fn argument(&self) -> Option<&'a InputValue> {
        self.argument
    }
    pub fn set_fragments(
        &mut self,
        fragments: std::collections::HashMap<&'a str, &'a crate::gql::parser::FragmentDefinition>,
    ) {
        self.fragments = fragments;
    }
    pub fn fragment_signature(&self) -> Option<&'a crate::gql::parser::FragmentDefinition> {
        self.fragment_signature
    }

    pub fn enter(&mut self, node: Node<'a>) {
        let sch = self.sch;
        match node {
            Node::Document(d) => {
                self.fragments = d
                    .definitions
                    .iter()
                    .filter_map(|def| match def {
                        crate::gql::parser::Definition::Fragment(f) => {
                            Some((f.name.value.as_str(), f))
                        }
                        _ => None,
                    })
                    .collect();
            }
            Node::FragmentSpread(s) => {
                self.fragment_signature = self.fragments.get(s.name.value.as_str()).copied();
            }
            Node::FragmentArgument(a) => {
                // graphql-js pushes the input type only (no default value)
                let def = self.fragment_signature.and_then(|f| {
                    f.variables
                        .iter()
                        .find(|v| v.variable.value == a.name.value)
                });
                let ty = def
                    .and_then(|d| sch.type_from_ast(&d.ty))
                    .filter(|t| t.is_input());
                self.input_type_stack.push(ty);
            }
            Node::SelectionSet(_) => {
                let named = self
                    .get_type()
                    .map(|t| t.named())
                    .filter(|t| is_composite(t));
                self.parent_type_stack.push(named);
            }
            Node::Field(f) => {
                let def = self.parent_type().and_then(|p| sch.field(p, &f.name.value));
                let ty = def
                    .and_then(|d| sch.type_from_ref(&d.def.ty))
                    .filter(|t| t.is_output());
                self.field_def_stack.push(def);
                self.type_stack.push(ty);
            }
            Node::Directive(d, _) => self.directive = sch.directive(&d.name.value),
            Node::Operation(op) => {
                let root = sch.root(op.operation).filter(|t| is_object(t));
                self.type_stack.push(root.map(Ty::Named));
            }
            Node::InlineFragment(f) => {
                let ty = match &f.type_condition {
                    Some(tc) => sch.get(&tc.value).map(Ty::Named),
                    None => self.get_type().map(|t| Ty::Named(t.named())),
                };
                self.type_stack.push(ty.filter(|t| t.is_output()));
            }
            Node::Fragment(f) => {
                let ty = sch.get(&f.type_condition.value).map(Ty::Named);
                self.type_stack.push(ty.filter(|t| t.is_output()));
            }
            Node::VariableDefinition(v) => {
                let ty = sch.type_from_ast(&v.ty).filter(|t| t.is_input());
                self.input_type_stack.push(ty);
            }
            Node::Argument(a) => {
                let args: Option<&'a [InputValue]> = match self.directive {
                    Some(d) => Some(&d.args),
                    None => self.field_def().map(|f| f.def.args.as_slice()),
                };
                let def = args.and_then(|args| args.iter().find(|x| x.name == a.name.value));
                self.argument = def;
                self.default_value_stack
                    .push(def.is_some_and(|d| d.default.is_some()));
                let ty = def
                    .and_then(|d| sch.type_from_ref(&d.ty))
                    .filter(|t| t.is_input());
                self.input_type_stack.push(ty);
            }
            Node::Value(v) if matches!(v.value, Value::List(_)) => {
                let item = match self.input_type().map(|t| t.nullable()) {
                    Some(Ty::List(item)) => Some((**item).clone()),
                    _ => None,
                };
                self.default_value_stack.push(false);
                self.input_type_stack.push(item.filter(|t| t.is_input()));
            }
            Node::ObjectField(of) => {
                let field = match self.input_type().map(|t| t.named()) {
                    Some(TypeDef::Input { fields, .. }) => {
                        fields.iter().find(|f| f.name == of.name.value)
                    }
                    _ => None,
                };
                self.default_value_stack
                    .push(field.is_some_and(|f| f.default.is_some()));
                let ty = field
                    .and_then(|f| sch.type_from_ref(&f.ty))
                    .filter(|t| t.is_input());
                self.input_type_stack.push(ty);
            }
            _ => {}
        }
    }

    pub fn leave(&mut self, node: Node<'a>) {
        match node {
            Node::FragmentSpread(_) => self.fragment_signature = None,
            Node::FragmentArgument(_) => {
                // as graphql-js: a default value popped that was never pushed
                self.default_value_stack.pop();
                self.input_type_stack.pop();
            }
            Node::SelectionSet(_) => {
                self.parent_type_stack.pop();
            }
            Node::Field(_) => {
                self.field_def_stack.pop();
                self.type_stack.pop();
            }
            Node::Directive(..) => self.directive = None,
            Node::Operation(_) | Node::InlineFragment(_) | Node::Fragment(_) => {
                self.type_stack.pop();
            }
            Node::VariableDefinition(_) => {
                self.input_type_stack.pop();
            }
            Node::Argument(_) => {
                self.argument = None;
                self.default_value_stack.pop();
                self.input_type_stack.pop();
            }
            Node::Value(v) if matches!(v.value, Value::List(_)) => {
                self.default_value_stack.pop();
                self.input_type_stack.pop();
            }
            Node::ObjectField(_) => {
                self.default_value_stack.pop();
                self.input_type_stack.pop();
            }
            _ => {}
        }
    }
}
