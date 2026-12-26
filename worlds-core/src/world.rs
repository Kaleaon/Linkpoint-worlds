//! Per-world manifold parameters, random `world_seed` & `TopicId` generation,
//! CRDT-shaped `WorldDoc` state, topic rotation, and world locking.

use rand::rngs::OsRng;
use rand::{Rng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fmt;

pub const DEFAULT_WORLD_RADIUS_METERS: f64 = 64.0;
pub const MIN_WORLD_RADIUS_METERS: f64 = 16.0;
pub const MAX_WORLD_RADIUS_METERS: f64 = 1024.0;
pub const DEFAULT_GEN_VERSION: u32 = 1;
pub const MAX_WORLD_NAME_LEN: usize = 64;
pub const MIN_MAX_PEERS: usize = 1;
pub const MAX_MAX_PEERS: usize = 64;
pub const DEFAULT_MAX_PEERS: usize = 16;

/// 32-byte unique per-world gossip topic identifier (replaces hardcoded `PLANET_TOPIC`).
pub type TopicId = [u8; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifoldKind {
    Sphere,
    Ring,
    Flat,
}

impl ManifoldKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ManifoldKind::Sphere => "sphere",
            ManifoldKind::Ring => "ring",
            ManifoldKind::Flat => "flat",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            ManifoldKind::Sphere => "Sphere Planetoid",
            ManifoldKind::Ring => "Ring World",
            ManifoldKind::Flat => "Flat World",
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sphere" | "planet" | "planetoid" => Some(ManifoldKind::Sphere),
            "ring" | "ringworld" | "ring_world" => Some(ManifoldKind::Ring),
            "flat" => Some(ManifoldKind::Flat),
            _ => None,
        }
    }
}

impl fmt::Display for ManifoldKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Instance access privacy tier (VRChat-aligned hosting privacy controls).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstancePrivacy {
    Public,
    FriendsPlus,
    Friends,
    #[default]
    InviteOnly,
}

impl InstancePrivacy {
    pub fn as_str(&self) -> &'static str {
        match self {
            InstancePrivacy::Public => "public",
            InstancePrivacy::FriendsPlus => "friends_plus",
            InstancePrivacy::Friends => "friends",
            InstancePrivacy::InviteOnly => "invite_only",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            InstancePrivacy::Public => "Public",
            InstancePrivacy::FriendsPlus => "Friends+",
            InstancePrivacy::Friends => "Friends",
            InstancePrivacy::InviteOnly => "Invite Only",
        }
    }

    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "public" | "open" => Some(InstancePrivacy::Public),
            "friends_plus" | "friends+" | "friendsplus" | "friends-plus" => {
                Some(InstancePrivacy::FriendsPlus)
            }
            "friends" | "friends_only" | "friends-only" => Some(InstancePrivacy::Friends),
            "invite_only" | "invite-only" | "inviteonly" | "invite" | "private" => {
                Some(InstancePrivacy::InviteOnly)
            }
            _ => None,
        }
    }
}

impl fmt::Display for InstancePrivacy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorldConfig {
    pub world_name: String,
    pub manifold: ManifoldKind,
    pub radius: f64,
    pub world_seed: u64,
    pub gen_version: u32,
    pub topic_id: TopicId,
    pub owner_pubkey: [u8; 32],
    pub locked: bool,
    pub privacy: InstancePrivacy,
    pub max_peers: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorldConfigError {
    EmptyTitle,
    TitleTooLong { max: usize },
    InvalidRadius { min: u32, max: u32 },
    InvalidMaxPeers { min: usize, max: usize },
}

impl fmt::Display for WorldConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WorldConfigError::EmptyTitle => write!(f, "World title cannot be empty."),
            WorldConfigError::TitleTooLong { max } => {
                write!(f, "World title must be at most {max} characters.")
            }
            WorldConfigError::InvalidRadius { min, max } => {
                write!(f, "World radius must be between {min}m and {max}m.")
            }
            WorldConfigError::InvalidMaxPeers { min, max } => {
                write!(f, "Max peers must be between {min} and {max}.")
            }
        }
    }
}

impl std::error::Error for WorldConfigError {}

