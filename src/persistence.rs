//! Atomic disk persistence and checkpoint storage for the playable Bevy client.
//!
//! Writes every `world.loro` snapshot, checkpoint blob, and JSON manifest index via
//! temp-file + `sync_all` + atomic rename (`write_atomic`) so crashes never corrupt
//! existing world state or prior rollback points.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::crdt::WorldCrdt;

/// Default retention cap on automatic checkpoints to prevent unbounded disk growth.
pub const DEFAULT_MAX_AUTO_CHECKPOINTS: usize = 20;

/// Default checkpoint subdirectory name alongside the world file.
pub const CHECKPOINTS_DIR: &str = "checkpoints";

/// JSON manifest filename inside `checkpoints/`.
pub const CHECKPOINT_INDEX_FILE: &str = "index.json";

/// Shared player profile JSON filename inside the Linkpoint Worlds state directory.
pub const PROFILE_FILE: &str = "profile.json";

/// Current schema version for `profile.json`.
pub const PLAYER_PROFILE_VERSION: u32 = 1;

/// Maximum display name length in characters (matches `MAX_SOCIAL_NAME_LEN`).
pub const MAX_PROFILE_NAME_LEN: usize = 64;

/// Maximum bio length in characters.
pub const MAX_PROFILE_BIO_LEN: usize = 280;

/// Returns the default world snapshot path (`~/.linkpoint-worlds/world.loro`).
pub fn default_world_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".linkpoint-worlds").join("world.loro")
}

/// Returns the default player profile path (`~/.linkpoint-worlds/profile.json`).
pub fn default_profile_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".linkpoint-worlds").join(PROFILE_FILE)
}

/// Shared versioned player profile stored in `profile.json`, compatible with `worlds-core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerProfile {
    pub version: u32,
    pub display_name: String,
    pub bio: String,
    pub default_avatar_preset_idx: usize,
}

impl PlayerProfile {
    pub fn new(display_name: String, bio: String, default_avatar_preset_idx: usize) -> Self {
        Self {
            version: PLAYER_PROFILE_VERSION,
            display_name: sanitize_profile_text(&display_name, MAX_PROFILE_NAME_LEN),
            bio: sanitize_profile_text(&bio, MAX_PROFILE_BIO_LEN),
            default_avatar_preset_idx,
        }
    }

    pub fn sanitized(&self) -> Self {
        Self {
            version: if self.version == 0 {
                PLAYER_PROFILE_VERSION
            } else {
                self.version
            },
            display_name: sanitize_profile_text(&self.display_name, MAX_PROFILE_NAME_LEN),
            bio: sanitize_profile_text(&self.bio, MAX_PROFILE_BIO_LEN),
            default_avatar_preset_idx: self.default_avatar_preset_idx,
        }
    }
}

/// Strips control characters, trims whitespace, and bounds a profile text field.
pub fn sanitize_profile_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(max_chars)
        .collect()
}

/// Loads `PlayerProfile` from `path`, returning `Ok(None)` if the file does not exist.
pub fn load_player_profile(path: &Path) -> Result<Option<PlayerProfile>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read profile {}", path.display()))?;
    let parsed = parse_player_profile_json(&text)
        .with_context(|| format!("parse profile {}", path.display()))?;
    let clean = parsed.sanitized();
    if clean.display_name.is_empty() {
        anyhow::bail!("profile display_name must not be empty");
    }
    Ok(Some(clean))
}

/// Atomically persists `PlayerProfile` to `path` via temp file + `sync_all` + rename.
pub fn save_player_profile(path: &Path, profile: &PlayerProfile) -> Result<()> {
    let clean = profile.sanitized();
    anyhow::ensure!(
        !clean.display_name.is_empty(),
        "display_name must not be empty"
    );
    let json = format!(
        "{{\n  \"version\": {},\n  \"display_name\": {},\n  \"bio\": {},\n  \"default_avatar_preset_idx\": {}\n}}\n",
        clean.version,
        json_escape(&clean.display_name),
        json_escape(&clean.bio),
        clean.default_avatar_preset_idx,
    );
    write_atomic(path, json.as_bytes())
}

