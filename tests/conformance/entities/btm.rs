//! `fixtures/btm.json`: Task / Tag through the plain join table `task_tags`,
//! Student / Course through the registered model `Enrollment`.

use gqlize::Models;
use ormize::describe;

pub mod task {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Tasks")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub title: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod tag {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Tags")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub label: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// The plain join table (no gqlize model).
pub mod task_tag {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "task_tags")]
    pub struct Model {
        #[sea_orm(column_name = "createdAt")]
        pub created_at: String,
        #[sea_orm(column_name = "updatedAt")]
        pub updated_at: String,
        #[sea_orm(primary_key, auto_increment = false, column_name = "taskId")]
        pub task_id: i32,
        #[sea_orm(primary_key, auto_increment = false, column_name = "tagId")]
        pub tag_id: i32,
        #[sea_orm(belongs_to, from = "task_id", to = "id", on_delete = "Cascade")]
        pub task: HasOne<super::task::Entity>,
        #[sea_orm(belongs_to, from = "tag_id", to = "id", on_delete = "Cascade")]
        pub tag: HasOne<super::tag::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod student {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Students")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod course {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Courses")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub title: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// The registered through model.
pub mod enrollment {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "Enrollments")]
    pub struct Model {
        pub grade: String,
        #[sea_orm(primary_key, auto_increment = false, column_name = "studentId")]
        pub student_id: i32,
        #[sea_orm(primary_key, auto_increment = false, column_name = "courseId")]
        pub course_id: i32,
        #[sea_orm(belongs_to, from = "student_id", to = "id", on_delete = "Cascade")]
        pub student: HasOne<super::student::Entity>,
        #[sea_orm(belongs_to, from = "course_id", to = "id", on_delete = "Cascade")]
        pub course: HasOne<super::course::Entity>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub fn models() -> Models {
    Models::new()
        .model(
            describe::<task::Entity>("Task").belongs_to_many::<task_tag::Entity>(
                "tags",
                task_tag::Relation::Task,
                task_tag::Relation::Tag,
            ),
        )
        .model(
            describe::<tag::Entity>("Tag").belongs_to_many::<task_tag::Entity>(
                "tasks",
                task_tag::Relation::Tag,
                task_tag::Relation::Task,
            ),
        )
        .model(
            describe::<student::Entity>("Student").belongs_to_many::<enrollment::Entity>(
                "courses",
                enrollment::Relation::Student,
                enrollment::Relation::Course,
            ),
        )
        .model(
            describe::<course::Entity>("Course").belongs_to_many::<enrollment::Entity>(
                "students",
                enrollment::Relation::Course,
                enrollment::Relation::Student,
            ),
        )
        .model(describe::<enrollment::Entity>("Enrollment"))
}