impl WorldConfig {
    /// Creates a new personal world with a cryptographically random `world_seed`
    /// and a unique 32-byte `TopicId` (never hardcoded `seed = 42` or `PLANET_TOPIC`).
    pub fn new_random(
        world_name: impl Into<String>,
        manifold: ManifoldKind,
        radius: f64,
        owner_pubkey: [u8; 32],
    ) -> Result<Self, WorldConfigError> {
        let name = world_name.into().trim().to_string();
        if name.is_empty() {
            return Err(WorldConfigError::EmptyTitle);
        }
        if name.chars().count() > MAX_WORLD_NAME_LEN {
            return Err(WorldConfigError::TitleTooLong {
                max: MAX_WORLD_NAME_LEN,
            });
        }
        if !radius.is_finite()
            || radius < MIN_WORLD_RADIUS_METERS
            || radius > MAX_WORLD_RADIUS_METERS
        {
            return Err(WorldConfigError::InvalidRadius {
                min: MIN_WORLD_RADIUS_METERS as u32,
                max: MAX_WORLD_RADIUS_METERS as u32,
            });
        }

        let mut topic_id = [0u8; 32];
        OsRng.fill_bytes(&mut topic_id);

        Ok(Self {
            world_name: name,
            manifold,
            radius,
            world_seed: OsRng.gen(),
            gen_version: DEFAULT_GEN_VERSION,
            topic_id,
            owner_pubkey,
            locked: false,
            privacy: InstancePrivacy::Friends,
            max_peers: DEFAULT_MAX_PEERS,
        })
    }

    /// Validates and applies instance privacy mode and peer capacity (1..=64).
    pub fn with_access(
        mut self,
        privacy: InstancePrivacy,
        max_peers: usize,
    ) -> Result<Self, WorldConfigError> {
        self.set_max_peers(max_peers)?;
        self.privacy = privacy;
        Ok(self)
    }

    pub fn set_privacy(&mut self, privacy: InstancePrivacy) {
        self.privacy = privacy;
    }

    pub fn set_max_peers(&mut self, max_peers: usize) -> Result<(), WorldConfigError> {
        if !(MIN_MAX_PEERS..=MAX_MAX_PEERS).contains(&max_peers) {
            return Err(WorldConfigError::InvalidMaxPeers {
                min: MIN_MAX_PEERS,
                max: MAX_MAX_PEERS,
            });
        }
        self.max_peers = max_peers;
        Ok(())
    }

    /// Rotates the world's `TopicId` to a fresh 32-byte random value, invalidating
    /// previously shared invite links.
    pub fn rotate_topic(&mut self) -> TopicId {
        let mut next = [0u8; 32];
        OsRng.fill_bytes(&mut next);
        while next == self.topic_id {
            OsRng.fill_bytes(&mut next);
        }
        self.topic_id = next;
        next
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    pub fn topic_hex(&self) -> String {
        hex::encode(self.topic_id)
    }

    pub fn topic_fingerprint(&self) -> String {
        hex::encode(&self.topic_id[..6])
    }

    pub fn owner_fingerprint(&self) -> String {
        hex::encode(&self.owner_pubkey[..8])
    }

    pub fn to_json(&self) -> Value {
        json!({
            "world_name": self.world_name,
            "manifold": self.manifold.as_str(),
            "radius": self.radius,
            "world_seed": self.world_seed.to_string(),
            "gen_version": self.gen_version,
            "topic_id": self.topic_hex(),
            "topic_fingerprint": self.topic_fingerprint(),
            "owner_pubkey": hex::encode(self.owner_pubkey),
            "owner_fingerprint": self.owner_fingerprint(),
            "locked": self.locked,
            "privacy": self.privacy.as_str(),
            "max_peers": self.max_peers,
        })
    }
}

/// Persistent CRDT-shaped world document synced on join (`LoroDoc` schema from ARCHITECTURE.md §3.1).
#[derive(Debug, Clone, PartialEq)]
pub struct WorldDoc {
    pub config: WorldConfig,
    /// Placed objects keyed by node ID (`scene` root).
    pub scene_objects: BTreeMap<String, String>,
    /// Monotonic Lamport revision for delta tracking.
    pub revision: u64,
}

impl WorldDoc {
    pub fn new(config: WorldConfig) -> Self {
        Self {
            config,
            scene_objects: BTreeMap::new(),
            revision: 1,
        }
    }