/// Resolves the startup [`PlayerProfile`] and target `profile.json` path from
/// optional disk state and CLI overrides.
pub fn resolve_startup_profile(
    profile_path: Option<&Path>,
    cli_display_name: Option<&str>,
    cli_avatar_preset: Option<usize>,
    fallback_name: &str,
    preset_count: usize,
) -> (PlayerProfile, PathBuf) {
    let resolved_path = profile_path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_profile_path);

    let mut profile = match load_player_profile(&resolved_path) {
        Ok(Some(loaded)) => loaded,
        Ok(None) => PlayerProfile::new(fallback_name.to_string(), String::new(), 0),
        Err(err) => {
            eprintln!(
                "[PROFILE] failed loading {}: {err:#}; using defaults",
                resolved_path.display()
            );
            PlayerProfile::new(fallback_name.to_string(), String::new(), 0)
        }
    };

    if let Some(name) = cli_display_name {
        let clean = sanitize_profile_text(name, MAX_PROFILE_NAME_LEN);
        if !clean.is_empty() {
            profile.display_name = clean;
        }
    }

    if let Some(preset) = cli_avatar_preset {
        profile.default_avatar_preset_idx = preset;
    }

    if preset_count > 0 && profile.default_avatar_preset_idx >= preset_count {
        profile.default_avatar_preset_idx = 0;
    }

    (profile, resolved_path)
}

