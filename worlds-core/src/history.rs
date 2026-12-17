//! Local persistence for recently visited and bookmarked worlds so users can
//! rejoin quickly without needing a new invite link.

use crate::json::{self, obj, JsonValue};
use crate::signed_invite::now_unix_secs;
use crate::world::ManifoldKind;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const MAX_RECENT_WORLDS: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub struct SavedWorldEntry {
    pub id: String,
    pub world_name: String,
    pub manifold: ManifoldKind,
    pub radius: f64,
    pub world_seed: u64,
    pub topic_fingerprint: String,
    pub host_fingerprint: String,
    pub invite_uri: String,
    pub last_visited: u64,
    pub bookmarked: bool,
    pub is_hosted_by_me: bool,
}

impl SavedWorldEntry {
    pub fn to_json(&self) -> JsonValue {
        obj(vec![
            ("id", JsonValue::String(self.id.clone())),
            ("world_name", JsonValue::String(self.world_name.clone())),
            ("manifold", JsonValue::String(self.manifold.as_str().into())),
            ("radius", JsonValue::Number(self.radius)),
            ("world_seed", JsonValue::String(self.world_seed.to_string())),
            (
                "topic_fingerprint",
                JsonValue::String(self.topic_fingerprint.clone()),
            ),
            (
                "host_fingerprint",
                JsonValue::String(self.host_fingerprint.clone()),
            ),
            ("invite_uri", JsonValue::String(self.invite_uri.clone())),
            ("last_visited", JsonValue::Number(self.last_visited as f64)),
            ("bookmarked", JsonValue::Bool(self.bookmarked)),
            ("is_hosted_by_me", JsonValue::Bool(self.is_hosted_by_me)),
        ])
    }

    pub fn from_json(v: &JsonValue) -> Option<Self> {
        Some(Self {
            id: v.get("id")?.as_str()?.to_string(),
            world_name: v.get("world_name")?.as_str()?.to_string(),
            manifold: ManifoldKind::from_str_loose(v.get("manifold")?.as_str()?)?,
            radius: v.get("radius")?.as_f64()?,
            world_seed: v.get("world_seed")?.as_str()?.parse().ok()?,
            topic_fingerprint: v
                .get("topic_fingerprint")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            host_fingerprint: v
                .get("host_fingerprint")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            invite_uri: v.get("invite_uri")?.as_str()?.to_string(),
            last_visited: v.get("last_visited")?.as_u64()?,
            bookmarked: v
                .get("bookmarked")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            is_hosted_by_me: v
                .get("is_hosted_by_me")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
        })
    }
}

#[derive(Debug, Clone)]
pub struct WorldHistoryStore {
    path: PathBuf,
    entries: Vec<SavedWorldEntry>,
}

impl WorldHistoryStore {
    pub fn load_or_empty(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let entries = fs::read_to_string(&path)
            .ok()
            .and_then(|s| json::parse(&s).ok())
            .and_then(|v| {
                v.as_arr()
                    .map(|arr| arr.iter().filter_map(SavedWorldEntry::from_json).collect())
            })
            .unwrap_or_default();
        Self { path, entries }
    }

    pub fn entries(&self) -> &[SavedWorldEntry] {
        &self.entries
    }

    pub fn record_visit(&mut self, mut entry: SavedWorldEntry) -> io::Result<()> {
        entry.last_visited = now_unix_secs();
        if let Some(existing) = self.entries.iter_mut().find(|e| e.id == entry.id) {
            entry.bookmarked = existing.bookmarked || entry.bookmarked;
            *existing = entry;
        } else {
            self.entries.push(entry);
        }
        self.sort_and_trim();
        self.save()
    }

    pub fn set_bookmarked(&mut self, id: &str, bookmarked: bool) -> io::Result<bool> {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.bookmarked = bookmarked;
            self.sort_and_trim();
            self.save()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn remove(&mut self, id: &str) -> io::Result<bool> {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        if self.entries.len() != before {
            self.save()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn to_json(&self) -> JsonValue {
        JsonValue::Array(self.entries.iter().map(SavedWorldEntry::to_json).collect())
    }

    fn sort_and_trim(&mut self) {
        // Bookmarked worlds first, then most recently visited
        self.entries.sort_by(|a, b| {
            b.bookmarked
                .cmp(&a.bookmarked)
                .then_with(|| b.last_visited.cmp(&a.last_visited))
        });
        let mut non_bookmarked = 0usize;
        self.entries.retain(|e| {
            if e.bookmarked {
                true
            } else {
                non_bookmarked += 1;
                non_bookmarked <= MAX_RECENT_WORLDS
            }
        });
    }

    fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let body = self.to_json().to_json_string();
        fs::write(&self.path, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_recent_and_bookmarked_worlds() {
        let path = std::env::temp_dir().join(format!(
            "lp_worlds_history_test_{}.json",
            crate::crypto::random_u64()
        ));
        let mut store = WorldHistoryStore::load_or_empty(&path);
        store
            .record_visit(SavedWorldEntry {
                id: "world-1".into(),
                world_name: "Solstice Sphere".into(),
                manifold: ManifoldKind::Sphere,
                radius: 64.0,
                world_seed: 123456,
                topic_fingerprint: "aabbccddeeff".into(),
                host_fingerprint: "1122334455667788".into(),
                invite_uri: "linkpoint://join#abc".into(),
                last_visited: 0,
                bookmarked: false,
                is_hosted_by_me: true,
            })
            .unwrap();
        assert!(store.set_bookmarked("world-1", true).unwrap());

        let reloaded = WorldHistoryStore::load_or_empty(&path);
        assert_eq!(reloaded.entries().len(), 1);
        assert!(reloaded.entries()[0].bookmarked);
        assert_eq!(reloaded.entries()[0].world_name, "Solstice Sphere");
        let _ = fs::remove_file(&path);
    }
}
