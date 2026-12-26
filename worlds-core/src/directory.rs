//! Federated HTTP directory feed model (`GET /v1/worlds/index.json`),
//! Ed25519 cryptographic signature verification (`Verified` / `Unsigned` /
//! `Invalid Signature`), `PeerSafetyStore` author/curator filtering,
//! query filtering, and bounded HTTP(S) fetching.
//!
//! Aligns with:
//! - `docs/SUBSYSTEM-SPECS.md` §3.4 (`GET /v1/worlds/index.json`)
//! - `world-directory/src/commonMain/kotlin/app/linkpoint/worlds/directory/Directory.kt`

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use iroh::EndpointId;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url;

use crate::identity::decode_did_key;
use crate::safety::PeerSafetyStore;

/// Current federated directory feed schema version (`docs/SUBSYSTEM-SPECS.md` §3.4).
pub const DIRECTORY_SCHEMA_VERSION: u32 = 1;

/// Maximum response body size for directory feeds and proxied thumbnails (2 MiB).
pub const MAX_DIRECTORY_HTTP_BYTES: usize = 2 * 1024 * 1024;

/// Default network timeout for directory feed and thumbnail proxy requests (5 s).
pub const DEFAULT_DIRECTORY_HTTP_TIMEOUT: Duration = Duration::from_secs(5);

const ENTRY_SIGNING_DOMAIN: &str = "linkpoint-directory-entry-v1";
const FEED_SIGNING_DOMAIN: &str = "linkpoint-directory-feed-v1";

fn default_schema_version() -> u32 {
    DIRECTORY_SCHEMA_VERSION
}

fn default_entry_version() -> u32 {
    1
}

fn default_radius() -> f64 {
    64.0
}

fn default_shape() -> String {
    "sphere".to_string()
}

fn default_seed() -> String {
    "0".to_string()
}

fn default_validation_status() -> String {
    "unchecked".to_string()
}

fn default_true() -> bool {
    true
}

fn deserialize_seed<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        serde_json::Value::Null => Ok(default_seed()),
        other => Err(serde::de::Error::custom(format!(
            "expected string or number for seed, got {other}"
        ))),
    }
}

/// Entry kind matching `EntryKind` in `world-directory/.../Directory.kt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    LiveGrid,
    LpworldPackage,
    LanInvite,
    ManifoldTicket,
}

impl EntryKind {
    pub fn wire_name(self) -> &'static str {
        match self {
            EntryKind::LiveGrid => "live_grid",
            EntryKind::LpworldPackage => "lpworld_package",
            EntryKind::LanInvite => "lan_invite",
            EntryKind::ManifoldTicket => "manifold_ticket",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            EntryKind::LiveGrid => "Live Grid",
            EntryKind::LpworldPackage => "Classic Package",
            EntryKind::LanInvite => "LAN World",
            EntryKind::ManifoldTicket => "Manifold World",
        }
    }

    /// Matches either exact wire names (`live_grid`, `lpworld_package`, `lan_invite`,
    /// `manifold_ticket`) or spec shorthand (`classic`, `manifold`, `live_grid`).
    pub fn matches_filter(self, raw_filter: &str) -> bool {
        let f = raw_filter.trim().to_ascii_lowercase();
        if f.is_empty() || f == "all" {
            return true;
        }
        match f.as_str() {
            "manifold" | "manifold_ticket" => self == EntryKind::ManifoldTicket,
            "classic" => matches!(self, EntryKind::LpworldPackage | EntryKind::LanInvite),
            "lpworld_package" => self == EntryKind::LpworldPackage,
            "lan_invite" => self == EntryKind::LanInvite,
            "live_grid" | "grid" => self == EntryKind::LiveGrid,
            _ => self.wire_name() == f,
        }
    }
}

/// Content maturity rating (`G` General, `M` Moderate, `A` Adult).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
pub enum MaturityRating {
    #[default]
    G,
    M,
    A,
}

