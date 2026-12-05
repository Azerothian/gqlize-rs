//! `fixtures/filters.json`: one Probe model with a column of each kind.

use gqlize::Models;
use ormize::describe;

pub mod probe {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Probes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub label: String,
        pub n: i32,
        #[sea_orm(default_value = false)]
        pub flag: bool,
        pub note: Option<String>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub fn models() -> Models {
    Models::new().model(describe::<probe::Entity>("Probe"))
}
