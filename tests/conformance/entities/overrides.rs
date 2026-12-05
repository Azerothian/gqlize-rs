//! `fixtures/overrides.json`: the basic models, with Task's `name` and `done`
//! overridden.

use std::sync::Arc;

use gqlize::Models;
use ormize::describe;
use serde_json::{json, Value};

use super::basic::{item, task};

pub fn models() -> Models {
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .override_field(
                    "name",
                    "String",
                    Some("Loud name"),
                    Some(Arc::new(|row, _, _| {
                        Ok(json!(row["name"]
                            .as_str()
                            .unwrap_or_default()
                            .to_uppercase()))
                    })),
                    Some(Arc::new(|v: Option<&Value>, _: &Value, _: &Value| {
                        Ok(v.and_then(|v| v.as_str()).map(|s| json!(s.trim())))
                    })),
                )
                .override_field("done", "Boolean", None, None, None),
        )
}