impl MaturityRating {
    pub fn as_str(self) -> &'static str {
        match self {
            MaturityRating::G => "G",
            MaturityRating::M => "M",
            MaturityRating::A => "A",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "G" | "GENERAL" | "PG" => Some(MaturityRating::G),
            "M" | "MODERATE" | "MATURE" => Some(MaturityRating::M),
            "A" | "ADULT" => Some(MaturityRating::A),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for MaturityRating {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt = Option::<String>::deserialize(deserializer)?;
        match opt {
            None => Ok(MaturityRating::G),
            Some(s) if s.trim().is_empty() => Ok(MaturityRating::G),
            Some(s) => MaturityRating::parse_loose(&s).ok_or_else(|| {
                serde::de::Error::custom(format!("invalid maturity rating '{s}' (expected G|M|A)"))
            }),
        }
    }
}

impl fmt::Display for MaturityRating {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Live Second Life / OpenSim grid reference (`GridRef` in `Directory.kt`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GridRef {
    #[serde(default)]
    pub grid_key: String,
    #[serde(default)]
    pub grid_name: String,
    #[serde(default)]
    pub login_uri: String,
    #[serde(default)]
    pub grid_info_uri: String,
    #[serde(default)]
    pub region_name: String,
    #[serde(default)]
    pub spawn: Vec<f64>,
    #[serde(default)]
    pub slurl: String,
}

/// Classic `.lpworld` / `.oar` package reference (`PackageRef` in `Directory.kt`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageRef {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub world_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub has_map_tile: bool,
    #[serde(default)]
    pub import_loss_summaries: Vec<String>,
}

/// Track B manifold world reference (`ManifoldRef` in `Directory.kt` & `SUBSYSTEM-SPECS.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifoldRef {
    #[serde(default)]
    pub ticket: String,
    #[serde(default = "default_shape")]
    pub shape: String,
    #[serde(default = "default_seed", deserialize_with = "deserialize_seed")]
    pub seed: String,
    #[serde(default = "default_radius")]
    pub radius: f64,
    #[serde(default)]
    pub owner_key: String,
}

impl Default for ManifoldRef {
    fn default() -> Self {
        Self {
            ticket: String::new(),
            shape: default_shape(),
            seed: default_seed(),
            radius: default_radius(),
            owner_key: String::new(),
        }
    }
}

/// Entry verification metadata (`Verification` in `Directory.kt` & `SUBSYSTEM-SPECS.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Verification {
    #[serde(default)]
    pub signed: bool,
    #[serde(default)]
    pub author_key: String,
    #[serde(default = "default_validation_status")]
    pub validation_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

impl Default for Verification {
    fn default() -> Self {
        Self {
            signed: false,
            author_key: String::new(),
            validation_status: default_validation_status(),
            signature: None,
        }
    }
}

/// Honest viewer compatibility flags (`PlatformSupport` in `Directory.kt` & `SUBSYSTEM-SPECS.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformSupport {
    #[serde(default = "default_true")]
    pub classic_viewer: bool,
    #[serde(default)]
    pub manifold_viewer: bool,
    #[serde(default = "default_true")]
    pub text_client: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_badge: Option<String>,
}

impl Default for PlatformSupport {
    fn default() -> Self {
        Self {
            classic_viewer: true,
            manifold_viewer: false,
            text_client: true,
            tier_badge: None,
        }
    }
}

/// A single directory world listing aligning with `DirectoryEntry` in `Directory.kt`
/// and `docs/SUBSYSTEM-SPECS.md:L352-L380`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryEntry {
    pub entry_id: String,
    pub entry_kind: EntryKind,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub maturity: MaturityRating,
    #[serde(default)]
    pub content_warnings: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub map_tile_url: String,
    #[serde(default)]
    pub invite_required: bool,
    #[serde(default = "default_entry_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid: Option<GridRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<PackageRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifold: Option<ManifoldRef>,
    #[serde(default)]
    pub verification: Verification,
    #[serde(default)]
    pub platform_support: PlatformSupport,
}

/// Federated directory feed payload (`GET /v1/worlds/index.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryFeed {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub feed_id: String,
    #[serde(default)]
    pub feed_name: String,
    #[serde(default)]
    pub curator_key: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abuse_report_url: Option<String>,
    #[serde(default)]
    pub entries: Vec<DirectoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_signature: Option<String>,
}

impl Default for DirectoryFeed {
    fn default() -> Self {
        Self {
            schema_version: DIRECTORY_SCHEMA_VERSION,
            feed_id: String::new(),
            feed_name: String::new(),
            curator_key: String::new(),
            updated_at: String::new(),
            next_page_url: None,
            abuse_report_url: None,
            entries: Vec::new(),
            feed_signature: None,
        }
    }
}