    pub fn to_json(&self) -> Value {
        let mut scene_map = Map::new();
        for (k, v) in &self.scene_objects {
            scene_map.insert(k.clone(), Value::String(v.clone()));
        }
        json!({
            "world": self.config.to_json(),
            "scene": Value::Object(scene_map),
            "revision": self.revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    #[test]
    fn generates_unique_random_seed_and_topic() {
        let pubkey = SigningKey::generate(&mut OsRng).verifying_key().to_bytes();
        let w1 = WorldConfig::new_random("Luna One", ManifoldKind::Sphere, 64.0, pubkey).unwrap();
        let w2 = WorldConfig::new_random("Halo Ring", ManifoldKind::Ring, 128.0, pubkey).unwrap();

        assert_ne!(w1.topic_id, w2.topic_id);
        assert_ne!(w1.topic_id, [7u8; 32]); // Never hardcoded PLANET_TOPIC
        assert_ne!(w1.world_seed, w2.world_seed);
    }

    #[test]
    fn rotate_topic_changes_topic_id() {
        let pubkey = SigningKey::generate(&mut OsRng).verifying_key().to_bytes();
        let mut w = WorldConfig::new_random("Orbital", ManifoldKind::Ring, 96.0, pubkey).unwrap();
        let old_topic = w.topic_id;
        let new_topic = w.rotate_topic();
        assert_ne!(old_topic, new_topic);
        assert_eq!(w.topic_id, new_topic);
    }

    #[test]
    fn validates_title_and_radius_bounds() {
        let pubkey = SigningKey::generate(&mut OsRng).verifying_key().to_bytes();
        assert_eq!(
            WorldConfig::new_random("   ", ManifoldKind::Sphere, 64.0, pubkey).unwrap_err(),
            WorldConfigError::EmptyTitle
        );
        assert!(matches!(
            WorldConfig::new_random("Small", ManifoldKind::Sphere, 4.0, pubkey),
            Err(WorldConfigError::InvalidRadius { .. })
        ));
        assert!(matches!(
            WorldConfig::new_random("Huge", ManifoldKind::Sphere, 5000.0, pubkey),
            Err(WorldConfigError::InvalidRadius { .. })
        ));
    }

    #[test]
    fn validates_privacy_and_max_peers_bounds() {
        let pubkey = SigningKey::generate(&mut OsRng).verifying_key().to_bytes();
        let cfg = WorldConfig::new_random("Hangout", ManifoldKind::Sphere, 64.0, pubkey)
            .unwrap()
            .with_access(InstancePrivacy::Friends, 6)
            .unwrap();
        assert_eq!(cfg.privacy, InstancePrivacy::Friends);
        assert_eq!(cfg.max_peers, 6);
        let j = cfg.to_json();
        assert_eq!(j.get("privacy").and_then(Value::as_str), Some("friends"));
        assert_eq!(j.get("max_peers").and_then(Value::as_u64), Some(6));

        assert_eq!(
            WorldConfig::new_random("Zero", ManifoldKind::Sphere, 64.0, pubkey)
                .unwrap()
                .with_access(InstancePrivacy::Public, 0)
                .unwrap_err(),
            WorldConfigError::InvalidMaxPeers {
                min: MIN_MAX_PEERS,
                max: MAX_MAX_PEERS,
            }
        );
        assert_eq!(
            WorldConfig::new_random("TooMany", ManifoldKind::Sphere, 64.0, pubkey)
                .unwrap()
                .with_access(InstancePrivacy::Public, 65)
                .unwrap_err(),
            WorldConfigError::InvalidMaxPeers {
                min: MIN_MAX_PEERS,
                max: MAX_MAX_PEERS,
            }
        );

        assert_eq!(
            InstancePrivacy::from_str_loose("friends+"),
            Some(InstancePrivacy::FriendsPlus)
        );
        assert_eq!(
            InstancePrivacy::from_str_loose("invite_only"),
            Some(InstancePrivacy::InviteOnly)
        );
        assert_eq!(InstancePrivacy::default(), InstancePrivacy::InviteOnly);
    }
}
