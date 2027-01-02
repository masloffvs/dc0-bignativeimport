//! BigNativeImport: large local files into dc0.
//!
//! file -> [`driver`] (records) -> [`detect`] (plan) -> [`filters`] (clean values) -> [`convert`] (dc0 rows) -> [`import`]

pub mod client;
pub mod convert;
pub mod detect;
pub mod driver;
pub mod filters;
pub mod import;
pub mod journal;
pub mod plan;
pub mod servers;
pub mod text;