/// Cryptographic verification classification (`docs/SUBSYSTEM-SPECS.md:L385-L388`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationState {
    Verified,
    Unsigned,
    InvalidSignature,
}

impl VerificationState {
    pub fn label(self) -> &'static str {
        match self {
            VerificationState::Verified => "Verified",
            VerificationState::Unsigned => "Unsigned",
            VerificationState::InvalidSignature => "Invalid Signature",
        }
    }
}

/// Search and filter parameters matching `GET /v1/worlds/index.json` & `GET /api/directory`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryQuery {
    pub q: Option<String>,
    pub kind: Option<String>,
    /// Allowed maturity ratings. Defaults to `[MaturityRating::G]`; `A` is excluded unless explicitly present.
    pub maturity: Vec<MaturityRating>,
    pub tag: Option<String>,
    /// 1-indexed page number.
    pub page: usize,
    /// Page size clamped to `1..=100`.
    pub limit: usize,
}

impl Default for DirectoryQuery {
    fn default() -> Self {
        Self {
            q: None,
            kind: None,
            maturity: vec![MaturityRating::G],
            tag: None,
            page: 1,
            limit: 24,
        }
    }
}

impl DirectoryQuery {
    pub fn normalized(mut self) -> Self {
        if self.maturity.is_empty() {
            self.maturity.push(MaturityRating::G);
        }
        if self.page == 0 {
            self.page = 1;
        }
        self.limit = self.limit.clamp(1, 100);
        self.q = self
            .q
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.kind = self
            .kind
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.tag = self
            .tag
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    pub fn matches_entry(&self, entry: &DirectoryEntry) -> bool {
        if !self.maturity.contains(&entry.maturity) {
            return false;
        }
        if let Some(ref kind) = self.kind {
            if !entry.entry_kind.matches_filter(kind) {
                return false;
            }
        }
        if let Some(ref tag) = self.tag {
            let needle = tag.to_ascii_lowercase();
            if !entry.tags.iter().any(|t| t.to_ascii_lowercase() == needle) {
                return false;
            }
        }
        if let Some(ref q) = self.q {
            let needle = q.to_ascii_lowercase();
            let hit = entry.title.to_ascii_lowercase().contains(&needle)
                || entry.description.to_ascii_lowercase().contains(&needle)
                || entry.owner.to_ascii_lowercase().contains(&needle)
                || entry
                    .tags
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&needle));
            if !hit {
                return false;
            }
        }
        true
    }
}

/// Format an Ed25519 verifying key as `"ed25519:<base64url-32-bytes>"`.
pub fn format_verifying_key(key: &VerifyingKey) -> String {
    format!("ed25519:{}", URL_SAFE_NO_PAD.encode(key.as_bytes()))
}

/// Format an Ed25519 signature as `"ed25519:<base64url-64-bytes>"`.
pub fn format_ed25519_signature(sig: &Signature) -> String {
    format!("ed25519:{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()))
}

/// Parse an `"ed25519:<base64url>"` or `"did:key:z..."` public key into a [`VerifyingKey`].
pub fn parse_verifying_key(raw: &str) -> Result<VerifyingKey> {
    let trimmed = raw.trim();
    if trimmed.starts_with("did:key:") {
        let bytes =
            decode_did_key(trimmed).map_err(|e| anyhow!("invalid did:key public key: {e}"))?;
        return VerifyingKey::from_bytes(&bytes)
            .map_err(|e| anyhow!("invalid ed25519 verifying key: {e}"));
    }
    let b64 = trimmed
        .strip_prefix("ed25519:")
        .ok_or_else(|| anyhow!("public key must start with 'ed25519:' or 'did:key:'"))?
        .trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD
        .decode(b64)
        .context("invalid base64url in ed25519 public key")?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow!("ed25519 public key must be 32 bytes"))?;
    VerifyingKey::from_bytes(&arr).map_err(|e| anyhow!("invalid ed25519 verifying key: {e}"))
}

/// Parse an `"ed25519:<base64url-64-bytes>"` (or raw base64url) Ed25519 signature.
pub fn parse_ed25519_signature(raw: &str) -> Result<Signature> {
    let trimmed = raw.trim();
    let b64 = trimmed
        .strip_prefix("ed25519:")
        .unwrap_or(trimmed)
        .trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD
        .decode(b64)
        .context("invalid base64url in ed25519 signature")?;
    let arr: [u8; 64] = bytes
        .try_into()
        .map_err(|_| anyhow!("ed25519 signature must be 64 bytes"))?;
    Ok(Signature::from_bytes(&arr))
}

