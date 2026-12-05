//! `fixtures/where_operators.json`: the basic models, with custom `where`
//! operators on Task.

use gqlize::Models;
use ormize::describe;
use serde_json::json;

use super::basic::{item, task};

pub fn models() -> Models {
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .where_operator("isDone", None, |v| Ok(json!({ "done": { "eq": v } })))
                .where_operator("nameHas", Some("String"), |v| {
                    Ok(json!({ "name": { "like": format!("%{}%", v.as_str().unwrap_or_default()) } }))
                }),
        )
}
