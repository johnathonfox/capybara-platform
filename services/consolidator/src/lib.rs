//! Library surface for the consolidator, so integration tests in `tests/` can
//! reach internal modules. The binary (`main.rs`) uses these same modules.
pub mod corrections;
pub mod db;
pub mod insert;
pub mod persist;
pub mod retention;
pub mod rows;