/// Canonical domain-separated signing payload for a [`DirectoryEntry`].
pub fn canonical_entry_signing_message(entry: &DirectoryEntry) -> String {
    let tags = entry.tags.join(",");
    let (m_ticket, m_shape, m_seed, m_radius, m_owner) = match &entry.manifold {
        Some(m) => (
            m.ticket.as_str(),
            m.shape.as_str(),
            m.seed.as_str(),
            format!("{:.3}", m.radius),
            m.owner_key.as_str(),
        ),
        None => ("", "", "", String::new(), ""),
    };
    let grid_login = entry
        .grid
        .as_ref()
        .map(|g| g.login_uri.as_str())
        .unwrap_or("");
    let pkg_path = entry
        .package
        .as_ref()
        .map(|p| p.path.as_str())
        .unwrap_or("");
    format!(
        "{ENTRY_SIGNING_DOMAIN}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        entry.entry_id,
        entry.entry_kind.wire_name(),
        entry.title,
        entry.description,
        entry.maturity.as_str(),
        tags,
        entry.map_tile_url,
        m_ticket,
        m_shape,
        m_seed,
        m_radius,
        m_owner,
        grid_login,
        pkg_path,
        entry.verification.author_key,
        entry.version
    )
}

/// Canonical domain-separated signing payload for a [`DirectoryFeed`].
pub fn canonical_feed_signing_message(feed: &DirectoryFeed) -> String {
    let entries_digest: Vec<String> = feed
        .entries
        .iter()
        .map(|e| {
            format!(
                "{}:{}:{}",
                e.entry_id,
                e.verification.author_key,
                e.verification.signature.as_deref().unwrap_or("")
            )
        })
        .collect();
    format!(
        "{FEED_SIGNING_DOMAIN}\n{}\n{}\n{}\n{}\n{}\n{}",
        feed.schema_version,
        feed.feed_id,
        feed.feed_name,
        feed.curator_key,
        feed.updated_at,
        entries_digest.join("|")
    )
}

/// Sign a [`DirectoryEntry`] in-place using `author_key`.
pub fn sign_entry(entry: &mut DirectoryEntry, author_key: &SigningKey) {
    entry.verification.author_key = format_verifying_key(&author_key.verifying_key());
    entry.verification.signed = true;
    let msg = canonical_entry_signing_message(entry);
    let sig = author_key.sign(msg.as_bytes());
    entry.verification.signature = Some(format_ed25519_signature(&sig));
}

/// Sign a [`DirectoryFeed`] in-place using `curator_key`.
pub fn sign_feed(feed: &mut DirectoryFeed, curator_key: &SigningKey) {
    feed.curator_key = format_verifying_key(&curator_key.verifying_key());
    let msg = canonical_feed_signing_message(feed);
    let sig = curator_key.sign(msg.as_bytes());
    feed.feed_signature = Some(format_ed25519_signature(&sig));
}

/// Verify an individual entry's Ed25519 signature.
pub fn verify_entry_signature(entry: &DirectoryEntry) -> VerificationState {
    let sig_str = entry
        .verification
        .signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if !entry.verification.signed && sig_str.is_none() {
        return VerificationState::Unsigned;
    }

    let Some(sig_raw) = sig_str else {
        // Claims `signed: true` but omits signature -> invalid.
        return VerificationState::InvalidSignature;
    };

    let Ok(vk) = parse_verifying_key(&entry.verification.author_key) else {
        return VerificationState::InvalidSignature;
    };
    let Ok(sig) = parse_ed25519_signature(sig_raw) else {
        return VerificationState::InvalidSignature;
    };
    let msg = canonical_entry_signing_message(entry);
    if vk.verify(msg.as_bytes(), &sig).is_ok() {
        VerificationState::Verified
    } else {
        VerificationState::InvalidSignature
    }
}

