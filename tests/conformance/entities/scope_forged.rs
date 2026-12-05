//! `fixtures/scope_forged.json`: the relations models with writable foreign
//! keys, under a scope that forces `authorId`.

// the relations entities, as `relations` has them

pub fn models() -> gqlize::Models {
    super::relations::models().writable_foreign_keys(true)
}