/// Returns the current UNIX timestamp in seconds.
pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Atomically writes `bytes` to `path` via a sibling `.tmp` file + `sync_all` + `rename`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create directory {}", parent.display()))?;
        }
    }
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp = match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => path.with_file_name(format!("{name}.tmp.{pid}.{seq}")),
        None => path.with_extension(format!("tmp.{pid}.{seq}")),
    };
    {
        let mut file = std::fs::File::create(&tmp)
            .with_context(|| format!("create temp file {}", tmp.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("write temp file {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("sync temp file {}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

/// Exports and atomically saves `crdt` to `path`.
pub fn save_world_snapshot(path: &Path, crdt: &WorldCrdt) -> Result<()> {
    let bytes = crdt.export_snapshot()?;
    write_atomic(path, &bytes)
}

/// Loads an existing `WorldCrdt` snapshot from `path`, returning `Ok(None)` if absent.
pub fn load_world_snapshot(path: &Path) -> Result<Option<WorldCrdt>> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes =
        std::fs::read(path).with_context(|| format!("read world snapshot {}", path.display()))?;
    let crdt = WorldCrdt::from_snapshot(&bytes)
        .with_context(|| format!("import world snapshot {}", path.display()))?;
    Ok(Some(crdt))
}

/// Metadata for a saved local client checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCheckpointMeta {
    pub name: String,
    pub created_at_unix_secs: u64,
    pub snapshot_bytes_len: usize,
    pub automatic: bool,
    pub file_name: String,
}

#[derive(Debug, Clone)]
struct StoredEntry {
    meta: LocalCheckpointMeta,
    snapshot_bytes: Vec<u8>,
}

/// Disk-backed (or in-memory) checkpoint store for the Bevy client.
#[derive(Debug, Clone)]
pub struct LocalCheckpointStore {
    entries: BTreeMap<String, StoredEntry>,
    latest_name: Option<String>,
    storage_dir: Option<PathBuf>,
    max_auto_checkpoints: usize,
}

impl LocalCheckpointStore {
    /// Creates an in-memory checkpoint store (used when `--no-save` is active).
    pub fn in_memory(max_auto_checkpoints: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            latest_name: None,
            storage_dir: None,
            max_auto_checkpoints,
        }
    }

    /// Opens or creates a disk-backed checkpoint store under `<state_dir>/checkpoints/`.
    pub fn open(state_dir: &Path, max_auto_checkpoints: usize) -> Result<Self> {
        let checkpoints_dir = state_dir.join(CHECKPOINTS_DIR);
        std::fs::create_dir_all(&checkpoints_dir)
            .with_context(|| format!("create checkpoints dir {}", checkpoints_dir.display()))?;

        let mut store = Self {
            entries: BTreeMap::new(),
            latest_name: None,
            storage_dir: Some(checkpoints_dir.clone()),
            max_auto_checkpoints,
        };

        let index_path = checkpoints_dir.join(CHECKPOINT_INDEX_FILE);
        if !index_path.exists() {
            return Ok(store);
        }

        let raw = std::fs::read_to_string(&index_path)
            .with_context(|| format!("read checkpoint index {}", index_path.display()))?;
        let (latest_name, metas) = parse_manifest_json(&raw);

        for mut meta in metas {
            let safe_file = Path::new(&meta.file_name)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| checkpoint_blob_filename(&meta.name));
            meta.file_name = safe_file;
            let blob_path = checkpoints_dir.join(&meta.file_name);
            if let Ok(snapshot_bytes) = std::fs::read(&blob_path) {
                meta.snapshot_bytes_len = snapshot_bytes.len();
                store.entries.insert(
                    meta.name.clone(),
                    StoredEntry {
                        meta,
                        snapshot_bytes,
                    },
                );
            }
        }

        if let Some(latest) = latest_name {
            if store.entries.contains_key(&latest) {
                store.latest_name = Some(latest);
            }
        }
        if store.latest_name.is_none() {
            store.latest_name = store.newest_entry_name();
        }

        Ok(store)
    }

    /// Saves a named checkpoint (manual or automatic), persists atomically, and prunes
    /// oldest automatic checkpoints beyond `max_auto_checkpoints`.
    pub fn save_checkpoint(
        &mut self,
        name: impl Into<String>,
        snapshot_bytes: Vec<u8>,
        automatic: bool,
    ) -> Result<LocalCheckpointMeta> {
        self.save_checkpoint_at(name, current_unix_secs(), snapshot_bytes, automatic)
    }

    /// Saves a checkpoint with an explicit timestamp (useful for deterministic tests).
    pub fn save_checkpoint_at(
        &mut self,
        name: impl Into<String>,
        now_unix_secs: u64,
        snapshot_bytes: Vec<u8>,
        automatic: bool,
    ) -> Result<LocalCheckpointMeta> {
        let name = name.into();
        let file_name = checkpoint_blob_filename(&name);
        let meta = LocalCheckpointMeta {
            name: name.clone(),
            created_at_unix_secs: now_unix_secs,
            snapshot_bytes_len: snapshot_bytes.len(),
            automatic,
            file_name: file_name.clone(),
        };

        if let Some(dir) = &self.storage_dir {
            write_atomic(&dir.join(&file_name), &snapshot_bytes)?;
        }

        self.latest_name = Some(name.clone());
        self.entries.insert(
            name,
            StoredEntry {
                meta: meta.clone(),
                snapshot_bytes,
            },
        );

        let pruned_files = self.prune_automatic();
        self.write_manifest()?;
        if let Some(dir) = &self.storage_dir {
            for f in pruned_files {
                let _ = std::fs::remove_file(dir.join(f));
            }
        }
        Ok(meta)
    }

    /// Saves a manual checkpoint with an auto-generated unique `manual-<ts>` name.
    pub fn save_manual_default(&mut self, snapshot_bytes: Vec<u8>) -> Result<LocalCheckpointMeta> {
        let now = current_unix_secs();
        let mut candidate = format!("manual-{now}");
        let mut suffix = 1u32;
        while self.entries.contains_key(&candidate) {
            candidate = format!("manual-{now}-{suffix}");
            suffix += 1;
        }
        self.save_checkpoint_at(candidate, now, snapshot_bytes, false)
    }

    /// Saves an automatic checkpoint with a unique `auto-<ts>` name.
    pub fn save_automatic(&mut self, snapshot_bytes: Vec<u8>) -> Result<LocalCheckpointMeta> {
        let now = current_unix_secs();
        let mut candidate = format!("auto-{now}");
        let mut suffix = 1u32;
        while self.entries.contains_key(&candidate) {
            candidate = format!("auto-{now}-{suffix}");
            suffix += 1;
        }
        self.save_checkpoint_at(candidate, now, snapshot_bytes, true)
    }

    /// Returns metadata for all stored checkpoints sorted chronologically.
    pub fn list(&self) -> Vec<LocalCheckpointMeta> {
        let mut items: Vec<LocalCheckpointMeta> =
            self.entries.values().map(|e| e.meta.clone()).collect();
        items.sort_by(|a, b| {
            a.created_at_unix_secs
                .cmp(&b.created_at_unix_secs)
                .then_with(|| a.name.cmp(&b.name))
        });
        items
    }

    /// Retrieves snapshot bytes for a named checkpoint.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.entries.get(name).map(|e| e.snapshot_bytes.as_slice())
    }

    /// Returns `(name, snapshot_bytes)` for the latest saved checkpoint.
    pub fn latest_checkpoint(&self) -> Option<(String, Vec<u8>)> {
        let name = self
            .latest_name
            .clone()
            .or_else(|| self.newest_entry_name())?;
        let entry = self.entries.get(&name)?;
        Some((name, entry.snapshot_bytes.clone()))
    }

    /// Explicitly deletes a checkpoint by name.
    pub fn delete(&mut self, name: &str) -> Result<bool> {
        let Some(removed) = self.entries.remove(name) else {
            return Ok(false);
        };
        if self.latest_name.as_deref() == Some(name) {
            self.latest_name = self.newest_entry_name();
        }
        self.write_manifest()?;
        if let Some(dir) = &self.storage_dir {
            let _ = std::fs::remove_file(dir.join(removed.meta.file_name));
        }
        Ok(true)
    }

    fn newest_entry_name(&self) -> Option<String> {
        self.entries
            .values()
            .max_by(|a, b| {
                a.meta
                    .created_at_unix_secs
                    .cmp(&b.meta.created_at_unix_secs)
                    .then_with(|| a.meta.name.cmp(&b.meta.name))
            })
            .map(|e| e.meta.name.clone())
    }

    fn prune_automatic(&mut self) -> Vec<String> {
        let mut auto_keys: Vec<(u64, String)> = self
            .entries
            .values()
            .filter(|e| e.meta.automatic)
            .map(|e| (e.meta.created_at_unix_secs, e.meta.name.clone()))
            .collect();
        if auto_keys.len() <= self.max_auto_checkpoints {
            return Vec::new();
        }
        auto_keys.sort();
        let excess = auto_keys.len() - self.max_auto_checkpoints;
        let mut pruned = Vec::with_capacity(excess);
        for (_, key) in auto_keys.into_iter().take(excess) {
            if let Some(removed) = self.entries.remove(&key) {
                pruned.push(removed.meta.file_name);
                if self.latest_name.as_deref() == Some(key.as_str()) {
                    self.latest_name = self.newest_entry_name();
                }
            }
        }
        pruned
    }

    fn write_manifest(&self) -> Result<()> {
        let Some(dir) = &self.storage_dir else {
            return Ok(());
        };
        let json = render_manifest_json(
            self.latest_name.as_deref(),
            self.max_auto_checkpoints,
            &self.list(),
        );
        write_atomic(&dir.join(CHECKPOINT_INDEX_FILE), json.as_bytes())
    }
}

