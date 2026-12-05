//! # gqlize-rs
//!
//! A Rust port of [gqlize](https://github.com/Azerothian/gqlize): the same
//! GraphQL schema, byte for byte, and the same answers on the wire, from
//! gqlize-style model definitions or SeaORM entities, over
//! [ormize](https://github.com/Azerothian/ormize-rs) (the model layer,
//! re-exported as [`ormize`]). This crate is only the GraphQL projection: it
//! takes a request and returns a response, with no HTTP (parton-rs's
//! `parton-gqlize` serves it).
//!
//! Conformance is proven against the real gqlize: the fixtures under
//! `tests/conformance/fixtures` run through gqlize (`conformance/regen.sh`) to
//! produce the golden SDL and responses under `tests/conformance/golden`, and
//! the tests compare this crate's output with them.

pub mod cli;
pub mod codec;
pub mod csv;
pub mod engine;
pub mod exec;
pub mod gql;
pub mod ids;
pub mod ir;
pub mod schema;
pub mod snapshot;
pub mod values;

pub use ormize;
pub use ormize::{Definition, DefinitionError, Models, Registry};
pub use schema::{
    build, try_build, validate_schema, ExtendCall, ExtendField, Schema, SchemaOptions,
};
