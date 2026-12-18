//! Shared Rust core for Linkpoint Worlds.
//!
//! Packages deterministic manifold math (`glam`), versioned `Linkpoint-Android`
//! compatibility contracts, and thin delegates over `worlds-core` for persistent
//! `LoroDoc` world state with D5 host-side admission, validated 48-byte avatar
//! movement packets, and canonical `iroh` P2P QUIC networking (`linkpoint-worlds/1`).

pub mod compat;
pub mod crdt;
pub mod manifold;
pub mod net;
pub mod packet;

pub use compat::{
    AvatarManifest, AvatarRigProfile, CompatError, IdentityMapping, InventoryReceipt,
    LicensePermissions, LinkpointIdentityClaim, WorldInviteLink, SCHEMA_VERSION,
};
pub use crdt::{CrdtError, WorldCrdt};
pub use manifold::{CameraTransform, ManifoldKind, SphericalController};
pub use net::{NetError, WorldEndpoint, WorldPeerSession, ALPN};
pub use packet::{AvatarPacket, AvatarPacketFilter, AVATAR_PACKET_SIZE};
