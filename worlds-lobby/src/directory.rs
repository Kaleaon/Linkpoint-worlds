//! Federated HTTP directory client, bundled starter catalog merger,
//! feed subscription persistence, Ed25519 signature classification,
//! `PeerSafetyStore` filtering, and safe thumbnail proxying for `worlds-lobby`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ed25519_dalek::{Signature, Verifier};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use worlds_core::directory::{
    canonical_entry_signing_message, canonical_feed_signing_message, fetch_http_bytes,
    is_entry_blocked, parse_ed25519_signature, parse_verifying_key, validate_http_url,
    DirectoryEntry, DirectoryFeed, DirectoryQuery, HttpFetchError, MaturityRating,
    VerificationState, DEFAULT_DIRECTORY_HTTP_TIMEOUT, MAX_DIRECTORY_HTTP_BYTES,
};
use worlds_core::safety::PeerSafetyStore;

pub const STARTER_CATALOG_JSON: &str = include_str!("starter_catalog.json");
const FEEDS_FILE_NAME: &str = "directory-feeds.json";

/// A persisted community directory feed subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedSubscription {
    pub url: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// Per-feed fetch status returned in `GET /api/directory` so the UI can show
/// non-blocking warnings when a remote feed is unreachable or returns an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedStatus {
    pub url: String,
    pub name: String,
    pub ok: bool,
    pub entry_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub using_cache: bool,
    pub is_starter: bool,
}

/// Enriched directory entry returned to the Discover UI.
#[derive(Debug, Clone, Serialize)]
pub struct AnnotatedDirectoryEntry {
    #[serde(flatten)]
    pub entry: DirectoryEntry,
    pub verification_state: VerificationState,
    pub verification_label: &'static str,
    pub join_allowed: bool,
    pub requires_unsigned_confirmation: bool,
    pub feed_id: String,
    pub feed_name: String,
    pub is_starter: bool,
}

/// Response payload for `GET /api/directory`.
#[derive(Debug, Clone, Serialize)]
pub struct DirectorySearchResponse {
    pub ok: bool,
    pub entries: Vec<AnnotatedDirectoryEntry>,
    pub total: usize,
    pub page: usize,
    pub limit: usize,
    pub total_pages: usize,
    pub available_tags: Vec<String>,
    pub feed_statuses: Vec<FeedStatus>,
    pub subscribed_feeds: Vec<FeedSubscription>,
}

/// Proxied thumbnail payload returned by [`proxy_map_tile`].
#[derive(Debug, Clone)]
pub struct ProxiedTile {
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// Manages the bundled starter catalog, persisted community feed subscriptions,
/// and an in-memory fallback cache of recently fetched remote feeds.
pub struct DirectoryManager {
    feeds_path: PathBuf,
    starter_feed: DirectoryFeed,
    subscriptions: Vec<FeedSubscription>,
    cached_feeds: HashMap<String, DirectoryFeed>,
}

impl DirectoryManager {
    pub fn load_or_default(state_dir: &Path) -> Self {
        let feeds_path = state_dir.join(FEEDS_FILE_NAME);
        let starter_feed: DirectoryFeed = serde_json::from_str(STARTER_CATALOG_JSON)
            .unwrap_or_else(|e| {
                eprintln!("Warning: failed to parse bundled starter_catalog.json: {e}");
                DirectoryFeed::default()
            });
        let subscriptions = load_subscriptions(&feeds_path);
        Self {
            feeds_path,
            starter_feed,
            subscriptions,
            cached_feeds: HashMap::new(),
        }
    }

    pub fn subscriptions(&self) -> &[FeedSubscription] {
        &self.subscriptions
    }

    pub fn snapshot_for_fetch(
        &self,
    ) -> (
        DirectoryFeed,
        Vec<FeedSubscription>,
        HashMap<String, DirectoryFeed>,
    ) {
        (
            self.starter_feed.clone(),
            self.subscriptions.clone(),
            self.cached_feeds.clone(),
        )
    }

