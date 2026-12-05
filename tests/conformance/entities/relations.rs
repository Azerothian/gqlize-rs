//! `fixtures/relations.json`: Author hasMany Book, Author hasOne Profile,
//! Book belongsTo Author.

use gqlize::Models;
use ormize::describe;

pub mod author {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Authors")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
        #[sea_orm(has_many)]
        pub books: HasMany<super::book::Entity>,
        #[sea_orm(has_one)]
        pub profile: HasOne<super::profile::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod book {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Books")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub title: String,
        pub year: i32,
        #[sea_orm(column_name = "authorId")]
        pub author_id: Option<i32>,
        #[sea_orm(belongs_to, from = "author_id", to = "id", on_delete = "SetNull")]
        pub author: HasOne<super::author::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod profile {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Profiles")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub bio: String,
        #[sea_orm(column_name = "authorId", unique)]
        pub author_id: Option<i32>,
        #[sea_orm(belongs_to, from = "author_id", to = "id", on_delete = "SetNull")]
        pub author: HasOne<super::author::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub fn models() -> Models {
    Models::new()
        .model(
            describe::<author::Entity>("Author")
                .has_many("books", author::Relation::Book)
                .has_one("profile", author::Relation::Profile),
        )
        .model(describe::<book::Entity>("Book").belongs_to("author", book::Relation::Author))
        .model(describe::<profile::Entity>("Profile"))
}
