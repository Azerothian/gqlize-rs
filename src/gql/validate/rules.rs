//! graphql-js 17.0.2's `specifiedRules`, in order.

use std::collections::HashMap;

use indexmap::IndexMap;

use crate::gql::parser::{
    Argument, Definition, Directive, Document, Field, FragmentDefinition, OperationType, Selection,
    SelectionSet, Value,
};
use crate::ir::{TypeDef, TypeRef};

use super::overlap::{reason_message, Overlap};
use super::suggest::{did_you_mean, natural_compare, suggestion_list};
use super::types::{is_abstract, is_composite, is_leaf, own_fields, Ty, TypeInfo};
use super::values::check_literal;
use super::{Ctx, Node, Rule};

pub(super) fn specified_rules<'a>(cx: &Ctx<'a>, doc: &'a Document) -> Vec<Box<dyn Rule<'a> + 'a>> {
    vec![
        Box::new(ExecutableDefinitions),
        Box::new(KnownOperationTypes),
        Box::new(UniqueOperationNames::default()),
        Box::new(LoneAnonymousOperation::default()),
        Box::new(SingleFieldSubscriptions::default()),
        Box::new(KnownTypeNames::new(cx, doc)),
        Box::new(FragmentsOnCompositeTypes),
        Box::new(VariablesAreInputTypes),
        Box::new(ScalarLeafs),
        Box::new(FieldsOnCorrectType),
        Box::new(UniqueFragmentNames::default()),
        Box::new(KnownFragmentNames),
        Box::new(NoUnusedFragments::default()),
        Box::new(PossibleFragmentSpreads),
        Box::new(NoFragmentCycles::default()),
        Box::new(UniqueVariableNames),
        Box::new(NoUndefinedVariables),
        Box::new(NoUnusedVariables),
        Box::new(KnownDirectives),
        Box::new(UniqueDirectivesPerLocation),
        Box::new(DeferStreamDirectiveOnRootField),
        Box::new(DeferStreamDirectiveOnValidOperations),
        Box::new(DeferStreamDirectiveLabel::default()),
        Box::new(StreamDirectiveOnListField),
        Box::new(KnownArgumentNames),
        Box::new(UniqueArgumentNames),
        Box::new(ValuesOfCorrectType),
        Box::new(ProvidedRequiredArguments),
        Box::new(VariablesInAllowedPosition::default()),
        Box::new(OverlappingFieldsCanBeMerged::default()),
        Box::new(UniqueInputFieldNames::default()),
        Box::new(MaxIntrospectionDepth),
    ]
}

const TYPE_DEFINITION_KEYWORDS: &[&str] =
    &["scalar", "type", "interface", "union", "enum", "input"];

// ----- ExecutableDefinitionsRule ---------------------------------------------

struct ExecutableDefinitions;

impl<'a> Rule<'a> for ExecutableDefinitions {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Document(doc) = n {
            for def in &doc.definitions {
                if let Definition::TypeSystem {
                    keyword, name, pos, ..
                } = def
                {
                    let def_name = match name {
                        _ if keyword == "directive" => {
                            format!("\"{}\"", directive_definition_name(cx, *pos))
                        }
                        Some(name) if keyword != "schema" => format!("\"{}\"", name.value),
                        _ => "schema".to_string(),
                    };
                    cx.report(
                        format!("The {def_name} definition is not executable."),
                        &[*pos],
                    );
                }
            }
            return false;
        }
        true
    }
}

/// The name of a `directive @name ...` definition starting at `pos` (the
/// parser keeps no name for it: the token after the keyword is `@`).
fn directive_definition_name(cx: &Ctx<'_>, pos: usize) -> String {
    let rest = cx.source.get(pos..).unwrap_or("");
    let Some(at) = rest.find('@') else {
        return String::new();
    };
    rest[at + 1..]
        .trim_start_matches([' ', '\t', '\n', '\r', ','])
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect()
}

// ----- KnownOperationTypesRule -----------------------------------------------

struct KnownOperationTypes;

impl<'a> Rule<'a> for KnownOperationTypes {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Operation(op) = n {
            if cx.sch.root(op.operation).is_none() {
                cx.report(
                    format!(
                        "The {} operation is not supported by the schema.",
                        op.operation.as_str()
                    ),
                    &[op.pos],
                );
            }
        }
        true
    }
}

// ----- UniqueOperationNamesRule ----------------------------------------------

#[derive(Default)]
struct UniqueOperationNames {
    known: HashMap<String, usize>,
}

impl<'a> Rule<'a> for UniqueOperationNames {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::Operation(op) => {
                if let Some(name) = &op.name {
                    match self.known.get(&name.value) {
                        Some(known) => cx.report(
                            format!("There can be only one operation named \"{}\".", name.value),
                            &[*known, name.pos],
                        ),
                        None => {
                            self.known.insert(name.value.clone(), name.pos);
                        }
                    }
                }
                false
            }
            Node::Fragment(_) => false,
            _ => true,
        }
    }
}

// ----- LoneAnonymousOperationRule --------------------------------------------

#[derive(Default)]
struct LoneAnonymousOperation {
    operation_count: usize,
}

impl<'a> Rule<'a> for LoneAnonymousOperation {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::Document(doc) => {
                self.operation_count = doc
                    .definitions
                    .iter()
                    .filter(|d| matches!(d, Definition::Operation(_)))
                    .count();
            }
            Node::Operation(op) if op.name.is_none() && self.operation_count > 1 => {
                cx.report(
                    "This anonymous operation must be the only defined operation.".into(),
                    &[op.pos],
                );
            }
            _ => {}
        }
        true
    }
}

// ----- SingleFieldSubscriptionsRule -------------------------------------------