    pub fn update_cache(&mut self, fresh_feeds: HashMap<String, DirectoryFeed>) {
        for (url, feed) in fresh_feeds {
            self.cached_feeds.insert(url, feed);
        }
    }

    pub fn add_feed(
        &mut self,
        raw_url: &str,
        name: Option<&str>,
    ) -> Result<FeedSubscription, String> {
        let parsed = validate_http_url(raw_url).map_err(|e| e.to_string())?;
        let normalized = parsed.to_string();
        let display_name = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                parsed
                    .host_str()
                    .map(|h| format!("Community Feed ({h})"))
                    .unwrap_or_else(|| "Community Feed".to_string())
            });

        if let Some(existing) = self.subscriptions.iter_mut().find(|s| s.url == normalized) {
            existing.enabled = true;
            if !display_name.is_empty() {
                existing.name = display_name;
            }
            let updated = existing.clone();
            self.save_subscriptions()?;
            return Ok(updated);
        }

        let sub = FeedSubscription {
            url: normalized,
            name: display_name,
            enabled: true,
        };
        self.subscriptions.push(sub.clone());
        self.save_subscriptions()?;
        Ok(sub)
    }

    pub fn remove_feed(&mut self, raw_url: &str) -> Result<bool, String> {
        let target = raw_url.trim();
        let before = self.subscriptions.len();
        self.subscriptions.retain(|s| {
            s.url != target && s.url.trim_end_matches('/') != target.trim_end_matches('/')
        });
        self.cached_feeds.remove(target);
        let removed = self.subscriptions.len() < before;
        if removed {
            self.save_subscriptions()?;
        }
        Ok(removed)
    }

    fn save_subscriptions(&self) -> Result<(), String> {
        if let Some(parent) = self.feeds_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create directory feed config dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(&self.subscriptions)
            .map_err(|e| format!("failed to serialize directory feeds: {e}"))?;
        fs::write(&self.feeds_path, body)
            .map_err(|e| format!("failed to save directory feeds: {e}"))?;
        Ok(())
    }
}

fn load_subscriptions(path: &Path) -> Vec<FeedSubscription> {
    if !path.is_file() {
        return Vec::new();
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<FeedSubscription>>(&raw).unwrap_or_default()
}

/// Verify feed and entry Ed25519 signatures using `ed25519-dalek` and classify as
/// `Verified`, `Unsigned`, or `Invalid Signature`.
pub fn verify_feed_and_entry_ed25519(
    feed: &DirectoryFeed,
    entry: &DirectoryEntry,
) -> VerificationState {
    let feed_state = verify_feed_ed25519(feed);
    let entry_state = verify_entry_ed25519(entry);
    match (feed_state, entry_state) {
        (VerificationState::InvalidSignature, _) | (_, VerificationState::InvalidSignature) => {
            VerificationState::InvalidSignature
        }
        (VerificationState::Verified, VerificationState::Verified) => VerificationState::Verified,
        _ => VerificationState::Unsigned,
    }
}

fn verify_feed_ed25519(feed: &DirectoryFeed) -> VerificationState {
    let Some(sig_raw) = feed
        .feed_signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return VerificationState::Unsigned;
    };
    let Ok(vk) = parse_verifying_key(&feed.curator_key) else {
        return VerificationState::InvalidSignature;
    };
    let Ok(sig): Result<Signature, _> = parse_ed25519_signature(sig_raw) else {
        return VerificationState::InvalidSignature;
    };
    let msg = canonical_feed_signing_message(feed);
    if vk.verify(msg.as_bytes(), &sig).is_ok() {
        VerificationState::Verified
    } else {
        VerificationState::InvalidSignature
    }
}

