//! Salt Lake City spatial data catalog, query tools and map renderer.
mod analysis;
mod catalog;
mod density;
pub mod export;
pub mod graphics;
mod jenks;
mod nearest;
pub mod render;
mod rows;
mod spatial;
mod statistics;
mod theme;
mod toolbox;
pub use analysis::{analyze, Analysis};
pub use catalog::{open, Database, Layer};
pub use toolbox::{query, query_bytes};
pub type Result<T> = std::result::Result<T, String>;