#[derive(Default)]
struct SingleFieldSubscriptions<'a> {
    fragments: HashMap<&'a str, &'a FragmentDefinition>,
}

impl<'a> SingleFieldSubscriptions<'a> {
    /// `collectFields` on the subscription root, noting `@skip` / `@include`.
    fn collect(
        &self,
        set: &'a SelectionSet,
        grouped: &mut Vec<(&'a str, Vec<&'a crate::gql::parser::Field>)>,
        forbidden: &mut Vec<usize>,
        visited: &mut Vec<&'a str>,
    ) {
        let skip_include = |ds: &'a [Directive], forbidden: &mut Vec<usize>| {
            for d in ds {
                if d.name.value == "skip" || d.name.value == "include" {
                    forbidden.push(d.pos);
                }
            }
        };
        for sel in &set.selections {
            match sel {
                Selection::Field(f) => {
                    skip_include(&f.directives, forbidden);
                    let key = f.response_key();
                    match grouped.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, fs)) => fs.push(f),
                        None => grouped.push((key, vec![f])),
                    }
                }
                Selection::InlineFragment(i) => {
                    skip_include(&i.directives, forbidden);
                    self.collect(&i.selection_set, grouped, forbidden, visited);
                }
                Selection::FragmentSpread(s) => {
                    skip_include(&s.directives, forbidden);
                    let name = s.name.value.as_str();
                    if visited.contains(&name) {
                        continue;
                    }
                    visited.push(name);
                    if let Some(frag) = self.fragments.get(name) {
                        self.collect(&frag.selection_set, grouped, forbidden, visited);
                    }
                }
            }
        }
    }
}

impl<'a> Rule<'a> for SingleFieldSubscriptions<'a> {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::Document(doc) => {
                for d in &doc.definitions {
                    if let Definition::Fragment(f) = d {
                        self.fragments.insert(f.name.value.as_str(), f);
                    }
                }
            }
            Node::Operation(op) if op.operation == OperationType::Subscription => {
                if cx.sch.root(op.operation).is_none() {
                    return true;
                }
                let named = op.name.as_ref().map(|n| n.value.as_str());
                let say = |what: &str| match named {
                    Some(n) => format!("Subscription \"{n}\" {what}"),
                    None => format!("Anonymous Subscription {what}"),
                };
                let mut grouped = Vec::new();
                let mut forbidden = Vec::new();
                self.collect(
                    &op.selection_set,
                    &mut grouped,
                    &mut forbidden,
                    &mut Vec::new(),
                );
                if !forbidden.is_empty() {
                    cx.report(
                        say("must not use `@skip` or `@include` directives in the top level selection."),
                        &forbidden,
                    );
                    return true;
                }
                if grouped.len() > 1 {
                    let extra: Vec<usize> = grouped[1..]
                        .iter()
                        .flat_map(|(_, fs)| fs.iter().map(|f| f.pos))
                        .collect();
                    cx.report(say("must select only one top level field."), &extra);
                }
                for (_, fs) in &grouped {
                    if fs[0].name.value.starts_with("__") {
                        let at: Vec<usize> = fs.iter().map(|f| f.pos).collect();
                        cx.report(
                            say("must not select an introspection top level field."),
                            &at,
                        );
                    }
                }
            }
            _ => {}
        }
        true
    }
}

// ----- KnownTypeNamesRule ----------------------------------------------------

struct KnownTypeNames<'a> {
    type_names: Vec<&'a str>,
}

impl<'a> KnownTypeNames<'a> {
    fn new(cx: &Ctx<'a>, doc: &'a Document) -> Self {
        let mut type_names: Vec<&'a str> = cx.sch.types.keys().copied().collect();
        for d in &doc.definitions {
            if let Definition::TypeSystem {
                keyword,
                name: Some(name),
                is_extension: false,
                ..
            } = d
            {
                if TYPE_DEFINITION_KEYWORDS.contains(&keyword.as_str())
                    && !type_names.contains(&name.value.as_str())
                {
                    type_names.push(&name.value);
                }
            }
        }
        KnownTypeNames { type_names }
    }
}

impl<'a> Rule<'a> for KnownTypeNames<'a> {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::NamedType(name) = n {
            if !self.type_names.contains(&name.value.as_str()) {
                let suggestions = suggestion_list(&name.value, &self.type_names);
                cx.report(
                    format!(
                        "Unknown type \"{}\".{}",
                        name.value,
                        did_you_mean(None, &suggestions)
                    ),
                    &[name.pos],
                );
            }
        }
        true
    }
}

// ----- FragmentsOnCompositeTypesRule -----------------------------------------

struct FragmentsOnCompositeTypes;

impl<'a> Rule<'a> for FragmentsOnCompositeTypes {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::InlineFragment(f) => {
                if let Some(tc) = &f.type_condition {
                    if cx.sch.get(&tc.value).is_some_and(|t| !is_composite(t)) {
                        cx.report(
                            format!(
                                "Fragment cannot condition on non composite type \"{}\".",
                                tc.value
                            ),
                            &[tc.pos],
                        );
                    }
                }
            }
            Node::Fragment(f) => {
                let tc = &f.type_condition;
                if cx.sch.get(&tc.value).is_some_and(|t| !is_composite(t)) {
                    cx.report(
                        format!(
                            "Fragment \"{}\" cannot condition on non composite type \"{}\".",
                            f.name.value, tc.value
                        ),
                        &[tc.pos],
                    );
                }
            }
            _ => {}
        }
        true
    }
}

// ----- VariablesAreInputTypesRule --------------------------------------------

struct VariablesAreInputTypes;