fn verify_entry_ed25519(entry: &DirectoryEntry) -> VerificationState {
    let sig_opt = entry
        .verification
        .signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if !entry.verification.signed && sig_opt.is_none() {
        return VerificationState::Unsigned;
    }
    let Some(sig_raw) = sig_opt else {
        return VerificationState::InvalidSignature;
    };
    let Ok(vk) = parse_verifying_key(&entry.verification.author_key) else {
        return VerificationState::InvalidSignature;
    };
    let Ok(sig): Result<Signature, _> = parse_ed25519_signature(sig_raw) else {
        return VerificationState::InvalidSignature;
    };
    let msg = canonical_entry_signing_message(entry);
    if vk.verify(msg.as_bytes(), &sig).is_ok() {
        VerificationState::Verified
    } else {
        VerificationState::InvalidSignature
    }
}

/// Build the remote feed request URL with `q`, `kind`, `maturity`, `tag`, `page`, and `limit`
/// query parameters for dynamic servers (`docs/SUBSYSTEM-SPECS.md:L340`).
pub fn build_feed_request_url(base_url: &str, query: &DirectoryQuery) -> Result<String, String> {
    let mut url = validate_http_url(base_url).map_err(|e| e.to_string())?;
    {
        let mut pairs = url.query_pairs_mut();
        if let Some(ref q) = query.q {
            pairs.append_pair("q", q);
        }
        if let Some(ref kind) = query.kind {
            pairs.append_pair("kind", kind);
        }
        if !query.maturity.is_empty() {
            let mat: Vec<&str> = query.maturity.iter().map(|m| m.as_str()).collect();
            pairs.append_pair("maturity", &mat.join(","));
        }
        if let Some(ref tag) = query.tag {
            pairs.append_pair("tag", tag);
        }
        pairs.append_pair("page", &query.page.to_string());
        pairs.append_pair("limit", &query.limit.to_string());
    }
    Ok(url.to_string())
}

