//! `OverlappingFieldsCanBeMergedRule`, ported from graphql-js 17.0.2,
//! fragment arguments included: a spread of a known fragment `F` has the key
//! `F(a: 1)` (its arguments, printed sorted) and a variable map (the values
//! its fragment's variables take), which arguments are compared through; an
//! unknown fragment's spreads share the key `""`.

use std::collections::HashMap;
use std::rc::Rc;

use indexmap::IndexMap;

use crate::gql::parser::{
    Argument, Field, FragmentSpread, ObjectField, Selection, SelectionSet, Value, ValueNode,
};
use crate::ir::TypeRef;

use super::types::{is_leaf, is_object, own_fields, Sch, TDef};
use super::values::same_value;
use super::Ctx;

/// `[parentType, node, fieldDef]`.
#[derive(Clone)]
struct FieldEntry<'a> {
    parent: Option<&'a TDef>,
    node: &'a Field,
    def_ty: Option<&'a TypeRef>,
}

type FieldMap<'a> = IndexMap<&'a str, Vec<FieldEntry<'a>>>;

/// The values a fragment's variables take (`varMap`).
type VarMap = Option<Rc<HashMap<String, ValueNode>>>;

#[derive(Clone)]
struct Spread<'a> {
    key: String,
    node: &'a FragmentSpread,
    var_map: VarMap,
}

struct Collected<'a> {
    id: usize,
    fields: FieldMap<'a>,
    spreads: Vec<Spread<'a>>,
}

#[derive(Debug, Clone)]
pub(super) enum Reason {
    Message(String),
    Sub(Vec<(String, Reason)>),
}

/// `[[responseName, reason], fields1, fields2]`.
pub(super) type Conflict<'a> = (String, Reason, Vec<&'a Field>, Vec<&'a Field>);

pub(super) fn reason_message(r: &Reason) -> String {
    match r {
        Reason::Message(m) => m.clone(),
        Reason::Sub(list) => list
            .iter()
            .map(|(name, sub)| {
                format!(
                    "subfields \"{name}\" conflict because {}",
                    reason_message(sub)
                )
            })
            .collect::<Vec<_>>()
            .join(" and "),
    }
}

#[derive(Default)]
pub(super) struct Overlap<'a> {
    cache: HashMap<*const SelectionSet, Rc<Collected<'a>>>,
    next_id: usize,
    /// `comparedFieldsAndFragmentPairs`: (field map, spread key) → weakly present.
    compared_fields_and_fragments: HashMap<(usize, String), bool>,
    /// `comparedFragmentPairs`.
    compared_fragments: HashMap<(String, String), bool>,
    /// Errors reported as the conflicts are found (spreads of one fragment
    /// with different arguments), before the conflicts themselves.
    pub reported: Vec<(String, Vec<usize>)>,
}

fn ordered_has(map: &HashMap<(usize, String), bool>, a: usize, b: &str, weak: bool) -> bool {
    match map.get(&(a, b.to_string())) {
        None => false,
        Some(r) => weak || weak == *r,
    }
}

/// `replaceFragmentVariables`.
fn replace(v: &ValueNode, vm: &VarMap) -> ValueNode {
    let Some(vm) = vm else {
        return v.clone();
    };
    match &v.value {
        Value::Variable(n) => vm.get(&n.value).cloned().unwrap_or_else(|| v.clone()),
        Value::List(items) => ValueNode {
            value: Value::List(
                items
                    .iter()
                    .map(|i| replace(i, &Some(vm.clone())))
                    .collect(),
            ),
            pos: v.pos,
        },
        Value::Object(fields) => ValueNode {
            value: Value::Object(
                fields
                    .iter()
                    .map(|f| ObjectField {
                        name: f.name.clone(),
                        value: replace(&f.value, &Some(vm.clone())),
                        pos: f.pos,
                    })
                    .collect(),
            ),
            pos: v.pos,
        },
        _ => v.clone(),
    }
}

/// `sameArguments`.
fn arguments_same(a: &[Argument], vm1: &VarMap, b: &[Argument], vm2: &VarMap) -> bool {
    if a.is_empty() {
        return b.is_empty();
    }
    if b.is_empty() || a.len() != b.len() {
        return false;
    }
    a.iter().all(
        |a1| match b.iter().rev().find(|b1| b1.name.value == a1.name.value) {
            None => false,
            Some(b1) => same_value(&replace(&a1.value, vm1), &replace(&b1.value, vm2)),
        },
    )
}

