//! Per-world manifold parameters, random `world_seed` & `TopicId` generation,
//! CRDT-shaped `WorldDoc` state, topic rotation, and world locking.

use crate::crypto::{hex_encode, random_bytes_32, random_u64, PublicKey};
use crate::json::{obj, JsonValue};
use std::collections::BTreeMap;
use std::fmt;

pub const DEFAULT_WORLD_RADIUS_METERS: f64 = 64.0;
pub const MIN_WORLD_RADIUS_METERS: f64 = 16.0;
pub const MAX_WORLD_RADIUS_METERS: f64 = 1024.0;
pub const DEFAULT_GEN_VERSION: u32 = 1;
pub const MAX_WORLD_NAME_LEN: usize = 64;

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

#[derive(Debug, Clone, PartialEq)]
pub struct WorldConfig {
    pub world_name: String,
    pub manifold: ManifoldKind,
    pub radius: f64,
    pub world_seed: u64,
    pub gen_version: u32,
    pub topic_id: TopicId,
    pub owner_pubkey: PublicKey,
    pub locked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorldConfigError {
    EmptyTitle,
    TitleTooLong { max: usize },
    InvalidRadius { min: u32, max: u32 },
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
        owner_pubkey: PublicKey,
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

        Ok(Self {
            world_name: name,
            manifold,
            radius,
            world_seed: random_u64(),
            gen_version: DEFAULT_GEN_VERSION,
            topic_id: random_bytes_32(),
            owner_pubkey,
            locked: false,
        })
    }

    /// Rotates the world's `TopicId` to a fresh 32-byte random value, invalidating
    /// previously shared invite links.
    pub fn rotate_topic(&mut self) -> TopicId {
        let mut next = random_bytes_32();
        while next == self.topic_id {
            next = random_bytes_32();
        }
        self.topic_id = next;
        next
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    pub fn topic_hex(&self) -> String {
        hex_encode(&self.topic_id)
    }

    pub fn topic_fingerprint(&self) -> String {
        hex_encode(&self.topic_id[..6])
    }

    pub fn owner_fingerprint(&self) -> String {
        hex_encode(&self.owner_pubkey[..8])
    }

    pub fn to_json(&self) -> JsonValue {
        obj(vec![
            ("world_name", JsonValue::String(self.world_name.clone())),
            ("manifold", JsonValue::String(self.manifold.as_str().into())),
            ("radius", JsonValue::Number(self.radius)),
            ("world_seed", JsonValue::String(self.world_seed.to_string())),
            ("gen_version", JsonValue::Number(self.gen_version as f64)),
            ("topic_id", JsonValue::String(self.topic_hex())),
            (
                "topic_fingerprint",
                JsonValue::String(self.topic_fingerprint()),
            ),
            (
                "owner_pubkey",
                JsonValue::String(hex_encode(&self.owner_pubkey)),
            ),
            (
                "owner_fingerprint",
                JsonValue::String(self.owner_fingerprint()),
            ),
            ("locked", JsonValue::Bool(self.locked)),
        ])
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

    pub fn to_json(&self) -> JsonValue {
        let mut scene_map = BTreeMap::new();
        for (k, v) in &self.scene_objects {
            scene_map.insert(k.clone(), JsonValue::String(v.clone()));
        }
        obj(vec![
            ("world", self.config.to_json()),
            ("scene", JsonValue::Object(scene_map)),
            ("revision", JsonValue::Number(self.revision as f64)),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Keypair;

    #[test]
    fn generates_unique_random_seed_and_topic() {
        let kp = Keypair::generate();
        let w1 =
            WorldConfig::new_random("Luna One", ManifoldKind::Sphere, 64.0, kp.public).unwrap();
        let w2 =
            WorldConfig::new_random("Halo Ring", ManifoldKind::Ring, 128.0, kp.public).unwrap();

        assert_ne!(w1.topic_id, w2.topic_id);
        assert_ne!(w1.topic_id, [7u8; 32]); // Never hardcoded PLANET_TOPIC
        assert_ne!(w1.world_seed, w2.world_seed);
    }

    #[test]
    fn rotate_topic_changes_topic_id() {
        let kp = Keypair::generate();
        let mut w =
            WorldConfig::new_random("Orbital", ManifoldKind::Ring, 96.0, kp.public).unwrap();
        let old_topic = w.topic_id;
        let new_topic = w.rotate_topic();
        assert_ne!(old_topic, new_topic);
        assert_eq!(w.topic_id, new_topic);
    }

    #[test]
    fn validates_title_and_radius_bounds() {
        let kp = Keypair::generate();
        assert_eq!(
            WorldConfig::new_random("   ", ManifoldKind::Sphere, 64.0, kp.public).unwrap_err(),
            WorldConfigError::EmptyTitle
        );
        assert!(matches!(
            WorldConfig::new_random("Small", ManifoldKind::Sphere, 4.0, kp.public),
            Err(WorldConfigError::InvalidRadius { .. })
        ));
        assert!(matches!(
            WorldConfig::new_random("Huge", ManifoldKind::Sphere, 5000.0, kp.public),
            Err(WorldConfigError::InvalidRadius { .. })
        ));
    }
}