impl<'a> Rule<'a> for VariablesAreInputTypes {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::VariableDefinition(v) = n {
            if cx.sch.type_from_ast(&v.ty).is_some_and(|t| !t.is_input()) {
                cx.report(
                    format!(
                        "Variable \"${}\" cannot be non-input type \"{}\".",
                        v.variable.value, v.ty
                    ),
                    &[v.ty.pos()],
                );
            }
        }
        true
    }
}

// ----- ScalarLeafsRule -------------------------------------------------------

struct ScalarLeafs;

impl<'a> Rule<'a> for ScalarLeafs {
    fn enter(&mut self, cx: &mut Ctx<'a>, ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Field(f) = n {
            if let Some(ty) = ti.get_type() {
                let name = &f.name.value;
                if is_leaf(ty.named()) {
                    if let Some(s) = &f.selection_set {
                        cx.report(
                            format!("Field \"{name}\" must not have a selection since type \"{ty}\" has no subfields."),
                            &[s.pos],
                        );
                    }
                } else {
                    match &f.selection_set {
                        None => cx.report(
                            format!(
                                "Field \"{name}\" of type \"{ty}\" must have a selection of subfields. Did you mean \"{name} {{ ... }}\"?"
                            ),
                            &[f.pos],
                        ),
                        Some(s) if s.selections.is_empty() => cx.report(
                            format!("Field \"{name}\" of type \"{ty}\" must have at least one field selected."),
                            &[f.pos],
                        ),
                        Some(_) => {}
                    }
                }
            }
        }
        true
    }
}

// ----- FieldsOnCorrectTypeRule -----------------------------------------------

struct FieldsOnCorrectType;

impl<'a> Rule<'a> for FieldsOnCorrectType {
    fn enter(&mut self, cx: &mut Ctx<'a>, ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Field(f) = n {
            if let Some(parent) = ti.parent_type() {
                if ti.field_def().is_none() {
                    let name = &f.name.value;
                    let mut suggestion = did_you_mean(
                        Some("to use an inline fragment on"),
                        &suggested_type_names(cx, parent, name),
                    );
                    if suggestion.is_empty() {
                        let names: Vec<&str> = own_fields(parent)
                            .unwrap_or(&[])
                            .iter()
                            .map(|f| f.name.as_str())
                            .collect();
                        suggestion = did_you_mean(None, &suggestion_list(name, &names));
                    }
                    cx.report(
                        format!(
                            "Cannot query field \"{name}\" on type \"{}\".{suggestion}",
                            parent.name()
                        ),
                        &[f.pos],
                    );
                }
            }
        }
        true
    }
}

fn has_field(t: &TypeDef<crate::schema::Resolve>, name: &str) -> bool {
    own_fields(t).is_some_and(|fs| fs.iter().any(|f| f.name == name))
}

fn suggested_type_names(
    cx: &Ctx<'_>,
    ty: &TypeDef<crate::schema::Resolve>,
    field: &str,
) -> Vec<String> {
    if !is_abstract(ty) {
        return Vec::new();
    }
    let mut suggested: Vec<&TypeDef<crate::schema::Resolve>> = Vec::new();
    let mut usage: HashMap<&str, usize> = HashMap::new();
    for possible in cx.sch.possible_types(ty) {
        if !has_field(possible, field) {
            continue;
        }
        if !suggested.iter().any(|t| t.name() == possible.name()) {
            suggested.push(possible);
        }
        usage.insert(possible.name(), 1);
        for iface in cx.sch.interfaces(possible) {
            if !has_field(iface, field) {
                continue;
            }
            if !suggested.iter().any(|t| t.name() == iface.name()) {
                suggested.push(iface);
            }
            *usage.entry(iface.name()).or_insert(0) += 1;
        }
    }
    suggested.sort_by(|a, b| {
        let (ua, ub) = (usage[a.name()], usage[b.name()]);
        if ua != ub {
            return ub.cmp(&ua);
        }
        if is_abstract(a) && cx.sch.is_sub_type(a, b) {
            return std::cmp::Ordering::Less;
        }
        if is_abstract(b) && cx.sch.is_sub_type(b, a) {
            return std::cmp::Ordering::Greater;
        }
        natural_compare(a.name(), b.name())
    });
    suggested.iter().map(|t| t.name().to_string()).collect()
}

// ----- UniqueFragmentNamesRule -----------------------------------------------

#[derive(Default)]
struct UniqueFragmentNames {
    known: HashMap<String, usize>,
}

impl<'a> Rule<'a> for UniqueFragmentNames {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::Operation(_) => false,
            Node::Fragment(f) => {
                match self.known.get(&f.name.value) {
                    Some(known) => cx.report(
                        format!("There can be only one fragment named \"{}\".", f.name.value),
                        &[*known, f.name.pos],
                    ),
                    None => {
                        self.known.insert(f.name.value.clone(), f.name.pos);
                    }
                }
                false
            }
            _ => true,
        }
    }
}

// ----- KnownFragmentNamesRule ------------------------------------------------

struct KnownFragmentNames;

impl<'a> Rule<'a> for KnownFragmentNames {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::FragmentSpread(s) = n {
            if cx.fragment(&s.name.value).is_none() {
                cx.report(
                    format!("Unknown fragment \"{}\".", s.name.value),
                    &[s.name.pos],
                );
            }
        }
        true
    }
}

// ----- NoUnusedFragmentsRule -------------------------------------------------

#[derive(Default)]
struct NoUnusedFragments<'a> {
    used: Vec<&'a str>,
    defs: Vec<&'a FragmentDefinition>,
}

