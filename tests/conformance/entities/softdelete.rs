//! `fixtures/softdelete.json`: Folder hasMany Note (paranoid), with timestamps.

use gqlize::Models;
use ormize::describe;

pub mod folder {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Folders")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
        #[sea_orm(column_name = "createdAt")]
        pub created_at: TimeDateTimeWithTimeZone,
        #[sea_orm(column_name = "updatedAt")]
        pub updated_at: TimeDateTimeWithTimeZone,
        #[sea_orm(has_many)]
        pub notes: HasMany<super::note::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod note {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Notes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub text: String,
        #[sea_orm(column_name = "createdAt")]
        pub created_at: TimeDateTimeWithTimeZone,
        #[sea_orm(column_name = "updatedAt")]
        pub updated_at: TimeDateTimeWithTimeZone,
        #[sea_orm(column_name = "deletedAt")]
        pub deleted_at: Option<TimeDateTimeWithTimeZone>,
        #[sea_orm(column_name = "folderId")]
        pub folder_id: Option<i32>,
        #[sea_orm(belongs_to, from = "folder_id", to = "id", on_delete = "SetNull")]
        pub folder: HasOne<super::folder::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub fn models() -> Models {
    Models::new()
        .model(describe::<folder::Entity>("Folder").has_many("notes", folder::Relation::Note))
        .model(
            describe::<note::Entity>("Note")
                .paranoid()
                .belongs_to("folder", note::Relation::Folder),
        )
}