fn do_types_conflict(sch: &Sch<'_>, a: &TypeRef, b: &TypeRef) -> bool {
    match (a, b) {
        (TypeRef::List(a), TypeRef::List(b)) => do_types_conflict(sch, a, b),
        (TypeRef::List(_), _) | (_, TypeRef::List(_)) => true,
        (TypeRef::NonNull(a), TypeRef::NonNull(b)) => do_types_conflict(sch, a, b),
        (TypeRef::NonNull(_), _) | (_, TypeRef::NonNull(_)) => true,
        (TypeRef::Named(a), TypeRef::Named(b)) => {
            let leaf = |n: &str| sch.ir.types.get(n).is_some_and(is_leaf);
            if leaf(a) || leaf(b) {
                a != b
            } else {
                false
            }
        }
    }
}

impl<'a> Overlap<'a> {
    /// The rule's `SelectionSet` visitor.
    pub fn selection_set(
        &mut self,
        cx: &Ctx<'a>,
        parent: Option<&'a TDef>,
        set: &'a SelectionSet,
    ) -> Vec<Conflict<'a>> {
        let mut conflicts = Vec::new();
        let c = self.fields_and_spreads(cx, parent, set, &None);
        self.collect_within(cx, &mut conflicts, &c.fields);
        let spreads = &c.spreads;
        for i in 0..spreads.len() {
            self.between_fields_and_fragment(cx, &mut conflicts, false, &c, &spreads[i]);
            for j in i + 1..spreads.len() {
                self.between_fragments(cx, &mut conflicts, false, &spreads[i], &spreads[j]);
            }
        }
        conflicts
    }

    fn fields_and_spreads(
        &mut self,
        cx: &Ctx<'a>,
        parent: Option<&'a TDef>,
        set: &'a SelectionSet,
        var_map: &VarMap,
    ) -> Rc<Collected<'a>> {
        if let Some(c) = self.cache.get(&(set as *const _)) {
            return c.clone();
        }
        let mut fields = FieldMap::new();
        let mut spreads: IndexMap<String, Spread<'a>> = IndexMap::new();
        collect(cx, parent, set, &mut fields, &mut spreads, var_map);
        let c = Rc::new(Collected {
            id: self.next_id,
            fields,
            spreads: spreads.into_values().collect(),
        });
        self.next_id += 1;
        self.cache.insert(set as *const _, c.clone());
        c
    }

    fn referenced(
        &mut self,
        cx: &Ctx<'a>,
        name: &str,
        var_map: &VarMap,
    ) -> Option<Rc<Collected<'a>>> {
        let fragment = cx.fragment(name)?;
        if let Some(c) = self.cache.get(&(&fragment.selection_set as *const _)) {
            return Some(c.clone());
        }
        let ty = cx.sch.get(&fragment.type_condition.value);
        Some(self.fields_and_spreads(cx, ty, &fragment.selection_set, var_map))
    }

    fn collect_within(
        &mut self,
        cx: &Ctx<'a>,
        conflicts: &mut Vec<Conflict<'a>>,
        fields: &FieldMap<'a>,
    ) {
        for (response_name, list) in fields {
            if list.len() > 1 {
                for i in 0..list.len() {
                    for j in i + 1..list.len() {
                        if let Some(c) = self.find_conflict(
                            cx,
                            false,
                            response_name,
                            &list[i],
                            &None,
                            &list[j],
                            &None,
                        ) {
                            conflicts.push(c);
                        }
                    }
                }
            }
        }
    }

    fn between_fields_and_fragment(
        &mut self,
        cx: &Ctx<'a>,
        conflicts: &mut Vec<Conflict<'a>>,
        exclusive: bool,
        c1: &Collected<'a>,
        spread: &Spread<'a>,
    ) {
        if ordered_has(
            &self.compared_fields_and_fragments,
            c1.id,
            &spread.key,
            exclusive,
        ) {
            return;
        }
        self.compared_fields_and_fragments
            .insert((c1.id, spread.key.clone()), exclusive);
        let Some(c2) = self.referenced(cx, &spread.node.name.value, &spread.var_map) else {
            return;
        };
        if c1.id == c2.id {
            return;
        }
        self.collect_between(
            cx,
            conflicts,
            exclusive,
            &c1.fields,
            &None,
            &c2.fields,
            &spread.var_map,
        );
        for s in &c2.spreads {
            self.between_fields_and_fragment(cx, conflicts, exclusive, c1, s);
        }
    }

    fn between_fragments(
        &mut self,
        cx: &Ctx<'a>,
        conflicts: &mut Vec<Conflict<'a>>,
        exclusive: bool,
        s1: &Spread<'a>,
        s2: &Spread<'a>,
    ) {
        if s1.key == s2.key {
            return;
        }
        if s1.node.name.value == s2.node.name.value
            && !arguments_same(
                &s1.node.arguments,
                &s1.var_map,
                &s2.node.arguments,
                &s2.var_map,
            )
        {
            self.reported.push((
                format!(
                    "Spreads \"{}\" conflict because {} and {} have different fragment arguments.",
                    s1.node.name.value, s1.key, s2.key
                ),
                vec![s1.node.pos, s2.node.pos],
            ));
            return;
        }
        let pair = if s1.key < s2.key {
            (s1.key.clone(), s2.key.clone())
        } else {
            (s2.key.clone(), s1.key.clone())
        };
        if let Some(r) = self.compared_fragments.get(&pair) {
            if exclusive || exclusive == *r {
                return;
            }
        }
        self.compared_fragments.insert(pair, exclusive);
        if cx.fragment(&s1.node.name.value).is_none() || cx.fragment(&s2.node.name.value).is_none()
        {
            return;
        }
        let (Some(c1), Some(c2)) = (
            self.referenced(cx, &s1.node.name.value, &s1.var_map),
            self.referenced(cx, &s2.node.name.value, &s2.var_map),
        ) else {
            return;
        };
        self.collect_between(
            cx,
            conflicts,
            exclusive,
            &c1.fields,
            &s1.var_map,
            &c2.fields,
            &s2.var_map,
        );
        for r2 in &c2.spreads {
            self.between_fragments(cx, conflicts, exclusive, s1, r2);
        }
        for r1 in &c1.spreads {
            self.between_fragments(cx, conflicts, exclusive, r1, s2);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn between_sub_selection_sets(
        &mut self,
        cx: &Ctx<'a>,
        exclusive: bool,
        p1: Option<&'a TDef>,
        set1: &'a SelectionSet,
        vm1: &VarMap,
        p2: Option<&'a TDef>,
        set2: &'a SelectionSet,
        vm2: &VarMap,
    ) -> Vec<Conflict<'a>> {
        let mut conflicts = Vec::new();
        let c1 = self.fields_and_spreads(cx, p1, set1, vm1);
        let c2 = self.fields_and_spreads(cx, p2, set2, vm2);
        self.collect_between(
            cx,
            &mut conflicts,
            exclusive,
            &c1.fields,
            vm1,
            &c2.fields,
            vm2,
        );
        for s2 in &c2.spreads {
            self.between_fields_and_fragment(cx, &mut conflicts, exclusive, &c1, s2);
        }
        for s1 in &c1.spreads {
            self.between_fields_and_fragment(cx, &mut conflicts, exclusive, &c2, s1);
        }
        for s1 in &c1.spreads {
            for s2 in &c2.spreads {
                self.between_fragments(cx, &mut conflicts, exclusive, s1, s2);
            }
        }
        conflicts
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_between(
        &mut self,
        cx: &Ctx<'a>,
        conflicts: &mut Vec<Conflict<'a>>,
        exclusive: bool,
        f1: &FieldMap<'a>,
        vm1: &VarMap,
        f2: &FieldMap<'a>,
        vm2: &VarMap,
    ) {
        for (response_name, list1) in f1 {
            if let Some(list2) = f2.get(response_name) {
                for a in list1 {
                    for b in list2 {
                        if let Some(c) =
                            self.find_conflict(cx, exclusive, response_name, a, vm1, b, vm2)
                        {
                            conflicts.push(c);
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn find_conflict(
        &mut self,
        cx: &Ctx<'a>,
        parent_exclusive: bool,
        response_name: &str,
        f1: &FieldEntry<'a>,
        vm1: &VarMap,
        f2: &FieldEntry<'a>,
        vm2: &VarMap,
    ) -> Option<Conflict<'a>> {
        let (n1, n2) = (f1.node, f2.node);
        let exclusive = parent_exclusive
            || match (f1.parent, f2.parent) {
                (Some(p1), Some(p2)) => p1.name() != p2.name() && is_object(p1) && is_object(p2),
                _ => false,
            };
        let conflict = |reason: String| {
            Some((
                response_name.to_string(),
                Reason::Message(reason),
                vec![n1],
                vec![n2],
            ))
        };
        if !exclusive {
            if n1.name.value != n2.name.value {
                return conflict(format!(
                    "\"{}\" and \"{}\" are different fields",
                    n1.name.value, n2.name.value
                ));
            }
            if !arguments_same(&n1.arguments, vm1, &n2.arguments, vm2) {
                return conflict("they have differing arguments".into());
            }
        }
        let stream1 = n1.directives.iter().find(|d| d.name.value == "stream");
        let stream2 = n2.directives.iter().find(|d| d.name.value == "stream");
        match (stream1, stream2) {
            (None, None) => {}
            (Some(s1), Some(s2)) if arguments_same(&s1.arguments, vm1, &s2.arguments, vm2) => {
                return conflict(
                    "they have overlapping stream directives. See https://github.com/graphql/defer-stream-wg/discussions/100"
                        .into(),
                );
            }
            _ => return conflict("they have overlapping stream directives".into()),
        }
        if let (Some(t1), Some(t2)) = (f1.def_ty, f2.def_ty) {
            if do_types_conflict(cx.sch, t1, t2) {
                return conflict(format!(
                    "they return conflicting types \"{t1}\" and \"{t2}\""
                ));
            }
        }
        if let (Some(s1), Some(s2)) = (&n1.selection_set, &n2.selection_set) {
            let named = |t: Option<&TypeRef>| t.and_then(|t| cx.sch.ir.types.get(t.named_type()));
            let sub = self.between_sub_selection_sets(
                cx,
                exclusive,
                named(f1.def_ty),
                s1,
                vm1,
                named(f2.def_ty),
                s2,
                vm2,
            );
            if !sub.is_empty() {
                let mut fields1 = vec![n1];
                let mut fields2 = vec![n2];
                let mut reasons = Vec::new();
                for (name, reason, a, b) in sub {
                    reasons.push((name, reason));
                    fields1.extend(a);
                    fields2.extend(b);
                }
                return Some((
                    response_name.to_string(),
                    Reason::Sub(reasons),
                    fields1,
                    fields2,
                ));
            }
        }
        None
    }
}

/// `_collectFieldsAndFragmentSpreads`.
fn collect<'a>(
    cx: &Ctx<'a>,
    parent: Option<&'a TDef>,
    set: &'a SelectionSet,
    fields: &mut FieldMap<'a>,
    spreads: &mut IndexMap<String, Spread<'a>>,
    var_map: &VarMap,
) {
    for selection in &set.selections {
        match selection {
            Selection::Field(f) => {
                let def_ty = parent
                    .and_then(own_fields)
                    .and_then(|fs| fs.iter().find(|d| d.name == f.name.value))
                    .map(|d| &d.ty);
                fields
                    .entry(f.response_key())
                    .or_default()
                    .push(FieldEntry {
                        parent,
                        node: f,
                        def_ty,
                    });
            }
            Selection::FragmentSpread(s) => {
                let spread = fragment_spread(cx, s, var_map);
                spreads.insert(spread.key.clone(), spread);
            }
            Selection::InlineFragment(i) => {
                let ty = match &i.type_condition {
                    Some(tc) => cx.sch.get(&tc.value),
                    None => parent,
                };
                collect(cx, ty, &i.selection_set, fields, spreads, var_map);
            }
        }
    }
}

/// `getFragmentSpread`: the spread's key (its fragment's name and the
/// arguments given, printed sorted, with no separator between them) and the
/// values its fragment's variables take (an argument, through the enclosing
/// spread's map, else the variable's default).
fn fragment_spread<'a>(cx: &Ctx<'a>, s: &'a FragmentSpread, var_map: &VarMap) -> Spread<'a> {
    let mut key = String::new();
    let mut map: HashMap<String, ValueNode> = HashMap::new();
    if let Some(fragment) = cx.fragment(&s.name.value) {
        key.push_str(&s.name.value);
        key.push('(');
        for v in &fragment.variables {
            let name = &v.variable.value;
            let arg = s.arguments.iter().rev().find(|a| &a.name.value == name);
            if let Some(a) = arg {
                key.push_str(&format!(
                    "{name}: {}",
                    crate::gql::print_value(&super::values::sort_value(&a.value))
                ));
                map.insert(name.clone(), replace(&a.value, var_map));
            } else if let Some(d) = &v.default {
                map.insert(name.clone(), d.clone());
            }
        }
        key.push(')');
    }
    Spread {
        key,
        node: s,
        var_map: (!map.is_empty()).then(|| Rc::new(map)),
    }
}