impl<'a> Rule<'a> for NoUnusedFragments<'a> {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::Operation(op) => {
                for f in cx.recursively_referenced_fragments(op) {
                    self.used.push(&f.name.value);
                }
                false
            }
            Node::Fragment(f) => {
                self.defs.push(f);
                false
            }
            _ => true,
        }
    }

    fn leave(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) {
        if let Node::Document(_) = n {
            for f in &self.defs {
                if !self.used.contains(&f.name.value.as_str()) {
                    cx.report(
                        format!("Fragment \"{}\" is never used.", f.name.value),
                        &[f.pos],
                    );
                }
            }
        }
    }
}

// ----- PossibleFragmentSpreadsRule -------------------------------------------

struct PossibleFragmentSpreads;

impl<'a> Rule<'a> for PossibleFragmentSpreads {
    fn enter(&mut self, cx: &mut Ctx<'a>, ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::InlineFragment(f) => {
                let frag_type = ti.get_type().and_then(|t| match t {
                    Ty::Named(t) if is_composite(t) => Some(*t),
                    _ => None,
                });
                if let (Some(frag), Some(parent)) = (frag_type, ti.parent_type()) {
                    if !cx.sch.do_types_overlap(frag, parent) {
                        cx.report(
                            format!(
                                "Fragment cannot be spread here as objects of type \"{}\" can never be of type \"{}\".",
                                parent.name(),
                                frag.name()
                            ),
                            &[f.pos],
                        );
                    }
                }
            }
            Node::FragmentSpread(s) => {
                let frag_type = cx
                    .fragment(&s.name.value)
                    .and_then(|f| cx.sch.get(&f.type_condition.value))
                    .filter(|t| is_composite(t));
                if let (Some(frag), Some(parent)) = (frag_type, ti.parent_type()) {
                    if !cx.sch.do_types_overlap(frag, parent) {
                        cx.report(
                            format!(
                                "Fragment \"{}\" cannot be spread here as objects of type \"{}\" can never be of type \"{}\".",
                                s.name.value,
                                parent.name(),
                                frag.name()
                            ),
                            &[s.pos],
                        );
                    }
                }
            }
            _ => {}
        }
        true
    }
}

// ----- NoFragmentCyclesRule --------------------------------------------------

#[derive(Default)]
struct NoFragmentCycles<'a> {
    visited: Vec<&'a str>,
    spread_path: Vec<&'a crate::gql::parser::FragmentSpread>,
    index_by_name: HashMap<&'a str, usize>,
}

impl<'a> NoFragmentCycles<'a> {
    fn detect(&mut self, cx: &mut Ctx<'a>, fragment: &'a FragmentDefinition) {
        let name = fragment.name.value.as_str();
        if self.visited.contains(&name) {
            return;
        }
        self.visited.push(name);
        let spreads = cx.fragment_spreads(&fragment.selection_set);
        if spreads.is_empty() {
            return;
        }
        self.index_by_name.insert(name, self.spread_path.len());
        for spread in spreads {
            let spread_name = spread.name.value.as_str();
            let cycle_index = self.index_by_name.get(spread_name).copied();
            self.spread_path.push(spread);
            match cycle_index {
                None => {
                    if let Some(f) = cx.fragment(spread_name) {
                        self.detect(cx, f);
                    }
                }
                Some(i) => {
                    let cycle = &self.spread_path[i..];
                    let via: Vec<String> = cycle[..cycle.len() - 1]
                        .iter()
                        .map(|s| format!("\"{}\"", s.name.value))
                        .collect();
                    let via = if via.is_empty() {
                        ".".to_string()
                    } else {
                        format!(" via {}.", via.join(", "))
                    };
                    let positions: Vec<usize> = cycle.iter().map(|s| s.pos).collect();
                    cx.report(
                        format!("Cannot spread fragment \"{spread_name}\" within itself{via}"),
                        &positions,
                    );
                }
            }
            self.spread_path.pop();
        }
        self.index_by_name.remove(name);
    }
}

impl<'a> Rule<'a> for NoFragmentCycles<'a> {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::Operation(_) => false,
            Node::Fragment(f) => {
                self.detect(cx, f);
                false
            }
            _ => true,
        }
    }
}

// ----- UniqueVariableNamesRule -----------------------------------------------

struct UniqueVariableNames;

impl<'a> Rule<'a> for UniqueVariableNames {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Operation(op) = n {
            let mut groups: IndexMap<&str, Vec<usize>> = IndexMap::new();
            for v in &op.variables {
                groups
                    .entry(v.variable.value.as_str())
                    .or_default()
                    .push(v.variable.pos);
            }
            for (name, dollars) in groups {
                if dollars.len() > 1 {
                    let positions: Vec<usize> =
                        dollars.iter().map(|d| cx.variable_name_pos(*d)).collect();
                    cx.report(
                        format!("There can be only one variable named \"${name}\"."),
                        &positions,
                    );
                }
            }
        }
        true
    }
}

// ----- NoUndefinedVariablesRule ----------------------------------------------

struct NoUndefinedVariables;

impl<'a> Rule<'a> for NoUndefinedVariables {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Operation(op) = n {
            let defined: Vec<&str> = op
                .variables
                .iter()
                .map(|v| v.variable.value.as_str())
                .collect();
            for usage in cx.recursive_variable_usages(op) {
                if usage.fragment_var.is_some() {
                    continue;
                }
                let name = &usage.node.value;
                if !defined.contains(&name.as_str()) {
                    let message = match &op.name {
                        Some(op_name) => format!(
                            "Variable \"${name}\" is not defined by operation \"{}\".",
                            op_name.value
                        ),
                        None => format!("Variable \"${name}\" is not defined."),
                    };
                    cx.report(message, &[usage.node.pos, op.pos]);
                }
            }
        }
        true
    }
}

// ----- NoUnusedVariablesRule -------------------------------------------------

struct NoUnusedVariables;

