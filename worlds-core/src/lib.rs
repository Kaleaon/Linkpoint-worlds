//! `worlds-core`: Serverless manifold world engine primitives for Linkpoint Worlds.
//!
//! Zero external crate dependencies so the core compiles and tests cleanly anywhere,
//! matching the repository's `world-format` verification philosophy.

pub mod crypto;
pub mod history;
pub mod invite;
pub mod ipc;
pub mod json;
pub mod transport;
pub mod world;
