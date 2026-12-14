use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Second Life-inspired object permission bitmask stored on every `scene` node.
pub const PERM_NONE: u32 = 0;
pub const PERM_COPY: u32 = 0b0001;
pub const PERM_MODIFY: u32 = 0b0010;
pub const PERM_TRANSFER: u32 = 0b0100;
pub const PERM_LOCKED: u32 = 0b1000;

/// Default permissions for newly spawned objects: copy + modify + transfer, unlocked.
pub const PERM_DEFAULT_FULL: u32 = PERM_COPY | PERM_MODIFY | PERM_TRANSFER;

/// Helper wrapper for reading and toggling object permission flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionFlags(pub u32);

impl PermissionFlags {
    pub const fn new(bits: u32) -> Self {
        Self(bits)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn can_copy(self) -> bool {
        (self.0 & PERM_COPY) != 0
    }

    pub const fn can_modify(self) -> bool {
        (self.0 & PERM_MODIFY) != 0
    }

    pub const fn can_transfer(self) -> bool {
        (self.0 & PERM_TRANSFER) != 0
    }

    pub const fn is_locked(self) -> bool {
        (self.0 & PERM_LOCKED) != 0
    }

    pub const fn with_locked(self, locked: bool) -> Self {
        if locked {
            Self(self.0 | PERM_LOCKED)
        } else {
            Self(self.0 & !PERM_LOCKED)
        }
    }
}

/// World-level role assigned to a DID in `WorldPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    Host,
    Moderator,
    Builder,
    Visitor,
    Banned,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Host => "host",
            Role::Moderator => "moderator",
            Role::Builder => "builder",
            Role::Visitor => "visitor",
            Role::Banned => "banned",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s {
            "host" => Some(Role::Host),
            "moderator" => Some(Role::Moderator),
            "builder" => Some(Role::Builder),
            "visitor" => Some(Role::Visitor),
            "banned" => Some(Role::Banned),
            _ => None,
        }
    }
}

/// Default capabilities granted to visitors who are not explicitly listed in `roles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisitorRules {
    pub can_spawn: bool,
    pub can_modify_own: bool,
    pub can_modify_others: bool,
    pub can_sculpt_terrain: bool,
}

impl Default for VisitorRules {
    /// Safe default: visitors are read-only until promoted by the host.
    fn default() -> Self {
        Self {
            can_spawn: false,
            can_modify_own: false,
            can_modify_others: false,
            can_sculpt_terrain: false,
        }
    }
}

/// Who is allowed to sculpt voxels inside a parcel or chunk zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerrainEditPolicy {
    /// Only the world host (and moderators) may edit terrain here.
    HostOnly,
    /// Host, moderators, and assigned `Builder` roles may edit terrain here.
    Builders,
    /// Host, moderators, and members of the named group may edit terrain here.
    Group(String),
    /// Host, moderators, and explicitly listed DIDs may edit terrain here.
    AllowedDids(Vec<String>),
    /// Any non-banned peer may edit terrain here.
    Anyone,
}

/// Spatial scope of a parcel/chunk terrain edit rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParcelBounds {
    /// Applies to a single exact chunk `[cx, cy, cz]`.
    SingleChunk([i32; 3]),
    /// Applies to an inclusive 3D chunk bounding box `min..=max`.
    ChunkBox { min: [i32; 3], max: [i32; 3] },
}

impl ParcelBounds {
    pub fn contains(&self, chunk: [i32; 3]) -> bool {
        match self {
            ParcelBounds::SingleChunk(c) => *c == chunk,
            ParcelBounds::ChunkBox { min, max } => {
                chunk[0] >= min[0]
                    && chunk[0] <= max[0]
                    && chunk[1] >= min[1]
                    && chunk[1] <= max[1]
                    && chunk[2] >= min[2]
                    && chunk[2] <= max[2]
            }
        }
    }

