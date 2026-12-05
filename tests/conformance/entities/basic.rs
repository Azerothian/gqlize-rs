//! `fixtures/basic.json`: Item hasMany Task, Task belongsTo Item.

use gqlize::Models;
use ormize::describe;

pub mod item {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Items")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub label: String,
        #[sea_orm(has_many)]
        pub tasks: HasMany<super::task::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod task {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Tasks")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
        #[sea_orm(default_value = false)]
        pub done: bool,
        #[sea_orm(column_name = "itemId")]
        pub item_id: Option<i32>,
        #[sea_orm(belongs_to, from = "item_id", to = "id")]
        pub item: HasOne<super::item::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub fn models() -> Models {
    Models::new()
        .model(describe::<item::Entity>("Item").has_many("tasks", item::Relation::Task))
        .model(describe::<task::Entity>("Task").belongs_to("item", task::Relation::Item))
}
