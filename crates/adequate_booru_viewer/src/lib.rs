#![expect(
    unused_crate_dependencies,
    reason = "the benchmark-facing library exposes the retrieval core; the GUI binary owns the remaining package dependencies"
)]

pub mod application_paths;
mod danbooru;
pub mod date;
pub mod filter_expression;
pub mod index;
pub mod kin;
pub mod media;
pub mod model;
pub mod posting;
pub mod trace;
pub mod wire;

pub use danbooru::{DanbooruPost, ingest};
pub use index::census;
pub use media::cache_filename;
