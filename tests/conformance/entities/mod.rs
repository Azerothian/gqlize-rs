//! SeaORM entities equivalent to the fixtures' gqlize definitions. Field
//! order follows Sequelize's attribute order (`id`, declared columns,
//! timestamps, foreign keys), which is the order of the generated types.

pub mod apply;
pub mod basic;
pub mod btm;
pub mod csv_export;
pub mod csv_upload;
pub mod deprecations;
pub mod errors;
pub mod filters;
pub mod find_hooks;
pub mod fragment_args;
pub mod global_filters;
pub mod hooks;
pub mod instance_options;
pub mod method_io;
pub mod method_keys;
pub mod methods;
pub mod model_hooks;
pub mod mutations;
pub mod overrides;
pub mod paging;
pub mod perm_hidden;
pub mod perm_reader;
pub mod perm_writer;
pub mod relations;
pub mod scope_forged;
pub mod scope_more;
pub mod scope_rows;
pub mod scope_throw;
pub mod softdelete;
pub mod type_values;
pub mod where_operators;
