//! `fixtures/instance_options.json`: gqlize's instance-wide
//! `writableForeignKeys` and `globalHooks` (run after a model's own hooks,
//! handed the model's name).

use gqlize::Models;
use ormize::describe;
use serde_json::Value;

use super::basic::{item, task};

fn suffix(v: &mut Value, key: &str, tag: &str) {
    if let Some(Value::String(s)) = v.get_mut(key) {
        if s.starts_with("New") {
            s.push_str(tag);
        }
    }
}

pub fn models() -> Models {
    Models::new()
        .writable_foreign_keys(true)
        .global_hook("beforeCreate", |model, v| {
            let key = if model == "Task" { "name" } else { "label" };
            suffix(v, key, &format!(" [{model}]"));
            Ok(())
        })
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .hook("beforeCreate", |v| {
                    suffix(v, "name", " (model)");
                    Ok(())
                }),
        )
}
