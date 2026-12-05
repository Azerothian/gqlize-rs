//! `fixtures/csv_upload.json`: the basic models with Task's `itemId`
//! writable, and Item's own CSV limits.

use gqlize::Models;
use ormize::describe;

use super::basic::{item, task};

pub fn models() -> Models {
    Models::new()
        .model(
            describe::<item::Entity>("Item")
                .has_many("tasks", item::Relation::Task)
                .csv_limits(2, 60),
        )
        .model(
            describe::<task::Entity>("Task")
                .belongs_to("item", task::Relation::Item)
                .writable("itemId"),
        )
}