    pub fn is_single_chunk(&self) -> bool {
        matches!(self, ParcelBounds::SingleChunk(_))
    }
}

/// A parcel or chunk-level terrain editing rule stored in `WorldPolicy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParcelRule {
    pub parcel_id: String,
    pub bounds: ParcelBounds,
    pub policy: TerrainEditPolicy,
}

/// Access control policy stored inside the `world` LoroMap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldPolicy {
    pub visitor_rules: VisitorRules,
    /// Explicit DID -> Role overrides for co-builders, moderators, or banned peers.
    pub roles: BTreeMap<String, Role>,
    /// Named groups mapping `group_id -> set of member DIDs`.
    pub groups: BTreeMap<String, BTreeSet<String>>,
    /// Fallback terrain edit policy when no parcel/chunk rule matches.
    pub default_terrain_policy: TerrainEditPolicy,
    /// Parcel / chunk-level terrain edit rules.
    pub parcel_rules: Vec<ParcelRule>,
}

impl Default for WorldPolicy {
    fn default() -> Self {
        Self {
            visitor_rules: VisitorRules::default(),
            roles: BTreeMap::new(),
            groups: BTreeMap::new(),
            default_terrain_policy: TerrainEditPolicy::Builders,
            parcel_rules: Vec::new(),
        }
    }
}

impl WorldPolicy {
    /// Resolves the effective role of `did` given the world's `host_did`.
    pub fn role_of(&self, did: &str, host_did: &str) -> Role {
        if did == host_did {
            return Role::Host;
        }
        self.roles.get(did).copied().unwrap_or(Role::Visitor)
    }

    /// Returns true if `did` is a member of `group_id`.
    pub fn is_in_group(&self, did: &str, group_id: &str) -> bool {
        self.groups
            .get(group_id)
            .map(|members| members.contains(did))
            .unwrap_or(false)
    }

    /// Resolves the most specific terrain edit policy for `chunk`:
    /// exact single-chunk rule > parcel bounding-box rule > world default.
    pub fn terrain_policy_for_chunk(&self, chunk: [i32; 3]) -> (Option<&str>, &TerrainEditPolicy) {
        // First check exact single-chunk rules.
        for rule in &self.parcel_rules {
            if rule.bounds.is_single_chunk() && rule.bounds.contains(chunk) {
                return (Some(rule.parcel_id.as_str()), &rule.policy);
            }
        }
        // Next check parcel bounding-box rules.
        for rule in &self.parcel_rules {
            if !rule.bounds.is_single_chunk() && rule.bounds.contains(chunk) {
                return (Some(rule.parcel_id.as_str()), &rule.policy);
            }
        }
        (None, &self.default_terrain_policy)
    }

    /// Checks whether `did` is allowed to sculpt voxels in `chunk`.
    pub fn can_sculpt_chunk(
        &self,
        did: &str,
        host_did: &str,
        chunk: [i32; 3],
    ) -> Result<(), String> {
        let role = self.role_of(did, host_did);
        if role == Role::Banned {
            return Err("peer is banned from this world".to_string());
        }
        if matches!(role, Role::Host | Role::Moderator) {
            return Ok(());
        }

        let (parcel_id, policy) = self.terrain_policy_for_chunk(chunk);
        let zone_label = parcel_id.unwrap_or("world default");
        let allowed = match policy {
            TerrainEditPolicy::HostOnly => false,
            TerrainEditPolicy::Builders => {
                role == Role::Builder || self.visitor_rules.can_sculpt_terrain
            }
            TerrainEditPolicy::Group(group_id) => self.is_in_group(did, group_id),
            TerrainEditPolicy::AllowedDids(dids) => dids.iter().any(|d| d == did),
            TerrainEditPolicy::Anyone => true,
        };

        if allowed {
            Ok(())
        } else {
            Err(format!(
                "terrain sculpting denied in zone '{zone_label}' (chunk {:?}) under policy {:?}",
                chunk, policy
            ))
        }
    }
}
