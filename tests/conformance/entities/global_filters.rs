//! `fixtures/global_filters.json`: the relations models, with global filters on Book.

use gqlize::Models;
use ormize::describe;
use serde_json::json;

use super::relations::{author, book, profile};

pub fn models() -> Models {
    Models::new()
        .model(
            describe::<author::Entity>("Author")
                .has_many("books", author::Relation::Book)
                .has_one("profile", author::Relation::Profile),
        )
        .model(
            describe::<book::Entity>("Book")
                .belongs_to("author", book::Relation::Author)
                .filter("recent", json!({ "year": { "gt": 1980 } }), None)
                .filter(
                    "noOrphans",
                    json!({ "authorId": { "ne": null } }),
                    Some(&["update", "delete"]),
                ),
        )
        .model(describe::<profile::Entity>("Profile"))
}
