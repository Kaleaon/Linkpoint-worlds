//! Persistent CRDT world state delegating to canonical [`worlds_core::world_doc::WorldDoc`]
//! with D5 host-side admission control.

use std::sync::RwLock;

use thiserror::Error;
use worlds_core::loro::{LoroDoc, LoroValue, TreeID};
use worlds_core::manifold::Manifold;
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;

use crate::manifold::ManifoldKind;

/// Errors returned by persistent `LoroDoc` world-state operations.
#[derive(Debug, Error)]
pub enum CrdtError {
    #[error("loro error: {0}")]
    Loro(String),
    #[error("admission rejected: {0}")]
    Admission(String),
    #[error("invalid voxel local coordinate {0:?}; must be in 0..16")]
    InvalidVoxelCoord([u8; 3]),
    #[error("peer key must not be empty")]
    EmptyPeerKey,
    #[error("capsule color channels must be finite floats")]
    NonFiniteColor,
}

/// Persistent per-peer profile metadata stored in the CRDT `profile` map,
/// keyed by the authenticated peer key (Ed25519 DID or `iroh::EndpointId`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeerProfile {
    pub display_name: Option<String>,
    pub avatar_manifest_hash: Option<String>,
    pub capsule_color: Option<[f32; 4]>,
}

fn to_worlds_manifold(kind: ManifoldKind) -> Manifold {
    match kind {
        ManifoldKind::Sphere => Manifold::Sphere,
        ManifoldKind::Ring => Manifold::Ring,
        ManifoldKind::Flat => Manifold::Flat,
    }
}

/// Persistent CRDT world state backed by canonical [`worlds_core::world_doc::WorldDoc`].
///
/// Root containers:
/// - `world` (`LoroMap`): `seed`, `manifold`, `radius`, `gen_version`, `name`, `owner`
/// - `scene` (`LoroTree`): cycle-free hierarchy with atomic binary LWW `pos` (f64x3), `rot`, `scale`
/// - `terrain` (`LoroMap`): sparse 16x16x16 voxel chunk deltas keyed by `"cx,cy,cz"`
/// - `profile` (`LoroMap`): per-peer `display_name`, `avatar_manifest_hash`, and `capsule_color`
pub struct WorldCrdt {
    inner: RwLock<WorldDoc>,
}

impl Default for WorldCrdt {
    fn default() -> Self {
        Self::empty()
    }
}

impl WorldCrdt {
    /// Creates an empty CRDT document ready to receive a snapshot from a host peer.
    pub fn empty() -> Self {
        Self {
            inner: RwLock::new(WorldDoc::from_doc(LoroDoc::new())),
        }
    }

    /// Creates a new world document initialized with deterministic generation parameters.
    pub fn new(seed: u64, manifold: ManifoldKind, radius: f32) -> Result<Self, CrdtError> {
        Self::new_with_owner(seed, manifold, radius, "local")
    }

    /// Creates a new world document owned by `owner` (used for D5 host-side admission).
    pub fn new_with_owner(
        seed: u64,
        manifold: ManifoldKind,
        radius: f32,
        owner: &str,
    ) -> Result<Self, CrdtError> {
        let params = PlanetParams {
            seed,
            radius: f64::from(radius),
            ..PlanetParams::default()
        };
        let doc = WorldDoc::new(
            params,
            to_worlds_manifold(manifold),
            "Linkpoint World",
            owner,
        );
        Ok(Self {
            inner: RwLock::new(doc),
        })
    }

    /// Returns a cheap handle to the underlying `LoroDoc`.
    pub fn doc(&self) -> LoroDoc {
        self.inner
            .read()
            .expect("WorldCrdt lock poisoned")
            .doc()
            .clone()
    }

    /// Grants D5 editor privileges to `peer` (endpoint id string) on this host document.
    pub fn grant_editor(&self, peer: &str) {
        self.inner
            .write()
            .expect("WorldCrdt lock poisoned")
            .grant_editor(peer);
    }

    /// Returns whether `peer` is authorized to write to this world document.
    pub fn can_write(&self, peer: &str) -> bool {
        self.inner
            .read()
            .expect("WorldCrdt lock poisoned")
            .can_write(peer)
    }