/// Verify a feed's Ed25519 signature against `feed.curator_key`.
pub fn verify_feed_signature(feed: &DirectoryFeed) -> VerificationState {
    let sig_str = feed
        .feed_signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(sig_raw) = sig_str else {
        return VerificationState::Unsigned;
    };
    let Ok(vk) = parse_verifying_key(&feed.curator_key) else {
        return VerificationState::InvalidSignature;
    };
    let Ok(sig) = parse_ed25519_signature(sig_raw) else {
        return VerificationState::InvalidSignature;
    };
    let msg = canonical_feed_signing_message(feed);
    if vk.verify(msg.as_bytes(), &sig).is_ok() {
        VerificationState::Verified
    } else {
        VerificationState::InvalidSignature
    }
}

/// Classify an entry's effective verification status in the context of its containing feed:
/// - `InvalidSignature`: if either the feed signature or the entry signature is present and invalid.
/// - `Verified`: if both the feed signature and entry signature verify cleanly.
/// - `Unsigned`: if neither fails verification, but either the feed or the entry is unsigned.
pub fn classify_entry_verification(
    feed: &DirectoryFeed,
    entry: &DirectoryEntry,
) -> VerificationState {
    let feed_state = verify_feed_signature(feed);
    let entry_state = verify_entry_signature(entry);
    match (feed_state, entry_state) {
        (VerificationState::InvalidSignature, _) | (_, VerificationState::InvalidSignature) => {
            VerificationState::InvalidSignature
        }
        (VerificationState::Verified, VerificationState::Verified) => VerificationState::Verified,
        _ => VerificationState::Unsigned,
    }
}

fn is_key_blocked(safety: &PeerSafetyStore, key_str: &str) -> bool {
    let trimmed = key_str.trim();
    if trimmed.is_empty() {
        return false;
    }
    if safety.is_blocked_key_str(trimmed) {
        return true;
    }
    if trimmed.starts_with("did:key:") {
        if let Ok(bytes) = decode_did_key(trimmed) {
            if let Ok(ep) = EndpointId::from_bytes(&bytes) {
                return safety.is_blocked(ep);
            }
        }
    }
    false
}

/// Returns `true` if the feed curator, entry author, or manifold owner is blocked in `PeerSafetyStore`.
pub fn is_entry_blocked(
    safety: &PeerSafetyStore,
    feed: &DirectoryFeed,
    entry: &DirectoryEntry,
) -> bool {
    if is_key_blocked(safety, &feed.curator_key) {
        return true;
    }
    if is_key_blocked(safety, &entry.verification.author_key) {
        return true;
    }
    if let Some(ref m) = entry.manifold {
        if is_key_blocked(safety, &m.owner_key) {
            return true;
        }
    }
    false
}

/// Response returned by [`fetch_http_bytes`].
#[derive(Debug, Clone)]
pub struct HttpFetchResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Error variants for bounded HTTP(S) fetching.
#[derive(Debug, thiserror::Error)]
pub enum HttpFetchError {
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("unsupported URL scheme '{0}' (only http and https are allowed)")]
    UnsupportedScheme(String),
    #[error("request timed out after {0:?}")]
    Timeout(Duration),
    #[error("response exceeded maximum allowed size of {0} bytes")]
    ResponseTooLarge(usize),
    #[error("upstream returned HTTP {0}")]
    HttpStatus(u16),
    #[error("network error: {0}")]
    Network(String),
}

/// Validate that a URL uses only `http` or `https` and has a host.
pub fn validate_http_url(raw_url: &str) -> std::result::Result<Url, HttpFetchError> {
    let url = Url::parse(raw_url.trim()).map_err(|e| HttpFetchError::InvalidUrl(format!("{e}")))?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(HttpFetchError::UnsupportedScheme(other.to_string())),
    }
    if url.host_str().is_none() {
        return Err(HttpFetchError::InvalidUrl("URL missing host".into()));
    }
    Ok(url)
}

