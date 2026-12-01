//! The local player's movement, as vanilla computes it.
//!
//! Vanilla-exact movement needs vanilla's block shapes and movement
//! properties ([`facts::BlockFacts`], exported from the player's own copy of
//! the game by `tools/exporter`) and vanilla's movement order. The order comes
//! from Horizon's verified `horizon-world` modules (travel, jump, gravity,
//! collision with step-up, edge back-off, ground support), which this crate
//! drives through their traits. Input shaping, sprint rules and the position
//! packets are ported from Horizon's client (LGPL-3.0-or-later, see NOTICE.md).
//!
//! Not modelled yet: fluids (swimming), climbing animation details, elytra,
//! riding, status effects, entity collisions, item use slowdown.

pub mod facts;
pub mod input;
pub mod player;
pub mod sprint;
pub mod sync;
pub mod tags;

pub use facts::BlockFacts;
pub use player::{Keys, Player};
pub use sync::PositionSender;
pub use tags::BlockTags;