/// Fetch all configured remote feeds asynchronously, merge with the bundled starter catalog,
/// verify Ed25519 signatures, filter blocked authors/curators via `PeerSafetyStore`,
/// and apply search/tag/kind/maturity/pagination filters.
pub async fn fetch_and_merge_directory(
    starter_feed: DirectoryFeed,
    subscriptions: Vec<FeedSubscription>,
    cached_feeds: HashMap<String, DirectoryFeed>,
    safety: &PeerSafetyStore,
    query: DirectoryQuery,
    timeout: Duration,
) -> (DirectorySearchResponse, HashMap<String, DirectoryFeed>) {
    let query = query.normalized();
    let mut feed_statuses = Vec::new();
    let mut fresh_cache = HashMap::new();
    let mut all_feeds: Vec<(DirectoryFeed, bool)> = Vec::new();

    // Always include the bundled starter catalog first so offline browsing works seamlessly.
    feed_statuses.push(FeedStatus {
        url: starter_feed.feed_id.clone(),
        name: if starter_feed.feed_name.is_empty() {
            "Bundled Starter Catalog".to_string()
        } else {
            starter_feed.feed_name.clone()
        },
        ok: true,
        entry_count: starter_feed.entries.len(),
        error: None,
        using_cache: false,
        is_starter: true,
    });
    all_feeds.push((starter_feed, true));

    // Fetch each enabled subscribed community feed over HTTP(S).
    for sub in subscriptions.iter().filter(|s| s.enabled) {
        let req_url = match build_feed_request_url(&sub.url, &query) {
            Ok(u) => u,
            Err(e) => {
                feed_statuses.push(FeedStatus {
                    url: sub.url.clone(),
                    name: sub.name.clone(),
                    ok: false,
                    entry_count: 0,
                    error: Some(e),
                    using_cache: false,
                    is_starter: false,
                });
                continue;
            }
        };

        match fetch_remote_feed(&req_url, timeout).await {
            Ok(feed) => {
                let display_name = if !feed.feed_name.is_empty() {
                    feed.feed_name.clone()
                } else {
                    sub.name.clone()
                };
                feed_statuses.push(FeedStatus {
                    url: sub.url.clone(),
                    name: display_name,
                    ok: true,
                    entry_count: feed.entries.len(),
                    error: None,
                    using_cache: false,
                    is_starter: false,
                });
                fresh_cache.insert(sub.url.clone(), feed.clone());
                all_feeds.push((feed, false));
            }
            Err(err_msg) => {
                if let Some(cached) = cached_feeds.get(&sub.url) {
                    let display_name = if !cached.feed_name.is_empty() {
                        cached.feed_name.clone()
                    } else {
                        sub.name.clone()
                    };
                    feed_statuses.push(FeedStatus {
                        url: sub.url.clone(),
                        name: display_name,
                        ok: false,
                        entry_count: cached.entries.len(),
                        error: Some(format!("{err_msg} (showing cached entries)")),
                        using_cache: true,
                        is_starter: false,
                    });
                    all_feeds.push((cached.clone(), false));
                } else {
                    feed_statuses.push(FeedStatus {
                        url: sub.url.clone(),
                        name: sub.name.clone(),
                        ok: false,
                        entry_count: 0,
                        error: Some(err_msg),
                        using_cache: false,
                        is_starter: false,
                    });
                }
            }
        }
    }

    // Collect, verify, safety-filter, deduplicate, and gather available tags.
    let mut seen_ids = HashSet::new();
    let mut available_tags = BTreeSet::new();
    let mut matched = Vec::new();

    for (feed, is_starter) in &all_feeds {
        let feed_name = if feed.feed_name.is_empty() {
            if *is_starter {
                "Bundled Starter Catalog".to_string()
            } else {
                feed.feed_id.clone()
            }
        } else {
            feed.feed_name.clone()
        };

        for entry in &feed.entries {
            if is_entry_blocked(safety, feed, entry) {
                continue;
            }
            // Deduplicate by (feed_id, entry_id) so a starter entry isn't dropped by a different feed
            // while duplicate IDs within the same feed are collapsed.
            let dedup_key = format!("{}::{}", feed.feed_id, entry.entry_id);
            if !seen_ids.insert(dedup_key) {
                continue;
            }

            // Collect tags from maturity-eligible entries so tag pills stay relevant and don't leak Adult tags.
            if query.maturity.contains(&entry.maturity) {
                for tag in &entry.tags {
                    let trimmed = tag.trim();
                    if !trimmed.is_empty() {
                        available_tags.insert(trimmed.to_ascii_lowercase());
                    }
                }
            }

            if !query.matches_entry(entry) {
                continue;
            }

            let verification_state = verify_feed_and_entry_ed25519(feed, entry);
            let join_allowed = verification_state != VerificationState::InvalidSignature;
            let requires_unsigned_confirmation = verification_state == VerificationState::Unsigned;

            matched.push(AnnotatedDirectoryEntry {
                entry: entry.clone(),
                verification_state,
                verification_label: verification_state.label(),
                join_allowed,
                requires_unsigned_confirmation,
                feed_id: feed.feed_id.clone(),
                feed_name: feed_name.clone(),
                is_starter: *is_starter,
            });
        }
    }

    let total = matched.len();
    let total_pages = if total == 0 {
        1
    } else {
        total.div_ceil(query.limit)
    };
    let start = (query.page.saturating_sub(1)).saturating_mul(query.limit);
    let paged = if start >= total {
        Vec::new()
    } else {
        let end = (start + query.limit).min(total);
        matched[start..end].to_vec()
    };

    let response = DirectorySearchResponse {
        ok: true,
        entries: paged,
        total,
        page: query.page,
        limit: query.limit,
        total_pages,
        available_tags: available_tags.into_iter().collect(),
        feed_statuses,
        subscribed_feeds: subscriptions,
    };

    (response, fresh_cache)
}

async fn fetch_remote_feed(url: &str, timeout: Duration) -> Result<DirectoryFeed, String> {
    let resp = fetch_http_bytes(url, MAX_DIRECTORY_HTTP_BYTES, timeout)
        .await
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8(resp.body)
        .map_err(|_| "directory feed response was not valid UTF-8".to_string())?;
    serde_json::from_str::<DirectoryFeed>(&text)
        .map_err(|e| format!("invalid directory feed JSON: {e}"))
}