fn checkpoint_blob_filename(name: &str) -> String {
    let mut sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if sanitized.is_empty() {
        sanitized.push_str("checkpoint");
    }
    // FNV-1a 64-bit suffix prevents collisions when two names sanitize identically.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in name.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{sanitized}-{hash:08x}.loro")
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn render_manifest_json(
    latest_name: Option<&str>,
    max_auto: usize,
    entries: &[LocalCheckpointMeta],
) -> String {
    let mut out = String::from("{\n  \"version\": 1,\n");
    match latest_name {
        Some(name) => out.push_str(&format!("  \"latest_name\": {},\n", json_escape(name))),
        None => out.push_str("  \"latest_name\": null,\n"),
    }
    out.push_str(&format!("  \"max_auto_checkpoints\": {max_auto},\n"));
    out.push_str("  \"entries\": [\n");
    for (idx, meta) in entries.iter().enumerate() {
        let comma = if idx + 1 < entries.len() { "," } else { "" };
        out.push_str(&format!(
            "    {{\"name\": {}, \"created_at_unix_secs\": {}, \"snapshot_bytes_len\": {}, \"automatic\": {}, \"file_name\": {}}}{comma}\n",
            json_escape(&meta.name),
            meta.created_at_unix_secs,
            meta.snapshot_bytes_len,
            meta.automatic,
            json_escape(&meta.file_name),
        ));
    }
    out.push_str("  ]\n}\n");
    out
}

fn parse_manifest_json(raw: &str) -> (Option<String>, Vec<LocalCheckpointMeta>) {
    let mut latest_name = None;
    let mut entries = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("\"latest_name\":") {
            let val = rest.trim().trim_end_matches(',');
            if val != "null" {
                latest_name = extract_json_string(val);
            }
        } else if trimmed.starts_with("{\"name\":") {
            let name = extract_field_string(trimmed, "\"name\":").unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let created_at_unix_secs =
                extract_field_u64(trimmed, "\"created_at_unix_secs\":").unwrap_or(0);
            let snapshot_bytes_len =
                extract_field_u64(trimmed, "\"snapshot_bytes_len\":").unwrap_or(0) as usize;
            let automatic = extract_field_bool(trimmed, "\"automatic\":").unwrap_or(false);
            let file_name = extract_field_string(trimmed, "\"file_name\":")
                .unwrap_or_else(|| checkpoint_blob_filename(&name));
            entries.push(LocalCheckpointMeta {
                name,
                created_at_unix_secs,
                snapshot_bytes_len,
                automatic,
                file_name,
            });
        }
    }
    (latest_name, entries)
}

