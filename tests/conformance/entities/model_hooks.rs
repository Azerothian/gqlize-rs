//! `fixtures/model_hooks.json`: the basic models, with Sequelize-style hooks
//! on Task doing what the fixture's JS does.

use gqlize::Models;
use ormize::describe;
use ormize::OrmError;
use serde_json::Value;

use super::basic::{item, task};

fn name_of(v: &mut Value) -> Option<&mut String> {
    match v.get_mut("name") {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

pub fn models() -> Models {
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .hook("beforeCreate", |v| {
                    if let Some(n) = name_of(v) {
                        *n = n.trim().to_string();
                    }
                    Ok(())
                })
                .hook("afterCreate", |v| {
                    if let Some(n) = name_of(v) {
                        n.push_str(" [created]");
                    }
                    Ok(())
                })
                .hook("beforeUpdate", |v| {
                    if let Some(n) = name_of(v) {
                        *n = n.to_lowercase();
                    }
                    Ok(())
                })
                .hook("afterUpdate", |v| {
                    if let Some(n) = name_of(v) {
                        n.push_str(" [updated]");
                    }
                    Ok(())
                })
                .hook("beforeSave", |v| {
                    if v["name"] == "x" {
                        v["done"] = Value::Bool(true);
                    }
                    Ok(())
                })
                .hook("beforeDestroy", |v| {
                    if v["name"] == "Keep" {
                        return Err(OrmError::msg("Keep stays"));
                    }
                    Ok(())
                }),
        )
}
