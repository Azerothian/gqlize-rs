//! `fixtures/csv_export.json`: the basic models, Item opted out of CSV.

use gqlize::Models;
use ormize::describe;

use super::basic::{item, task};

pub fn models() -> Models {
    Models::new()
        .model(
            describe::<item::Entity>("Item")
                .has_many("tasks", item::Relation::Task)
                .csv_off(),
        )
        .model(describe::<task::Entity>("Task").belongs_to("item", task::Relation::Item))
}