impl<'a> Rule<'a> for NoUnusedVariables {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Fragment(f) = n {
            let usages = cx.variable_usages(Node::Fragment(f));
            for v in &f.variables {
                let name = &v.variable.value;
                if !usages.iter().any(|u| &u.node.value == name) {
                    cx.report(
                        format!(
                            "Variable \"${name}\" is never used in fragment \"{}\".",
                            f.name.value
                        ),
                        &[v.pos],
                    );
                }
            }
        }
        if let Node::Operation(op) = n {
            let usages = cx.recursive_variable_usages(op);
            for v in &op.variables {
                let name = &v.variable.value;
                if !usages
                    .iter()
                    .any(|u| u.fragment_var.is_none() && &u.node.value == name)
                {
                    let message = match &op.name {
                        Some(op_name) => {
                            format!(
                                "Variable \"${name}\" is never used in operation \"{}\".",
                                op_name.value
                            )
                        }
                        None => format!("Variable \"${name}\" is never used."),
                    };
                    cx.report(message, &[v.pos]);
                }
            }
        }
        true
    }
}

// ----- KnownDirectivesRule ---------------------------------------------------

struct KnownDirectives;

impl<'a> Rule<'a> for KnownDirectives {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Directive(d, location) = n {
            let name = &d.name.value;
            match cx.sch.directive(name) {
                None => cx.report(format!("Unknown directive \"@{name}\"."), &[d.pos]),
                Some(def) => {
                    if !def.locations.iter().any(|l| l == location) {
                        cx.report(
                            format!("Directive \"@{name}\" may not be used on {location}."),
                            &[d.pos],
                        );
                    }
                }
            }
        }
        true
    }
}

// ----- UniqueDirectivesPerLocationRule ---------------------------------------

struct UniqueDirectivesPerLocation;

impl<'a> Rule<'a> for UniqueDirectivesPerLocation {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        let directives: &[Directive] = match n {
            Node::Operation(o) => &o.directives,
            Node::VariableDefinition(v) => &v.directives,
            Node::Field(f) => &f.directives,
            Node::FragmentSpread(f) => &f.directives,
            Node::InlineFragment(f) => &f.directives,
            Node::Fragment(f) => &f.directives,
            _ => return true,
        };
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for d in directives {
            let name = d.name.value.as_str();
            if cx.sch.directive(name).is_some_and(|def| !def.repeatable) {
                match seen.get(name) {
                    Some(first) => cx.report(
                        format!(
                            "The directive \"@{name}\" can only be used once at this location."
                        ),
                        &[*first, d.pos],
                    ),
                    None => {
                        seen.insert(name, d.pos);
                    }
                }
            }
        }
        true
    }
}

// ----- DeferStreamDirectiveOnRootFieldRule -----------------------------------

struct DeferStreamDirectiveOnRootField;

impl<'a> Rule<'a> for DeferStreamDirectiveOnRootField {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Operation(op) = n {
            if matches!(
                op.operation,
                OperationType::Subscription | OperationType::Mutation
            ) {
                if let Some(root) = cx.sch.root(op.operation) {
                    let mut visited = Vec::new();
                    forbid_defer_stream(
                        cx,
                        op.operation.as_str(),
                        root.name(),
                        &op.selection_set,
                        &mut visited,
                    );
                }
            }
        }
        true
    }
}

fn find_directive<'d>(directives: &'d [Directive], name: &str) -> Option<&'d Directive> {
    directives.iter().find(|d| d.name.value == name)
}

fn forbid_defer_stream<'a>(
    cx: &mut Ctx<'a>,
    op: &str,
    root: &str,
    set: &'a SelectionSet,
    visited: &mut Vec<&'a str>,
) {
    for sel in &set.selections {
        match sel {
            Selection::Field(f) => {
                if let Some(stream) = find_directive(&f.directives, "stream") {
                    cx.report(
                        format!("Stream directive cannot be used on root {op} type \"{root}\"."),
                        &[stream.pos],
                    );
                }
            }
            Selection::FragmentSpread(s) => {
                let name = s.name.value.as_str();
                if visited.contains(&name) {
                    continue;
                }
                if let Some(fragment) = cx.fragment(name) {
                    if let Some(defer) = find_directive(&s.directives, "defer") {
                        cx.report(
                            format!("Defer directive cannot be used on root {op} type \"{root}\"."),
                            &[defer.pos],
                        );
                    }
                    forbid_defer_stream(cx, op, root, &fragment.selection_set, visited);
                }
                visited.push(name);
            }
            Selection::InlineFragment(i) => {
                if let Some(defer) = find_directive(&i.directives, "defer") {
                    cx.report(
                        format!("Defer directive cannot be used on root {op} type \"{root}\"."),
                        &[defer.pos],
                    );
                }
                forbid_defer_stream(cx, op, root, &i.selection_set, visited);
            }
        }
    }
}

// ----- DeferStreamDirectiveOnValidOperationsRule -----------------------------

struct DeferStreamDirectiveOnValidOperations;

fn if_argument(d: &Directive) -> Option<&Argument> {
    d.arguments.iter().find(|a| a.name.value == "if")
}

fn if_argument_can_be_false(d: &Directive) -> bool {
    match if_argument(d).map(|a| &a.value.value) {
        None => false,
        Some(Value::Boolean(b)) => !b,
        Some(Value::Variable(_)) => true,
        Some(_) => false,
    }
}

impl<'a> Rule<'a> for DeferStreamDirectiveOnValidOperations {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Operation(op) = n {
            if op.operation == OperationType::Subscription {
                let mut visited = Vec::new();
                forbid_unconditional_defer_stream(cx, &op.selection_set, &[], &mut visited);
            }
        }
        true
    }
}

