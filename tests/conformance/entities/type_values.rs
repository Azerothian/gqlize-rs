//! `fixtures/type_values.json`: one column of each value-bearing type.

use gqlize::Models;
use ormize::describe;

pub mod item {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "Items")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub label: String,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))")]
        pub price: Option<Decimal>,
        pub views: Option<i64>,
        #[sea_orm(column_type = "Float")]
        pub weight: Option<f32>,
        pub ratio: Option<f64>,
        pub launched: Option<TimeDate>,
        pub meta: Option<Json>,
        pub uuid: Option<Uuid>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub fn models() -> Models {
    Models::new().model(describe::<item::Entity>("Item"))
}
