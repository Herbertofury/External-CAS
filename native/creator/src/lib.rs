//! The same finite, cancellable Creator Studio service backs the CLI and native UI.
//! Source Sims and installed content are inputs; a capture never writes them.
pub mod audio;
pub mod delivery;
pub mod download;
pub mod media;
pub mod model;
pub mod preview;
pub mod publish;
pub mod run;
pub mod share;
pub mod store;
pub mod timeline;

pub type Result<T> = std::result::Result<T, String>;
pub use model::*;
pub use store::{RunStore, hash_file};