fn forbid_unconditional_defer_stream<'a>(
    cx: &mut Ctx<'a>,
    set: &'a SelectionSet,
    parents: &[usize],
    visited: &mut Vec<&'a str>,
) {
    for sel in &set.selections {
        let directives: &[Directive] = match sel {
            Selection::Field(f) => &f.directives,
            Selection::FragmentSpread(s) => &s.directives,
            Selection::InlineFragment(i) => &i.directives,
        };
        if let Some(skip) = find_directive(directives, "skip") {
            let can_skip = !matches!(
                if_argument(skip).map(|a| &a.value.value),
                Some(Value::Boolean(false))
            );
            if can_skip {
                continue;
            }
        }
        if let Some(include) = find_directive(directives, "include") {
            let can_skip = match if_argument(include).map(|a| &a.value.value) {
                None => false,
                Some(Value::Boolean(b)) => !b,
                Some(_) => true,
            };
            if can_skip {
                continue;
            }
        }
        for d in directives {
            let which = match d.name.value.as_str() {
                "defer" => "Defer directive not supported on subscription operations. Disable `@defer` by setting the `if` argument to `false`.",
                "stream" => "Stream directive not supported on subscription operations. Disable `@stream` by setting the `if` argument to `false`.",
                _ => continue,
            };
            if !if_argument_can_be_false(d) {
                let mut positions = vec![d.pos];
                positions.extend_from_slice(parents);
                cx.report(which.into(), &positions);
            }
        }
        match sel {
            Selection::FragmentSpread(s) => {
                let name = s.name.value.as_str();
                if visited.contains(&name) {
                    continue;
                }
                visited.push(name);
                if let Some(fragment) = cx.fragment(name) {
                    let mut parents2 = vec![s.pos];
                    parents2.extend_from_slice(parents);
                    forbid_unconditional_defer_stream(
                        cx,
                        &fragment.selection_set,
                        &parents2,
                        visited,
                    );
                }
            }
            Selection::Field(Field {
                selection_set: Some(s),
                ..
            }) => forbid_unconditional_defer_stream(cx, s, parents, visited),
            Selection::InlineFragment(i) => {
                forbid_unconditional_defer_stream(cx, &i.selection_set, parents, visited)
            }
            Selection::Field(_) => {}
        }
    }
}

// ----- DeferStreamDirectiveLabelRule -----------------------------------------

#[derive(Default)]
struct DeferStreamDirectiveLabel {
    known: HashMap<String, usize>,
}

impl<'a> Rule<'a> for DeferStreamDirectiveLabel {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Directive(d, _) = n {
            let name = d.name.value.as_str();
            if name == "defer" || name == "stream" {
                let label = d
                    .arguments
                    .iter()
                    .find(|a| a.name.value == "label")
                    .map(|a| &a.value.value);
                match label {
                    None | Some(Value::Null) => {}
                    Some(Value::String { value, .. }) => match self.known.get(value) {
                        Some(known) => cx.report(
                            "Value for arguments \"defer(label:)\" and \"stream(label:)\" must be unique across all Defer/Stream directive usages.".into(),
                            &[*known, d.pos],
                        ),
                        None => {
                            self.known.insert(value.clone(), d.pos);
                        }
                    },
                    Some(_) => cx.report(format!("Argument \"@{name}(label:)\" must be a static string."), &[d.pos]),
                }
            }
        }
        true
    }
}

// ----- StreamDirectiveOnListFieldRule ----------------------------------------

struct StreamDirectiveOnListField;

impl<'a> Rule<'a> for StreamDirectiveOnListField {
    fn enter(&mut self, cx: &mut Ctx<'a>, ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Directive(d, _) = n {
            if let (Some(field), Some(parent)) = (ti.field_def(), ti.parent_type()) {
                let is_list = match &field.def.ty {
                    TypeRef::List(_) => true,
                    TypeRef::NonNull(t) => matches!(**t, TypeRef::List(_)),
                    TypeRef::Named(_) => false,
                };
                if d.name.value == "stream" && !is_list {
                    cx.report(
                        format!(
                            "Directive \"@stream\" cannot be used on non-list field \"{}.{}\".",
                            parent.name(),
                            field.def.name
                        ),
                        &[d.pos],
                    );
                }
            }
        }
        true
    }
}

// ----- KnownArgumentNamesRule ------------------------------------------------

struct KnownArgumentNames;

impl<'a> Rule<'a> for KnownArgumentNames {
    fn enter(&mut self, cx: &mut Ctx<'a>, ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::Directive(d, _) => {
                if let Some(def) = cx.sch.directive(&d.name.value) {
                    let known: Vec<&str> = def.args.iter().map(|a| a.name.as_str()).collect();
                    for arg in &d.arguments {
                        if !known.contains(&arg.name.value.as_str()) {
                            let suggestions = suggestion_list(&arg.name.value, &known);
                            cx.report(
                                format!(
                                    "Unknown argument \"{}\" on directive \"@{}\".{}",
                                    arg.name.value,
                                    d.name.value,
                                    did_you_mean(None, &suggestions)
                                ),
                                &[arg.pos],
                            );
                        }
                    }
                }
                false
            }
            Node::FragmentArgument(arg) => {
                if let Some(fragment) = ti.fragment_signature() {
                    if !fragment
                        .variables
                        .iter()
                        .any(|v| v.variable.value == arg.name.value)
                    {
                        let names: Vec<&str> = fragment
                            .variables
                            .iter()
                            .map(|v| v.variable.value.as_str())
                            .collect();
                        let suggestions = suggestion_list(&arg.name.value, &names);
                        cx.report(
                            format!(
                                "Unknown argument \"{}\" on fragment \"{}\".{}",
                                arg.name.value,
                                fragment.name.value,
                                did_you_mean(None, &suggestions)
                            ),
                            &[arg.pos],
                        );
                    }
                }
                true
            }
            Node::Argument(arg) => {
                if let (None, Some(field)) = (ti.argument(), ti.field_def()) {
                    let names: Vec<&str> = field.def.args.iter().map(|a| a.name.as_str()).collect();
                    let suggestions = suggestion_list(&arg.name.value, &names);
                    cx.report(
                        format!(
                            "Unknown argument \"{}\" on field \"{field}\".{}",
                            arg.name.value,
                            did_you_mean(None, &suggestions)
                        ),
                        &[arg.pos],
                    );
                }
                true
            }
            _ => true,
        }
    }
}

