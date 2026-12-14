//! Headless Baku Edit. [`Project`] is the single writer for a portable
//! catalog, named timelines, undo/redo, snapshots and verified masters.
//! Keep a resolved [`Timeline`] while scrubbing. Read the next viewport with
//! [`Timeline::window`], follow [`Project::deltas`] and submit one revision-
//! checked [`Project::apply`] when a gesture commits.
//!
//! Codecs load only for native media work. A Rune host can inject its own
//! source renderer via [`Project::build_with`]; no UI, CLI or Blender linkage.

mod asset;
mod blob;
mod build;
mod cache;
mod catalog;
pub mod codec;
pub mod color;
mod conform;
pub mod evidence;
pub mod meter;
pub mod mix;
pub mod model;
pub mod mp4;
pub mod paint;
mod picture;
mod project;
mod reel;
mod request;
mod sound;
pub mod time;
mod window;

pub use asset::{Asset, AssetIndex, MediaKind};
pub use blob::Blob;
pub use build::{BeatCheck, Build, MediaIndex, Movie, Qa, Sheet};
pub use catalog::{Catalog, Pages, RenderSettings, Scene};
pub use model::*;
pub use picture::{Renderer, Segment};
pub use project::{Delta, Op, PROJECT_SCHEMA, Project, Revision, SnapshotDiff, Summary};
pub use reel::PinnedFrame;
pub use request::{ACTIONS, request};
pub use sound::{AudioSource, SoundProof};
pub use window::{Item, Window};