/// Safely proxy a remote world map tile / thumbnail over HTTP(S):
/// - Strictly allows only `http` and `https` schemes.
/// - Enforces 2 MiB maximum response size (`MAX_DIRECTORY_HTTP_BYTES`).
/// - Enforces 5-second timeout (`DEFAULT_DIRECTORY_HTTP_TIMEOUT`).
/// - Validates that the upstream `Content-Type` is an image type.
pub async fn proxy_map_tile(
    raw_url: &str,
    max_bytes: usize,
    timeout: Duration,
) -> Result<ProxiedTile, (u16, String)> {
    let resp = fetch_http_bytes(raw_url, max_bytes, timeout)
        .await
        .map_err(|e| match e {
            HttpFetchError::InvalidUrl(m) | HttpFetchError::UnsupportedScheme(m) => (400, m),
            HttpFetchError::Timeout(_) => (504, e.to_string()),
            HttpFetchError::ResponseTooLarge(_) => (413, e.to_string()),
            HttpFetchError::HttpStatus(code) => {
                (502, format!("upstream tile returned HTTP {code}"))
            }
            HttpFetchError::Network(m) => (502, m),
        })?;

    let mime = resp
        .content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let allowed = matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/jpg" | "image/webp" | "image/gif" | "image/svg+xml"
    );
    if !allowed {
        return Err((
            415,
            format!(
                "refusing non-image thumbnail content-type '{}'",
                if mime.is_empty() { "unknown" } else { &mime }
            ),
        ));
    }

    Ok(ProxiedTile {
        content_type: mime,
        bytes: resp.body,
    })
}

/// Parse URL query parameters (`?q=...&kind=...&maturity=G,M&tag=...&page=1&limit=24`)
/// into a [`DirectoryQuery`].
pub fn parse_directory_query(params: &[(String, String)]) -> DirectoryQuery {
    let mut query = DirectoryQuery::default();
    let mut maturities = Vec::new();

    for (k, v) in params {
        match k.as_str() {
            "q" => {
                if !v.trim().is_empty() {
                    query.q = Some(v.clone());
                }
            }
            "kind" => {
                if !v.trim().is_empty() {
                    query.kind = Some(v.clone());
                }
            }
            "tag" => {
                if !v.trim().is_empty() {
                    query.tag = Some(v.clone());
                }
            }
            "maturity" => {
                for part in v.split(',') {
                    if let Some(m) = MaturityRating::parse_loose(part) {
                        if !maturities.contains(&m) {
                            maturities.push(m);
                        }
                    }
                }
            }
            "page" => {
                if let Ok(p) = v.trim().parse::<usize>() {
                    query.page = p;
                }
            }
            "limit" => {
                if let Ok(l) = v.trim().parse::<usize>() {
                    query.limit = l;
                }
            }
            _ => {}
        }
    }

    if !maturities.is_empty() {
        query.maturity = maturities;
    }
    query.normalized()
}

