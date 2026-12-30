//! Pure media review type schema validation, material definition encoding, and starter definitions.

pub mod schema;
pub mod starters;

pub use schema::{Definition, ShapeError};
pub use starters::{STARTERS, starter_schema};
