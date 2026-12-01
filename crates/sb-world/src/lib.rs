//! Client-side world state.
//!
//! - [`blocks::BlockTable`]: every block state's block name and properties,
//!   read from the vanilla data generator's `blocks.json`, which is produced
//!   on the player's machine from their own copy of the game and never shipped.
//! - [`section::Blocks`]: one 16x16x16 section in compact form.
//! - [`world::World`]: loaded chunk columns, updated from play packets, with
//!   a list of sections whose meshes need rebuilding.

pub mod blocks;
pub mod section;
pub mod store;
pub mod trace;
pub mod world;

pub use blocks::{BlockTable, StateId};
pub use horizon_protocol;
pub use section::Blocks;
pub use world::World;