/// Fetch a URL over HTTP/1.1 or HTTPS with strict `http`/`https` scheme enforcement,
/// response byte cap (`max_bytes`), and overall `timeout`.
pub async fn fetch_http_bytes(
    raw_url: &str,
    max_bytes: usize,
    timeout: Duration,
) -> std::result::Result<HttpFetchResponse, HttpFetchError> {
    let url = validate_http_url(raw_url)?;
    let use_tls = url.scheme() == "https";
    let host = url
        .host_str()
        .ok_or_else(|| HttpFetchError::InvalidUrl("URL missing host".into()))?
        .to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| HttpFetchError::InvalidUrl("URL missing port".into()))?;
    let host_header = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };
    let path_and_query = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };

    tokio::time::timeout(timeout, async move {
        let lookup_target = format!("{host}:{port}");
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host(&lookup_target)
            .await
            .map_err(|e| HttpFetchError::Network(format!("DNS lookup failed: {e}")))?
            .collect();
        if addrs.is_empty() {
            return Err(HttpFetchError::Network(format!(
                "could not resolve host '{lookup_target}'"
            )));
        }

        let tcp = TcpStream::connect(addrs.as_slice())
            .await
            .map_err(|e| HttpFetchError::Network(format!("connection failed: {e}")))?;

        if use_tls {
            let mut root_store = RootCertStore::empty();
            root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let tls_config =
                ClientConfig::builder_with_provider(iroh_relay::tls::default_provider())
                    .with_safe_default_protocol_versions()
                    .map_err(|e| HttpFetchError::Network(format!("TLS config error: {e}")))?
                    .with_root_certificates(root_store)
                    .with_no_client_auth();
            let connector = TlsConnector::from(Arc::new(tls_config));
            let clean_host = host.trim_start_matches('[').trim_end_matches(']');
            let server_name = ServerName::try_from(clean_host.to_string()).map_err(|_| {
                HttpFetchError::InvalidUrl(format!("invalid TLS host '{clean_host}'"))
            })?;
            let tls_stream = connector
                .connect(server_name, tcp)
                .await
                .map_err(|e| HttpFetchError::Network(format!("TLS handshake failed: {e}")))?;
            write_and_read_http_get(tls_stream, &host_header, &path_and_query, max_bytes).await
        } else {
            write_and_read_http_get(tcp, &host_header, &path_and_query, max_bytes).await
        }
    })
    .await
    .map_err(|_| HttpFetchError::Timeout(timeout))?
}

async fn write_and_read_http_get<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    host_header: &str,
    path_and_query: &str,
    max_bytes: usize,
) -> std::result::Result<HttpFetchResponse, HttpFetchError> {
    let req = format!(
        "GET {path_and_query} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: Linkpoint-Worlds/0.1\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| HttpFetchError::Network(format!("write failed: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| HttpFetchError::Network(format!("flush failed: {e}")))?;

    // Allow up to 64 KiB for HTTP response headers on top of max_bytes body cap.
    const MAX_HEADER_BYTES: usize = 64 * 1024;
    let max_wire_bytes = max_bytes.saturating_add(MAX_HEADER_BYTES).saturating_add(1);
    let mut raw = Vec::new();
    stream
        .take(max_wire_bytes as u64)
        .read_to_end(&mut raw)
        .await
        .map_err(|e| HttpFetchError::Network(format!("read failed: {e}")))?;

    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| {
            HttpFetchError::Network("malformed HTTP response (missing header terminator)".into())
        })?;
    let header_bytes = &raw[..header_end];
    let body_raw = &raw[header_end + 4..];

    let header_str = String::from_utf8_lossy(header_bytes);
    let mut lines = header_str.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| HttpFetchError::Network("empty HTTP response".into()))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| HttpFetchError::Network(format!("malformed status line: '{status_line}'")))?
        .parse()
        .map_err(|_| HttpFetchError::Network(format!("invalid status code in '{status_line}'")))?;

    let mut content_type = String::new();
    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;

    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-type") {
                content_type = val.to_string();
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().ok();
            }
        }
    }

    if !(200..300).contains(&status) {
        return Err(HttpFetchError::HttpStatus(status));
    }

    if let Some(cl) = content_length {
        if cl > max_bytes {
            return Err(HttpFetchError::ResponseTooLarge(max_bytes));
        }
    }

    let body = if is_chunked {
        decode_chunked_body(body_raw, max_bytes)?
    } else {
        if body_raw.len() > max_bytes {
            return Err(HttpFetchError::ResponseTooLarge(max_bytes));
        }
        body_raw.to_vec()
    };

    Ok(HttpFetchResponse {
        status,
        content_type,
        body,
    })
}