/// Parse raw query string (`a=1&b=hello%20world`) with percent-decoding.
pub fn parse_query_string(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(pair), String::new()),
        };
        if !k.is_empty() {
            out.push((k, v));
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn feeds_list_json(subs: &[FeedSubscription]) -> Value {
    json!({
        "ok": true,
        "feeds": subs,
    })
}

pub fn default_directory_timeout() -> Duration {
    DEFAULT_DIRECTORY_HTTP_TIMEOUT
}

pub fn default_tile_max_bytes() -> usize {
    MAX_DIRECTORY_HTTP_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use worlds_core::directory::{
        sign_entry, sign_feed, EntryKind, ManifoldRef, PlatformSupport, Verification,
    };

    #[test]
    fn starter_catalog_parses_and_verifies_all_signatures() {
        let feed: DirectoryFeed =
            serde_json::from_str(STARTER_CATALOG_JSON).expect("parse starter_catalog.json");
        assert_eq!(feed.schema_version, 1);
        assert!(
            !feed.entries.is_empty(),
            "starter catalog must contain public worlds"
        );
        for entry in &feed.entries {
            let state = verify_feed_and_entry_ed25519(&feed, entry);
            assert_eq!(
                state,
                VerificationState::Verified,
                "starter catalog entry '{}' must have a valid Ed25519 signature",
                entry.entry_id
            );
        }
    }

    #[test]
    fn parse_query_string_decodes_percent_and_maturity() {
        let params = parse_query_string("q=meadow+planet&tag=sphere&maturity=G,M&page=2&limit=10");
        let q = parse_directory_query(&params);
        assert_eq!(q.q.as_deref(), Some("meadow planet"));
        assert_eq!(q.tag.as_deref(), Some("sphere"));
        assert_eq!(q.maturity, vec![MaturityRating::G, MaturityRating::M]);
        assert_eq!(q.page, 2);
        assert_eq!(q.limit, 10);
    }

    #[tokio::test]
    async fn remote_feed_merges_verifies_blocks_and_handles_offline_gracefully() {
        let author_ok = SigningKey::from_bytes(&[31u8; 32]);
        let author_blocked = SigningKey::from_bytes(&[32u8; 32]);
        let curator = SigningKey::from_bytes(&[33u8; 32]);

        let secret = iroh::SecretKey::from_bytes(&[41u8; 32]);
        let ticket =
            iroh_tickets::endpoint::EndpointTicket::new(iroh::EndpointAddr::new(secret.public()))
                .to_string();

        let mut verified_entry = DirectoryEntry {
            entry_id: "remote:verified-world".into(),
            entry_kind: EntryKind::ManifoldTicket,
            title: "Community Verified Sphere".into(),
            description: "Hosted by community.".into(),
            owner: "Alice".into(),
            license: "CC-BY-4.0".into(),
            maturity: MaturityRating::G,
            content_warnings: vec![],
            tags: vec!["community".into(), "sphere".into()],
            map_tile_url: String::new(),
            invite_required: false,
            version: 1,
            grid: None,
            package: None,
            manifold: Some(ManifoldRef {
                ticket: ticket.clone(),
                shape: "sphere".into(),
                seed: "99".into(),
                radius: 48.0,
                owner_key: String::new(),
            }),
            verification: Verification::default(),
            platform_support: PlatformSupport {
                classic_viewer: false,
                manifold_viewer: true,
                text_client: true,
                tier_badge: None,
            },
        };
        sign_entry(&mut verified_entry, &author_ok);

        let unsigned_entry = DirectoryEntry {
            entry_id: "remote:unsigned-world".into(),
            entry_kind: EntryKind::ManifoldTicket,
            title: "Community Unsigned Sphere".into(),
            description: "No signature attached.".into(),
            owner: "Bob".into(),
            license: "CC0".into(),
            maturity: MaturityRating::G,
            content_warnings: vec![],
            tags: vec!["community".into()],
            map_tile_url: String::new(),
            invite_required: false,
            version: 1,
            grid: None,
            package: None,
            manifold: Some(ManifoldRef {
                ticket: ticket.clone(),
                shape: "sphere".into(),
                seed: "100".into(),
                radius: 48.0,
                owner_key: String::new(),
            }),
            verification: Verification::default(),
            platform_support: PlatformSupport {
                classic_viewer: false,
                manifold_viewer: true,
                text_client: true,
                tier_badge: None,
            },
        };

        let mut tampered_entry = verified_entry.clone();
        tampered_entry.entry_id = "remote:tampered-world".into();
        tampered_entry.title = "Tampered Title After Signing".into();

        let mut blocked_entry = verified_entry.clone();
        blocked_entry.entry_id = "remote:blocked-author".into();
        blocked_entry.title = "Blocked Author World".into();
        sign_entry(&mut blocked_entry, &author_blocked);

        let mut remote_feed = DirectoryFeed {
            schema_version: 1,
            feed_id: "http://127.0.0.1/v1/worlds/index.json".into(),
            feed_name: "Test Community Directory".into(),
            updated_at: "2026-12-26T00:00:00Z".into(),
            entries: vec![
                verified_entry,
                unsigned_entry,
                tampered_entry,
                blocked_entry,
            ],
            ..Default::default()
        };
        sign_feed(&mut remote_feed, &curator);
        let feed_body = serde_json::to_string(&remote_feed).unwrap();

        // Serve the mock remote feed over local TCP.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    feed_body.len(),
                    feed_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let safety = PeerSafetyStore::new();
        let blocked_ep =
            iroh::EndpointId::from_bytes(author_blocked.verifying_key().as_bytes()).unwrap();
        safety.block_peer(blocked_ep);

        let starter: DirectoryFeed = serde_json::from_str(STARTER_CATALOG_JSON).unwrap();
        let subs = vec![
            FeedSubscription {
                url: format!("http://{addr}/v1/worlds/index.json"),
                name: "Test Community".into(),
                enabled: true,
            },
            FeedSubscription {
                // Unreachable port to verify non-blocking error notice + starter catalog resilience
                url: "http://127.0.0.1:1/v1/worlds/index.json".into(),
                name: "Offline Feed".into(),
                enabled: true,
            },
        ];

        let (resp, _cache) = fetch_and_merge_directory(
            starter,
            subs,
            HashMap::new(),
            &safety,
            DirectoryQuery::default(),
            Duration::from_secs(2),
        )
        .await;

        let _ = server.await;

        assert!(resp.ok);
        // Blocked author must not appear
        assert!(!resp
            .entries
            .iter()
            .any(|e| e.entry.entry_id == "remote:blocked-author"));
        // Verified entry is Verified and join_allowed
        let v = resp
            .entries
            .iter()
            .find(|e| e.entry.entry_id == "remote:verified-world")
            .expect("verified entry present");
        assert_eq!(v.verification_state, VerificationState::Verified);
        assert!(v.join_allowed);
        assert!(!v.requires_unsigned_confirmation);

        // Unsigned entry requires confirmation
        let u = resp
            .entries
            .iter()
            .find(|e| e.entry.entry_id == "remote:unsigned-world")
            .expect("unsigned entry present");
        assert_eq!(u.verification_state, VerificationState::Unsigned);
        assert!(u.join_allowed);
        assert!(u.requires_unsigned_confirmation);

        // Tampered entry is InvalidSignature and blocks join
        let t = resp
            .entries
            .iter()
            .find(|e| e.entry.entry_id == "remote:tampered-world")
            .expect("tampered entry present");
        assert_eq!(t.verification_state, VerificationState::InvalidSignature);
        assert!(!t.join_allowed);

        // Offline feed recorded non-blocking warning while starter catalog still present
        assert!(resp
            .feed_statuses
            .iter()
            .any(|s| !s.ok && s.error.is_some()));
        assert!(resp.entries.iter().any(|e| e.is_starter));
    }

    #[tokio::test]
    async fn thumbnail_proxy_rejects_bad_scheme_and_non_image_and_allows_png() {
        let err = proxy_map_tile(
            "file:///etc/passwd",
            MAX_DIRECTORY_HTTP_BYTES,
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, 400);

        // Serve a tiny 1x1 PNG over local HTTP
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let png_bytes: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
        ];
        let png_clone = png_bytes.clone();
        let server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = sock.read(&mut buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    png_clone.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&png_clone).await;
            }
        });
        let tile = proxy_map_tile(
            &format!("http://{addr}/tile.png"),
            MAX_DIRECTORY_HTTP_BYTES,
            Duration::from_secs(2),
        )
        .await
        .expect("proxy valid png");
        assert_eq!(tile.content_type, "image/png");
        assert_eq!(tile.bytes, png_bytes);
        let _ = server.await;
    }
}