fn extract_field_string(line: &str, key: &str) -> Option<String> {
    let idx = line.find(key)?;
    let rest = line[idx + key.len()..].trim_start();
    extract_json_string(rest)
}

fn extract_json_string(s: &str) -> Option<String> {
    let mut chars = s.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for ch in chars {
        if escaped {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn extract_field_u64(line: &str, key: &str) -> Option<u64> {
    let idx = line.find(key)?;
    let rest = line[idx + key.len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn extract_field_bool(line: &str, key: &str) -> Option<bool> {
    let idx = line.find(key)?;
    let rest = line[idx + key.len()..].trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn parse_player_profile_json(text: &str) -> Result<PlayerProfile> {
    let mut version = PLAYER_PROFILE_VERSION;
    let mut display_name: Option<String> = None;
    let mut bio = String::new();
    let mut default_avatar_preset_idx: usize = 0;

    let bytes = text.as_bytes();
    let mut i = 0;
    let skip_ws = |idx: &mut usize| {
        while *idx < bytes.len() && bytes[*idx].is_ascii_whitespace() {
            *idx += 1;
        }
    };

    skip_ws(&mut i);
    if i >= bytes.len() || bytes[i] != b'{' {
        anyhow::bail!("expected JSON object");
    }
    i += 1;

    loop {
        skip_ws(&mut i);
        if i >= bytes.len() {
            anyhow::bail!("unexpected end of JSON object");
        }
        if bytes[i] == b'}' {
            break;
        }
        let (key, next_i) = parse_json_string_at(text, i)?;
        i = next_i;
        skip_ws(&mut i);
        if i >= bytes.len() || bytes[i] != b':' {
            anyhow::bail!("expected ':' after key '{key}'");
        }
        i += 1;
        skip_ws(&mut i);

        match key.as_str() {
            "version" => {
                let (num, next_i) = parse_json_u64_at(text, i)?;
                version = num as u32;
                i = next_i;
            }
            "display_name" => {
                let (val, next_i) = parse_json_string_at(text, i)?;
                display_name = Some(val);
                i = next_i;
            }
            "bio" => {
                let (val, next_i) = parse_json_string_at(text, i)?;
                bio = val;
                i = next_i;
            }
            "default_avatar_preset_idx" => {
                let (num, next_i) = parse_json_u64_at(text, i)?;
                default_avatar_preset_idx = num as usize;
                i = next_i;
            }
            _ => {
                i = skip_json_value_at(text, i)?;
            }
        }

        skip_ws(&mut i);
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
        } else if i < bytes.len() && bytes[i] == b'}' {
            break;
        } else {
            anyhow::bail!("expected ',' or '}}' in profile JSON");
        }
    }

    let display_name =
        display_name.ok_or_else(|| anyhow::anyhow!("missing display_name in profile JSON"))?;
    Ok(PlayerProfile {
        version,
        display_name,
        bio,
        default_avatar_preset_idx,
    })
}

fn parse_json_string_at(text: &str, start: usize) -> Result<(String, usize)> {
    let slice = &text[start..];
    let mut chars = slice.char_indices();
    match chars.next() {
        Some((_, '"')) => {}
        _ => anyhow::bail!("expected JSON string"),
    }
    let mut out = String::new();
    while let Some((rel_idx, ch)) = chars.next() {
        match ch {
            '"' => return Ok((out, start + rel_idx + 1)),
            '\\' => {
                let (_, esc) = chars
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("unterminated JSON escape"))?;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    'u' => {
                        let mut hex_buf = String::with_capacity(4);
                        for _ in 0..4 {
                            let (_, h) = chars
                                .next()
                                .ok_or_else(|| anyhow::anyhow!("truncated \\u escape"))?;
                            hex_buf.push(h);
                        }
                        if let Ok(code) = u32::from_str_radix(&hex_buf, 16) {
                            if let Some(c) = char::from_u32(code) {
                                out.push(c);
                            }
                        }
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    anyhow::bail!("unterminated JSON string")
}

fn parse_json_u64_at(text: &str, start: usize) -> Result<(u64, usize)> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        anyhow::bail!("expected non-negative integer in JSON");
    }
    let num = text[start..i]
        .parse::<u64>()
        .context("parse JSON integer")?;
    Ok((num, i))
}

fn skip_json_value_at(text: &str, start: usize) -> Result<usize> {
    let bytes = text.as_bytes();
    if start >= bytes.len() {
        anyhow::bail!("unexpected end of JSON value");
    }
    match bytes[start] {
        b'"' => Ok(parse_json_string_at(text, start)?.1),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut i = start;
            while i < bytes.len() {
                match bytes[i] {
                    b'"' => {
                        i = parse_json_string_at(text, i)?.1;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Ok(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            anyhow::bail!("unterminated composite JSON value")
        }
        _ => {
            let mut i = start;
            while i < bytes.len()
                && !matches!(bytes[i], b',' | b'}' | b']')
                && !bytes[i].is_ascii_whitespace()
            {
                i += 1;
            }
            Ok(i)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::PropKind;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "lpw-persist-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn world_snapshot_round_trip_and_simulated_crash_leaves_valid_file_intact() {
        let dir = temp_dir("snapshot-rt");
        let world_path = dir.join("world.loro");

        let crdt = WorldCrdt::new(1337, 48.0);
        let id = crdt
            .spawn_prop(
                PropKind::Cube,
                [1.5, 48.5, -2.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0],
                PropKind::Cube.default_color(),
            )
            .unwrap();
        save_world_snapshot(&world_path, &crdt).unwrap();

        // Simulate a crash mid-write leaving a truncated `.tmp` sibling file.
        std::fs::write(dir.join("world.loro.tmp"), b"corrupt partial write").unwrap();

        let loaded = load_world_snapshot(&world_path)
            .unwrap()
            .expect("world loaded");
        assert_eq!(loaded.world_params(), Some((1337, 48.0)));
        let props = loaded.list_props();
        assert_eq!(props.len(), 1);
        assert_eq!(props[0].id, id);
        assert_eq!(props[0].pos, [1.5, 48.5, -2.0]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checkpoint_store_disk_round_trip_and_auto_retention_preserves_manual() {
        let dir = temp_dir("cp-prune");
        let mut store = LocalCheckpointStore::open(&dir, 3).unwrap();

        store
            .save_checkpoint_at("keep-manual", 100, b"manual-snap".to_vec(), false)
            .unwrap();
        for i in 0..5u64 {
            store
                .save_checkpoint_at(
                    format!("auto-{i}"),
                    200 + i,
                    format!("auto-snap-{i}").into_bytes(),
                    true,
                )
                .unwrap();
        }

        // Reopen from disk to verify persistence and pruning.
        let reloaded = LocalCheckpointStore::open(&dir, 3).unwrap();
        let names: Vec<String> = reloaded.list().into_iter().map(|m| m.name).collect();
        assert_eq!(names, vec!["keep-manual", "auto-2", "auto-3", "auto-4"]);
        assert_eq!(reloaded.get("keep-manual"), Some(b"manual-snap".as_slice()));
        assert_eq!(reloaded.get("auto-0"), None);
        assert_eq!(reloaded.get("auto-1"), None);
        assert_eq!(reloaded.get("auto-4"), Some(b"auto-snap-4".as_slice()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn player_profile_json_round_trip_and_startup_resolution() {
        let dir = temp_dir("profile-rt");
        let path = dir.join(PROFILE_FILE);

        let original = PlayerProfile::new(
            "Captain \"Nova\" \\ Builder".to_string(),
            "Building spherical worlds & testing avatars".to_string(),
            2,
        );
        save_player_profile(&path, &original).unwrap();

        let loaded = load_player_profile(&path).unwrap().expect("profile loaded");
        assert_eq!(loaded, original);

        // Startup resolution uses saved profile when no CLI override is passed.
        let (resolved, resolved_path) =
            resolve_startup_profile(Some(&path), None, None, "Player (HOST)", 3);
        assert_eq!(resolved, original);
        assert_eq!(resolved_path, path);

        // CLI overrides take precedence while preserving bio from disk.
        let (overridden, _) =
            resolve_startup_profile(Some(&path), Some("GuestOverride"), Some(1), "Fallback", 3);
        assert_eq!(overridden.display_name, "GuestOverride");
        assert_eq!(overridden.bio, original.bio);
        assert_eq!(overridden.default_avatar_preset_idx, 1);

        // Out-of-range preset index clamps safely back to 0.
        let (clamped, _) = resolve_startup_profile(Some(&path), None, Some(99), "Fallback", 3);
        assert_eq!(clamped.default_avatar_preset_idx, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