fn decode_chunked_body(
    input: &[u8],
    max_bytes: usize,
) -> std::result::Result<Vec<u8>, HttpFetchError> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < input.len() {
        let Some(rel_end) = input[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Err(HttpFetchError::Network("malformed chunked encoding".into()));
        };
        let size_line = String::from_utf8_lossy(&input[pos..pos + rel_end]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| HttpFetchError::Network(format!("invalid chunk size '{size_hex}'")))?;
        pos += rel_end + 2;
        if chunk_len == 0 {
            break;
        }
        if out.len().saturating_add(chunk_len) > max_bytes {
            return Err(HttpFetchError::ResponseTooLarge(max_bytes));
        }
        if pos + chunk_len > input.len() {
            return Err(HttpFetchError::Network("truncated chunked body".into()));
        }
        out.extend_from_slice(&input[pos..pos + chunk_len]);
        pos += chunk_len;
        if pos + 2 <= input.len() && &input[pos..pos + 2] == b"\r\n" {
            pos += 2;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn sample_entry() -> DirectoryEntry {
        DirectoryEntry {
            entry_id: "manifold:planet-meadow-01".to_string(),
            entry_kind: EntryKind::ManifoldTicket,
            title: "Meadow Asteroid".to_string(),
            description: "64 m temperate meadow planet.".to_string(),
            owner: "Linkpoint Curators".to_string(),
            license: "CC-BY-4.0".to_string(),
            maturity: MaturityRating::G,
            content_warnings: vec![],
            tags: vec![
                "sphere".to_string(),
                "meadow".to_string(),
                "public".to_string(),
            ],
            map_tile_url: "https://directory.linkpoint.example/tiles/meadow-01.png".to_string(),
            invite_required: false,
            version: 1,
            grid: None,
            package: None,
            manifold: Some(ManifoldRef {
                ticket: "endpoint123".to_string(),
                shape: "sphere".to_string(),
                seed: "42".to_string(),
                radius: 64.0,
                owner_key: String::new(),
            }),
            verification: Verification {
                signed: false,
                author_key: String::new(),
                validation_status: "ok".to_string(),
                signature: None,
            },
            platform_support: PlatformSupport {
                classic_viewer: false,
                manifold_viewer: true,
                text_client: true,
                tier_badge: None,
            },
        }
    }

    #[test]
    fn deserializes_subsystem_spec_feed_json() {
        let raw = r#"{
          "schemaVersion": 1,
          "feedId": "https://directory.linkpoint.example/v1/worlds/index.json",
          "feedName": "Linkpoint Curated Directory",
          "curatorKey": "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
          "updatedAt": "2026-12-14T12:00:00Z",
          "nextPageUrl": null,
          "abuseReportUrl": "https://directory.linkpoint.example/v1/reports",
          "entries": [
            {
              "entryId": "manifold:planet-meadow-01",
              "entryKind": "manifold_ticket",
              "title": "Meadow Asteroid",
              "description": "64 m temperate meadow planet.",
              "tags": ["sphere", "meadow", "public"],
              "maturity": "G",
              "mapTileUrl": "https://directory.linkpoint.example/tiles/meadow-01.png",
              "manifold": {
                "ticket": "endpoint...",
                "shape": "sphere",
                "seed": "42",
                "radius": 64.0,
                "ownerKey": "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
              },
              "verification": {
                "signed": true,
                "authorKey": "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "validationStatus": "ok",
                "signature": "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
              },
              "platformSupport": {
                "classicViewer": false,
                "manifoldViewer": true,
                "textClient": true
              }
            }
          ],
          "feedSignature": "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        }"#;

        let feed: DirectoryFeed = serde_json::from_str(raw).expect("deserialize spec feed");
        assert_eq!(feed.schema_version, 1);
        assert_eq!(feed.feed_name, "Linkpoint Curated Directory");
        assert_eq!(feed.entries.len(), 1);
        assert_eq!(feed.entries[0].entry_id, "manifold:planet-meadow-01");
        assert_eq!(feed.entries[0].entry_kind, EntryKind::ManifoldTicket);
        assert_eq!(feed.entries[0].maturity, MaturityRating::G);
        assert_eq!(feed.entries[0].tags, vec!["sphere", "meadow", "public"]);
        assert_eq!(feed.entries[0].manifold.as_ref().unwrap().seed, "42");
    }

    #[test]
    fn ed25519_sign_verify_and_tamper_detection() {
        let author_sk = SigningKey::from_bytes(&[7u8; 32]);
        let curator_sk = SigningKey::from_bytes(&[9u8; 32]);

        let mut entry = sample_entry();
        assert_eq!(verify_entry_signature(&entry), VerificationState::Unsigned);

        sign_entry(&mut entry, &author_sk);
        assert_eq!(verify_entry_signature(&entry), VerificationState::Verified);

        let mut feed = DirectoryFeed {
            schema_version: 1,
            feed_id: "https://example.test/v1/worlds/index.json".to_string(),
            feed_name: "Test Feed".to_string(),
            updated_at: "2026-12-26T00:00:00Z".to_string(),
            entries: vec![entry.clone()],
            ..Default::default()
        };
        // Feed unsigned -> entry classified as Unsigned
        assert_eq!(
            classify_entry_verification(&feed, &feed.entries[0]),
            VerificationState::Unsigned
        );

        // Sign feed -> Verified
        sign_feed(&mut feed, &curator_sk);
        assert_eq!(
            classify_entry_verification(&feed, &feed.entries[0]),
            VerificationState::Verified
        );

        // Tamper entry title -> InvalidSignature
        let mut tampered = feed.entries[0].clone();
        tampered.title = "Malicious Imposter World".to_string();
        assert_eq!(
            verify_entry_signature(&tampered),
            VerificationState::InvalidSignature
        );
        assert_eq!(
            classify_entry_verification(&feed, &tampered),
            VerificationState::InvalidSignature
        );
    }

    #[test]
    fn peer_safety_store_blocks_author_and_curator() {
        let author_sk = SigningKey::from_bytes(&[11u8; 32]);
        let curator_sk = SigningKey::from_bytes(&[13u8; 32]);
        let mut entry = sample_entry();
        sign_entry(&mut entry, &author_sk);
        let mut feed = DirectoryFeed {
            feed_name: "Community Feed".to_string(),
            entries: vec![entry],
            ..Default::default()
        };
        sign_feed(&mut feed, &curator_sk);

        let safety = PeerSafetyStore::new();
        assert!(!is_entry_blocked(&safety, &feed, &feed.entries[0]));

        // Block author
        let author_ep = EndpointId::from_bytes(author_sk.verifying_key().as_bytes()).unwrap();
        safety.block_peer(author_ep);
        assert!(is_entry_blocked(&safety, &feed, &feed.entries[0]));
        safety.unblock_peer(author_ep);
        assert!(!is_entry_blocked(&safety, &feed, &feed.entries[0]));

        // Block curator
        let curator_ep = EndpointId::from_bytes(curator_sk.verifying_key().as_bytes()).unwrap();
        safety.block_peer(curator_ep);
        assert!(is_entry_blocked(&safety, &feed, &feed.entries[0]));
    }

    #[test]
    fn query_filters_maturity_tags_kind_and_keyword() {
        let mut g_world = sample_entry();
        g_world.maturity = MaturityRating::G;

        let mut a_world = sample_entry();
        a_world.entry_id = "manifold:adult-club".to_string();
        a_world.title = "Night Club".to_string();
        a_world.maturity = MaturityRating::A;
        a_world.tags = vec!["adult".to_string(), "club".to_string()];

        // Default query only includes G
        let q = DirectoryQuery::default();
        assert!(q.matches_entry(&g_world));
        assert!(!q.matches_entry(&a_world));

        // Explicit A opt-in includes A
        let q_adult = DirectoryQuery {
            maturity: vec![MaturityRating::G, MaturityRating::A],
            ..Default::default()
        };
        assert!(q_adult.matches_entry(&a_world));

        // Tag filter
        let q_tag = DirectoryQuery {
            tag: Some("MEADOW".to_string()),
            ..Default::default()
        };
        assert!(q_tag.matches_entry(&g_world));

        // Kind shorthand
        let q_kind = DirectoryQuery {
            kind: Some("manifold".to_string()),
            ..Default::default()
        };
        assert!(q_kind.matches_entry(&g_world));
        let q_classic = DirectoryQuery {
            kind: Some("classic".to_string()),
            ..Default::default()
        };
        assert!(!q_classic.matches_entry(&g_world));
    }

    #[tokio::test]
    async fn fetch_http_bytes_enforces_scheme_size_and_timeout() {
        // Reject non-http(s) schemes
        let err = fetch_http_bytes("file:///etc/passwd", 1024, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(matches!(err, HttpFetchError::UnsupportedScheme(_)));

        // Start local TCP server that serves an oversized payload
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let body = vec![b'x'; 2048];
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            }
        });
        let url = format!("http://{addr}/tile.png");
        let err = fetch_http_bytes(&url, 1024, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(err, HttpFetchError::ResponseTooLarge(1024)));
        let _ = server.await;
    }
}