// ----- UniqueArgumentNamesRule -----------------------------------------------

struct UniqueArgumentNames;

impl<'a> Rule<'a> for UniqueArgumentNames {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        let args: &[Argument] = match n {
            Node::Field(f) => &f.arguments,
            Node::Directive(d, _) => &d.arguments,
            _ => return true,
        };
        let mut groups: IndexMap<&str, Vec<usize>> = IndexMap::new();
        for a in args {
            groups
                .entry(a.name.value.as_str())
                .or_default()
                .push(a.name.pos);
        }
        for (name, positions) in groups {
            if positions.len() > 1 {
                cx.report(
                    format!("There can be only one argument named \"{name}\"."),
                    &positions,
                );
            }
        }
        true
    }
}

// ----- ValuesOfCorrectTypeRule -----------------------------------------------

struct ValuesOfCorrectType;

impl<'a> Rule<'a> for ValuesOfCorrectType {
    fn enter(&mut self, cx: &mut Ctx<'a>, ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Value(v) = n {
            let ty = match v.value {
                Value::List(_) => ti.parent_input_type(),
                _ => ti.input_type(),
            };
            if let Some(ty) = ty {
                let mut errors = Vec::new();
                check_literal(cx.sch, v, ty, &mut errors);
                for (message, pos) in errors {
                    match pos {
                        Some(p) => cx.report(message, &[p]),
                        None => cx.report(message, &[]),
                    }
                }
            }
            return false;
        }
        true
    }
}

// ----- ProvidedRequiredArgumentsRule -----------------------------------------

struct ProvidedRequiredArguments;

impl<'a> Rule<'a> for ProvidedRequiredArguments {
    fn leave(&mut self, cx: &mut Ctx<'a>, ti: &TypeInfo<'a>, n: Node<'a>) {
        match n {
            Node::Directive(d, _) => {
                if let Some(def) = cx.sch.directive(&d.name.value) {
                    for arg in &def.args {
                        let required =
                            matches!(arg.ty, TypeRef::NonNull(_)) && arg.default.is_none();
                        if required && !d.arguments.iter().any(|a| a.name.value == arg.name) {
                            cx.report(
                                format!(
                                    "Argument \"@{}({}:)\" of type \"{}\" is required, but it was not provided.",
                                    d.name.value, arg.name, arg.ty
                                ),
                                &[d.pos],
                            );
                        }
                    }
                }
            }
            Node::Field(f) => {
                if let Some(field) = ti.field_def() {
                    for arg in &field.def.args {
                        let required =
                            matches!(arg.ty, TypeRef::NonNull(_)) && arg.default.is_none();
                        if required && !f.arguments.iter().any(|a| a.name.value == arg.name) {
                            cx.report(
                                format!(
                                    "Argument \"{field}({}:)\" of type \"{}\" is required, but it was not provided.",
                                    arg.name, arg.ty
                                ),
                                &[f.pos],
                            );
                        }
                    }
                }
            }
            Node::FragmentSpread(spread) => {
                if let Some(fragment) = ti.fragment_signature() {
                    for v in &fragment.variables {
                        let name = &v.variable.value;
                        let required = matches!(v.ty, crate::gql::parser::TypeNode::NonNull(..))
                            && v.default.is_none();
                        if required && !spread.arguments.iter().any(|a| &a.name.value == name) {
                            // `inspect(typeFromAST(...))`
                            let ty = match cx.sch.type_from_ast(&v.ty) {
                                Some(t) => t.to_string(),
                                None => "undefined".into(),
                            };
                            cx.report(
                                format!(
                                    "Fragment \"{}\" argument \"{name}\" of type \"{ty}\" is required, but it was not provided.",
                                    spread.name.value
                                ),
                                &[spread.pos],
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

// ----- VariablesInAllowedPositionRule ----------------------------------------

#[derive(Default)]
struct VariablesInAllowedPosition<'a> {
    var_defs: HashMap<&'a str, &'a crate::gql::parser::VariableDefinition>,
}

impl<'a> Rule<'a> for VariablesInAllowedPosition<'a> {
    fn enter(&mut self, _cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::Operation(_) => self.var_defs.clear(),
            Node::VariableDefinition(v) => {
                self.var_defs.insert(&v.variable.value, v);
            }
            _ => {}
        }
        true
    }

    fn leave(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) {
        if let Node::Operation(op) = n {
            for usage in cx.recursive_variable_usages(op) {
                let name = usage.node.value.as_str();
                let var_def = usage
                    .fragment_var
                    .or_else(|| self.var_defs.get(name).copied());
                let (Some(var_def), Some(ty)) = (var_def, &usage.ty) else {
                    continue;
                };
                let Some(var_type) = cx.sch.type_from_ast(&var_def.ty) else {
                    continue;
                };
                let var_default = var_def
                    .default
                    .as_ref()
                    .is_some_and(|d| !matches!(d.value, Value::Null));
                if !allowed_variable_usage(cx, &var_type, var_default, ty, usage.has_default) {
                    cx.report(
                        format!("Variable \"${name}\" of type \"{var_type}\" used in position expecting type \"{ty}\"."),
                        &[var_def.pos, usage.node.pos],
                    );
                }
                if let Some(parent) = usage.parent_one_of {
                    if !matches!(var_type, Ty::NonNull(_)) {
                        cx.report(
                            format!("Variable \"${name}\" is of type \"{var_type}\" but must be non-nullable to be used for OneOf Input Object \"{parent}\"."),
                            &[var_def.pos, usage.node.pos],
                        );
                    }
                }
            }
        }
    }
}

fn allowed_variable_usage<'a>(
    cx: &Ctx<'a>,
    var_type: &Ty<'a>,
    var_has_non_null_default: bool,
    location_type: &Ty<'a>,
    location_has_default: bool,
) -> bool {
    if let (Ty::NonNull(nullable_location), false) =
        (location_type, matches!(var_type, Ty::NonNull(_)))
    {
        if !var_has_non_null_default && !location_has_default {
            return false;
        }
        return cx.sch.is_type_sub_type_of(var_type, nullable_location);
    }
    cx.sch.is_type_sub_type_of(var_type, location_type)
}

// ----- OverlappingFieldsCanBeMergedRule --------------------------------------

#[derive(Default)]
struct OverlappingFieldsCanBeMerged<'a> {
    state: Overlap<'a>,
}

impl<'a> Rule<'a> for OverlappingFieldsCanBeMerged<'a> {
    fn enter(&mut self, cx: &mut Ctx<'a>, ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::SelectionSet(set) = n {
            let conflicts = self.state.selection_set(cx, ti.parent_type(), set);
            for (message, positions) in std::mem::take(&mut self.state.reported) {
                cx.report(message, &positions);
            }
            for (response_name, reason, fields1, fields2) in conflicts {
                let positions: Vec<usize> = fields1
                    .iter()
                    .chain(fields2.iter())
                    .map(|f| f.pos)
                    .collect();
                cx.report(
                    format!(
                        "Fields \"{response_name}\" conflict because {}. Use different aliases on the fields to fetch both if this was intentional.",
                        reason_message(&reason)
                    ),
                    &positions,
                );
            }
        }
        true
    }
}

// ----- UniqueInputFieldNamesRule ---------------------------------------------

#[derive(Default)]
struct UniqueInputFieldNames<'a> {
    stack: Vec<HashMap<&'a str, usize>>,
    known: HashMap<&'a str, usize>,
}

