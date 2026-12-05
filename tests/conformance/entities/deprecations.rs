//! `fixtures/deprecations.json`: the relations models, deprecated.

use gqlize::Models;
use ormize::describe;

use super::relations::{author, book, profile};

pub fn models() -> Models {
    Models::new()
        .model(
            describe::<author::Entity>("Author")
                .has_many("books", author::Relation::Book)
                .has_one("profile", author::Relation::Profile)
                .deprecated("Use Writer")
                .field_deprecated("profile", "Profiles are gone")
                .field_deprecated("books", "Use works"),
        )
        .model(
            describe::<book::Entity>("Book")
                .belongs_to("author", book::Relation::Author)
                .column_deprecated("year", "Use published")
                .column_deprecated("title", "Ignored, the map wins")
                .field_deprecated("title", "Use name")
                .field_deprecated("id", "")
                .field_deprecated("authorId", "Use author"),
        )
        .model(describe::<profile::Entity>("Profile"))
}
