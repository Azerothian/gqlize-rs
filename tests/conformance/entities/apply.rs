//! `fixtures/apply.json`: instance-method transforms on Task.

use gqlize::Models;
use ormize::definition::ExposedMethod;
use ormize::describe;
use serde_json::json;

use super::basic::{item, task};

fn name(t: &serde_json::Map<String, serde_json::Value>) -> String {
    t.get("name")
        .and_then(|n| n.as_str())
        .unwrap_or_default()
        .to_string()
}

pub fn models() -> Models {
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .transform("stamp", ExposedMethod::default(), |c| {
                    Ok(json!({ "name": format!("{} [stamped]", name(&c.target)) }))
                })
                .transform("prefix", ExposedMethod::default().arg("p", "String!"), |c| {
                    Ok(json!({ "name": format!("{}{}", c.args["p"].as_str().unwrap_or_default(), name(&c.target)) }))
                })
                .transform("finish", ExposedMethod::default(), |_| Ok(json!({ "done": true })))
                .instance_method_comment("stamp", "Marks the name")
                .instance_method_deprecated("finish", "Use done"),
        )
}
