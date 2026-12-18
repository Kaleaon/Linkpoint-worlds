//! Shared Rust core for Linkpoint Worlds.
//!
//! Packages deterministic manifold math (`glam`), persistent world state (`loro` CRDT),
//! ephemeral 32-byte avatar movement packets, versioned `Linkpoint-Android` compatibility
//! contracts, and `iroh` P2P QUIC networking.

pub mod chat;
pub mod compat;
pub mod crdt;
pub mod manifold;
pub mod net;
pub mod packet;

pub use chat::{
    decode_chat_delivery, encode_chat_delivery, encode_chat_request, sanitize_chat_body,
    ChatChannel, ChatError, ChatMessage, ChatSessionState, AVATAR_FLAG_TYPING, CHAT_INBOX_CAPACITY,
    CHAT_PAYLOAD_VERSION, MAX_CHAT_BODY_BYTES, TAG_CHAT,
};
pub use compat::{
    AvatarManifest, AvatarRigProfile, CompatError, IdentityMapping, InventoryReceipt,
    LicensePermissions, LinkpointIdentityClaim, WorldInviteLink, SCHEMA_VERSION,
};
pub use crdt::{CrdtError, WorldCrdt};
pub use manifold::{CameraTransform, ManifoldKind, SphericalController};
pub use net::{NetError, WorldEndpoint, WorldPeerSession, ALPN};
pub use packet::{AvatarPacket, AvatarPacketFilter, AVATAR_PACKET_SIZE};