impl<'a> Rule<'a> for UniqueInputFieldNames<'a> {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        match n {
            Node::Value(v) if matches!(v.value, Value::Object(_)) => {
                self.stack.push(std::mem::take(&mut self.known));
            }
            Node::ObjectField(f) => {
                let name = f.name.value.as_str();
                match self.known.get(name) {
                    Some(known) => cx.report(
                        format!("There can be only one input field named \"{name}\"."),
                        &[*known, f.name.pos],
                    ),
                    None => {
                        self.known.insert(name, f.name.pos);
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn leave(&mut self, _cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) {
        if let Node::Value(v) = n {
            if matches!(v.value, Value::Object(_)) {
                self.known = self.stack.pop().unwrap_or_default();
            }
        }
    }
}

// ----- MaxIntrospectionDepthRule ---------------------------------------------

struct MaxIntrospectionDepth;

const MAX_LISTS_DEPTH: usize = 3;

enum DepthNode<'a> {
    Selection(&'a Selection),
    Fragment(&'a FragmentDefinition),
}

fn check_depth<'a>(
    cx: &Ctx<'a>,
    node: DepthNode<'a>,
    visited: &mut Vec<&'a str>,
    mut depth: usize,
) -> bool {
    let set = match node {
        DepthNode::Selection(Selection::FragmentSpread(s)) => {
            let name = s.name.value.as_str();
            if visited.contains(&name) {
                return false;
            }
            let Some(fragment) = cx.fragment(name) else {
                return false;
            };
            visited.push(name);
            let r = check_depth(cx, DepthNode::Fragment(fragment), visited, depth);
            visited.retain(|v| *v != name);
            return r;
        }
        DepthNode::Selection(Selection::Field(f)) => {
            if matches!(
                f.name.value.as_str(),
                "fields" | "interfaces" | "possibleTypes" | "inputFields"
            ) {
                depth += 1;
                if depth >= MAX_LISTS_DEPTH {
                    return true;
                }
            }
            f.selection_set.as_ref()
        }
        DepthNode::Selection(Selection::InlineFragment(i)) => Some(&i.selection_set),
        DepthNode::Fragment(f) => Some(&f.selection_set),
    };
    if let Some(set) = set {
        for child in &set.selections {
            if check_depth(cx, DepthNode::Selection(child), visited, depth) {
                return true;
            }
        }
    }
    false
}

impl<'a> Rule<'a> for MaxIntrospectionDepth {
    fn enter(&mut self, cx: &mut Ctx<'a>, _ti: &TypeInfo<'a>, n: Node<'a>) -> bool {
        if let Node::Field(f) = n {
            if f.name.value == "__schema" || f.name.value == "__type" {
                let field_depth = check_field_depth(cx, f);
                if field_depth {
                    cx.report("Maximum introspection depth exceeded".into(), &[f.pos]);
                    return false;
                }
            }
        }
        true
    }
}

/// `checkDepth(fieldNode)` for the `__schema` / `__type` field itself.
fn check_field_depth<'a>(cx: &Ctx<'a>, f: &'a Field) -> bool {
    let mut visited = Vec::new();
    // the field's own name is `__schema` / `__type`: no depth step
    match &f.selection_set {
        Some(set) => set
            .selections
            .iter()
            .any(|child| check_depth(cx, DepthNode::Selection(child), &mut visited, 0)),
        None => false,
    }
}