    pub fn world_seed(&self) -> Option<u64> {
        let doc = self.doc();
        let world = doc.get_map("world");
        match world.get("seed")?.into_value().ok()? {
            LoroValue::String(s) => s.parse::<u64>().ok(),
            LoroValue::I64(v) => Some(v as u64),
            _ => None,
        }
    }

    pub fn planet_radius(&self) -> Option<f32> {
        let doc = self.doc();
        let world = doc.get_map("world");
        match world.get("radius")?.into_value().ok()? {
            LoroValue::Double(v) => Some(v as f32),
            _ => None,
        }
    }

    pub fn manifold_kind(&self) -> Option<ManifoldKind> {
        let doc = self.doc();
        let world = doc.get_map("world");
        match world.get("manifold")?.into_value().ok()? {
            LoroValue::String(s) => ManifoldKind::parse(&s),
            _ => None,
        }
    }

    /// Spawns a scene object with atomic LWW binary transforms (`pos` f64x3, `rot` f32x4, `scale` f32x3).
    pub fn spawn_object(
        &self,
        parent: Option<TreeID>,
        asset_hash: &str,
        pos: [f32; 3],
        rot: [f32; 4],
        scale: [f32; 3],
    ) -> Result<TreeID, CrdtError> {
        let guard = self.inner.read().expect("WorldCrdt lock poisoned");
        let owner = guard.owner().to_string();
        guard
            .spawn_object(
                parent,
                asset_hash,
                [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])],
                rot,
                scale,
                &owner,
            )
            .map_err(|e| CrdtError::Admission(e.to_string()))
    }

    pub fn reparent_object(
        &self,
        node: TreeID,
        new_parent: Option<TreeID>,
    ) -> Result<(), CrdtError> {
        let guard = self.inner.read().expect("WorldCrdt lock poisoned");
        guard.reparent_object(node, new_parent);
        Ok(())
    }

    pub fn set_position(&self, node: TreeID, pos: [f32; 3]) -> Result<(), CrdtError> {
        let guard = self.inner.read().expect("WorldCrdt lock poisoned");
        guard
            .set_position(
                node,
                [f64::from(pos[0]), f64::from(pos[1]), f64::from(pos[2])],
            )
            .map_err(|e| CrdtError::Admission(e.to_string()))
    }

    pub fn scene_object_count(&self) -> usize {
        self.inner
            .read()
            .expect("WorldCrdt lock poisoned")
            .scene_entity_count()
    }

    /// Writes a sparse 12-bit voxel delta inside a 16x16x16 chunk.
    pub fn set_voxel(
        &self,
        chunk: [i32; 3],
        local: [u8; 3],
        material: u16,
        density: u16,
    ) -> Result<(), CrdtError> {
        if local[0] >= 16 || local[1] >= 16 || local[2] >= 16 {
            return Err(CrdtError::InvalidVoxelCoord(local));
        }
        self.inner
            .read()
            .expect("WorldCrdt lock poisoned")
            .set_voxel(chunk, local, material, density);
        Ok(())
    }

    /// Writes a peer's `display_name`, optional `avatar_manifest_hash`, and optional
    /// RGBA `capsule_color` into the CRDT `profile` map under the authenticated `peer_key`.
    pub fn set_profile(
        &self,
        peer_key: &str,
        display_name: Option<&str>,
        avatar_manifest_hash: Option<&str>,
        capsule_color: Option<[f32; 4]>,
    ) -> Result<(), CrdtError> {
        if peer_key.trim().is_empty() {
            return Err(CrdtError::EmptyPeerKey);
        }
        if let Some(color) = capsule_color {
            if !color.iter().all(|c| c.is_finite()) {
                return Err(CrdtError::NonFiniteColor);
            }
        }
        let guard = self.inner.read().expect("WorldCrdt lock poisoned");
        let doc = guard.doc();
        let profile = doc.get_map("profile");
        let entry = profile
            .ensure_mergeable_map(peer_key)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        if let Some(name) = display_name {
            entry
                .insert("display_name", name)
                .map_err(|e| CrdtError::Loro(e.to_string()))?;
        }
        match avatar_manifest_hash.filter(|s| !s.trim().is_empty()) {
            Some(hash) => {
                entry
                    .insert("avatar_manifest_hash", hash)
                    .map_err(|e| CrdtError::Loro(e.to_string()))?;
            }
            None => {
                entry
                    .delete("avatar_manifest_hash")
                    .map_err(|e| CrdtError::Loro(e.to_string()))?;
            }
        }
        if let Some(color) = capsule_color {
            let mut packed = Vec::with_capacity(16);
            for v in color {
                packed.extend_from_slice(&v.to_le_bytes());
            }
            entry
                .insert("capsule_color", packed)
                .map_err(|e| CrdtError::Loro(e.to_string()))?;
        }
        doc.commit();
        Ok(())
    }

    /// Updates only a peer's `display_name` in the `profile` map.
    pub fn set_profile_name(&self, peer_key: &str, display_name: &str) -> Result<(), CrdtError> {
        if peer_key.trim().is_empty() {
            return Err(CrdtError::EmptyPeerKey);
        }
        let guard = self.inner.read().expect("WorldCrdt lock poisoned");
        let doc = guard.doc();
        let profile = doc.get_map("profile");
        let entry = profile
            .ensure_mergeable_map(peer_key)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        entry
            .insert("display_name", display_name)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        doc.commit();
        Ok(())
    }

    /// Reads a peer's [`PeerProfile`] from the CRDT `profile` map.
    pub fn profile(&self, peer_key: &str) -> Option<PeerProfile> {
        let guard = self.inner.read().expect("WorldCrdt lock poisoned");
        let profile = guard.doc().get_map("profile");
        let worlds_core::loro::ValueOrContainer::Container(worlds_core::loro::Container::Map(
            entry,
        )) = profile.get(peer_key)?
        else {
            return None;
        };
        let display_name = match entry.get("display_name") {
            Some(worlds_core::loro::ValueOrContainer::Value(LoroValue::String(s))) => {
                Some(s.to_string())
            }
            _ => None,
        };
        let avatar_manifest_hash = match entry.get("avatar_manifest_hash") {
            Some(worlds_core::loro::ValueOrContainer::Value(LoroValue::String(s))) => {
                Some(s.to_string())
            }
            _ => None,
        };
        let capsule_color = match entry.get("capsule_color") {
            Some(worlds_core::loro::ValueOrContainer::Value(LoroValue::Binary(bytes)))
                if bytes.len() == 16 =>
            {
                let mut out = [0.0_f32; 4];
                let (chunks, _) = bytes.as_chunks::<4>();
                for (i, chunk) in chunks.iter().enumerate() {
                    out[i] = f32::from_le_bytes(*chunk);
                }
                out.iter().all(|c| c.is_finite()).then_some(out)
            }
            _ => None,
        };
        Some(PeerProfile {
            display_name,
            avatar_manifest_hash,
            capsule_color,
        })
    }

    /// Reads only a peer's `display_name` from the CRDT `profile` map.
    pub fn profile_name(&self, peer_key: &str) -> Option<String> {
        self.profile(peer_key).and_then(|p| p.display_name)
    }

    pub fn export_snapshot(&self) -> Result<Vec<u8>, CrdtError> {
        Ok(self
            .inner
            .read()
            .expect("WorldCrdt lock poisoned")
            .export_snapshot())
    }

    /// Exports incremental updates since the given encoded version vector.
    pub fn export_updates_since(&self, vv: &[u8]) -> Option<Vec<u8>> {
        self.inner
            .read()
            .expect("WorldCrdt lock poisoned")
            .export_updates_since(vv)
    }

    /// Returns the encoded Loro version vector for delta handshake negotiation.
    pub fn version_vector(&self) -> Vec<u8> {
        self.inner
            .read()
            .expect("WorldCrdt lock poisoned")
            .version_vector()
    }

    /// Guest-side snapshot/diff import (used when applying host-admitted state or local persistence).
    pub fn import_bytes(&self, bytes: &[u8]) -> Result<(), CrdtError> {
        let mut guard = self.inner.write().expect("WorldCrdt lock poisoned");
        guard
            .import_snapshot_as_guest(bytes)
            .map_err(|e| CrdtError::Loro(e.to_string()))?;
        // Refresh cached owner if the document was previously empty.
        if guard.owner().is_empty() {
            let doc = guard.doc().clone();
            *guard = WorldDoc::from_doc(doc);
        }
        Ok(())
    }

    /// Host-side D5 admission import: verifies `sender` is owner or a granted editor,
    /// checks size and entity-count caps on a fork, and rejects unauthorized writes.
    pub fn import_diff(&self, sender: &str, diff: &[u8]) -> Result<(), CrdtError> {
        self.inner
            .read()
            .expect("WorldCrdt lock poisoned")
            .import_diff(sender, diff)
            .map_err(|e| CrdtError::Admission(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_syncs_world_seed_and_scene_objects() {
        let host = WorldCrdt::new(1337, ManifoldKind::Sphere, 64.0).unwrap();
        let node = host
            .spawn_object(
                None,
                "blake3:0123456789abcdef",
                [1.0, 64.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
            )
            .unwrap();
        host.set_position(node, [2.0, 64.0, 0.0]).unwrap();
        host.set_voxel([0, 0, 0], [1, 2, 3], 7, 65535).unwrap();

        let snap = host.export_snapshot().unwrap();
        let peer = WorldCrdt::empty();
        peer.import_bytes(&snap).unwrap();

        assert_eq!(peer.world_seed(), Some(1337));
        assert_eq!(peer.planet_radius(), Some(64.0));
        assert_eq!(peer.manifold_kind(), Some(ManifoldKind::Sphere));
        assert_eq!(peer.scene_object_count(), 1);
    }

    #[test]
    fn rejects_out_of_range_voxel_coord() {
        let world = WorldCrdt::new(1, ManifoldKind::Flat, 100.0).unwrap();
        assert!(world.set_voxel([0, 0, 0], [16, 0, 0], 1, 1).is_err());
    }

    #[test]
    fn host_admission_rejects_unauthorized_guest_and_accepts_granted_editor() {
        let host = WorldCrdt::new_with_owner(42, ManifoldKind::Sphere, 64.0, "host-id").unwrap();
        let snap = host.export_snapshot().unwrap();

        let guest = WorldCrdt::empty();
        guest.import_bytes(&snap).unwrap();
        let vv = host.version_vector();
        guest
            .spawn_object(
                None,
                "blake3:deadbeef",
                [0.0, 64.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
            )
            .unwrap();
        let diff = guest.export_updates_since(&vv).unwrap();

        // Unauthorized guest is rejected by D5 admission.
        assert!(host.import_diff("guest-id", &diff).is_err());
        assert_eq!(host.scene_object_count(), 0);

        // Granted editor is admitted.
        host.grant_editor("guest-id");
        assert!(host.import_diff("guest-id", &diff).is_ok());
        assert_eq!(host.scene_object_count(), 1);
    }

    #[test]
    fn profile_syncs_display_name_avatar_hash_and_capsule_color() {
        let host = WorldCrdt::new(7, ManifoldKind::Sphere, 64.0).unwrap();
        let hash = format!("blake3:{}", "b".repeat(64));
        host.set_profile(
            "did:key:z6MkAlice1234567890",
            Some("Alice"),
            Some(&hash),
            Some([0.9, 0.3, 0.2, 1.0]),
        )
        .unwrap();
        assert!(host.set_profile("", Some("Bad"), None, None).is_err());
        assert!(host
            .set_profile(
                "did:key:z6MkAlice1234567890",
                None,
                None,
                Some([f32::NAN; 4])
            )
            .is_err());

        let snap = host.export_snapshot().unwrap();
        let peer = WorldCrdt::empty();
        peer.import_bytes(&snap).unwrap();

        let prof = peer
            .profile("did:key:z6MkAlice1234567890")
            .expect("synced profile");
        assert_eq!(prof.display_name.as_deref(), Some("Alice"));
        assert_eq!(prof.avatar_manifest_hash.as_deref(), Some(hash.as_str()));
        assert_eq!(prof.capsule_color, Some([0.9, 0.3, 0.2, 1.0]));

        // Rename updates display name cleanly.
        peer.set_profile_name("did:key:z6MkAlice1234567890", "Alice Prime")
            .unwrap();
        assert_eq!(
            peer.profile_name("did:key:z6MkAlice1234567890").as_deref(),
            Some("Alice Prime")
        );
    }
}
