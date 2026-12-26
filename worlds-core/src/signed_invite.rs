//! Compact URL-safe invite link codec, Ed25519 signature verification,
//! `linkpoint://join` custom URI parser, fragment-only HTTPS fallback URL builder,
//! and backward-compatible raw `EndpointTicket` support.

use crate::world::{
    ManifoldKind, TopicId, WorldConfig, DEFAULT_WORLD_RADIUS_METERS, MAX_WORLD_NAME_LEN,
    MAX_WORLD_RADIUS_METERS, MIN_WORLD_RADIUS_METERS,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signature as Ed25519Signature, Signer, SigningKey, Verifier, VerifyingKey};
use qrcode::render::svg;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

pub const INVITE_PROTOCOL_VERSION: u32 = 1;
pub const MAX_INVITE_PAYLOAD_BYTES: usize = 4096;
pub const CUSTOM_URI_SCHEME: &str = "linkpoint";
pub const CUSTOM_URI_PREFIX: &str = "linkpoint://join";
pub const LEGACY_ANDROID_URI_PREFIX: &str = "linkpoint://world/join?";
pub const DEFAULT_HTTPS_FALLBACK_BASE: &str = "https://linkpoint.world/join";
pub const RAW_TICKET_PREFIX: &str = "lpticket1_";

/// Underlying P2P session mode packaged when hosting a world.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    /// Direct 1-to-1 peer connection.
    Direct,
    /// Multi-peer `iroh-gossip` swarm (8+ players).
    GossipSwarm,
}

impl SessionMode {
    /// Plain-language label for UI display.
    pub fn plain_language_label(self) -> &'static str {
        match self {
            SessionMode::Direct => "Personal World (1-on-1)",
            SessionMode::GossipSwarm => "Group World (8+ Players)",
        }
    }
}

/// Suggested user recovery action shown alongside a plain-language invite error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteRecoveryAction {
    Retry,
    PasteInviteCode,
}

/// Complete signed invite bundle produced by the host flow for the "Invite Friends" panel.
#[derive(Debug, Clone, PartialEq)]
pub struct InviteBundle {
    pub payload: InvitePayload,
    /// Compact URL-safe signed invite code suitable for copy/paste fallback.
    pub invite_code: String,
    /// Native OS deep link (`linkpoint://join#<compact>`).
    pub deep_link: String,
    /// Privacy-preserving HTTPS redirect link with payload strictly in `#<compact>` fragment.
    pub https_fragment_url: String,
    /// Scannable SVG QR code encoding the HTTPS fragment URL.
    pub qr_svg: String,
}

/// Encoded host endpoint ticket (iroh-compatible peer identity + direct addresses).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointTicket {
    pub node_id: [u8; 32],
    pub addrs: Vec<String>,
    pub relay_url: Option<String>,
}

impl EndpointTicket {
    /// Converts a real `iroh` `EndpointTicket` into its decoded peer identity and addresses.
    pub fn from_iroh_ticket(ticket: &iroh_tickets::endpoint::EndpointTicket) -> Self {
        let addr = ticket.endpoint_addr();
        let node_id: [u8; 32] = *addr.id.as_bytes();
        let addrs: Vec<String> = addr.ip_addrs().map(ToString::to_string).collect();
        let relay_url = addr.relay_urls().next().map(ToString::to_string);
        Self {
            node_id,
            addrs,
            relay_url,
        }
    }

    pub fn encode(&self) -> String {
        let mut map = Map::new();
        map.insert("n".into(), json!(hex::encode(self.node_id)));
        map.insert("a".into(), json!(self.addrs));
        if let Some(relay) = &self.relay_url {
            map.insert("r".into(), json!(relay));
        }
        let raw = Value::Object(map).to_string();
        format!(
            "{RAW_TICKET_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(raw.as_bytes())
        )
    }

    pub fn decode(ticket: &str) -> Result<Self, InviteError> {
        let trimmed = ticket.trim();
        if trimmed.len() > MAX_INVITE_PAYLOAD_BYTES {
            return Err(InviteError::PayloadTooLarge {
                max_bytes: MAX_INVITE_PAYLOAD_BYTES,
            });
        }
        if let Some(b64) = trimmed.strip_prefix(RAW_TICKET_PREFIX) {
            let bytes = URL_SAFE_NO_PAD
                .decode(b64.trim_end_matches('='))
                .map_err(|e| InviteError::MalformedTicket(format!("invalid base64url: {e}")))?;
            let text = String::from_utf8(bytes)
                .map_err(|_| InviteError::MalformedTicket("ticket is not valid UTF-8".into()))?;
            let val: Value = serde_json::from_str(&text)
                .map_err(|e| InviteError::MalformedTicket(format!("invalid ticket JSON: {e}")))?;
            let node_hex = val
                .get("n")
                .and_then(Value::as_str)
                .ok_or_else(|| InviteError::MalformedTicket("missing node_id".into()))?;
            let node_bytes = hex::decode(node_hex)
                .map_err(|_| InviteError::MalformedTicket("invalid node_id hex".into()))?;
            let node_id: [u8; 32] = node_bytes
                .try_into()
                .map_err(|_| InviteError::MalformedTicket("node_id must be 32 bytes".into()))?;
            let addrs: Vec<String> = val
                .get("a")
                .and_then(Value::as_array)
                .ok_or_else(|| InviteError::MalformedTicket("missing endpoint addresses".into()))?
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if addrs.is_empty() {
                return Err(InviteError::MalformedTicket(
                    "endpoint ticket contains no reachable addresses".into(),
                ));
            }
            let relay_url = val.get("r").and_then(Value::as_str).map(String::from);
            return Ok(Self {
                node_id,
                addrs,
                relay_url,
            });
        }

        if let Ok(iroh_ticket) = iroh_tickets::endpoint::EndpointTicket::from_str(trimmed) {
            return Ok(Self::from_iroh_ticket(&iroh_ticket));
        }

        Err(InviteError::MalformedTicket("missing ticket prefix".into()))
    }
}

/// Signed invite payload embedded in `linkpoint://join#<payload>` and `https://...#<payload>`.
#[derive(Debug, Clone, PartialEq)]
pub struct InvitePayload {
    pub version: u32,
    pub ticket: String,
    pub topic_id: TopicId,
    pub world_name: String,
    pub manifold: ManifoldKind,
    pub radius: f64,
    pub world_seed: u64,
    pub host_pubkey: [u8; 32],
    pub issued_at: u64,
    pub expires_at: Option<u64>,
    pub signature: [u8; 64],
}

/// Normalized preview for legacy unsigned invite links (`linkpoint://join?t=...`
/// and `linkpoint://world/join?v=1&...`) translated into the canonical join flow.
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyInvite {
    pub world_name: String,
    pub host_name: Option<String>,
    pub manifold: ManifoldKind,
    pub radius: f64,
    pub ticket: String,
    pub topic_id: Option<String>,
    pub world_id: Option<String>,
    pub expires_at: Option<u64>,
    pub legacy_format: &'static str,
}

impl LegacyInvite {
    pub fn to_preview_json(&self) -> Value {
        json!({
            "version": INVITE_PROTOCOL_VERSION,
            "world_name": self.world_name,
            "manifold": self.manifold.as_str(),
            "radius": json_radius(self.radius),
            "verified": false,
            "legacy_format": self.legacy_format,
            "host_name": self.host_name,
            "expires_at": self.expires_at,
        })
    }
}

/// Parsed user input from the "Join by Link" box or OS URI handler.
#[derive(Debug, Clone, PartialEq)]
pub enum JoinInput {
    /// Full signed invite link (`linkpoint://join#...` or `https://...#...`).
    Invite(InvitePayload),
    /// Backward-compatible legacy invite (`linkpoint://join?t=...` or `linkpoint://world/join?...`).
    LegacyInvite(LegacyInvite),
    /// Backward-compatible raw ticket string (`lpticket1_...` or iroh `endpoint...`).
    RawTicket(EndpointTicket),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteError {
    EmptyInput,
    PayloadTooLarge { max_bytes: usize },
    UnsupportedScheme(String),
    MissingPayload,
    MalformedPayload(String),
    MalformedTicket(String),
    UnsupportedVersion { found: u32, supported: u32 },
    InvalidMetadata(String),
    InvalidSignature,
    Expired { expires_at: u64 },
    OfflinePeer,
    MissingGroupChannel,
    QrGenerationFailed,
}

impl InviteError {
    /// Plain-language message suitable for direct display in onboarding UI.
    /// Guaranteed never to contain `EndpointTicket`, `ALPN`, or `TopicId`.
    pub fn plain_language_message(&self) -> &'static str {
        match self {
            InviteError::EmptyInput
            | InviteError::PayloadTooLarge { .. }
            | InviteError::UnsupportedScheme(_)
            | InviteError::MissingPayload
            | InviteError::MalformedPayload(_)
            | InviteError::MalformedTicket(_)
            | InviteError::InvalidMetadata(_) => {
                "This invite link doesn't look right. Ask your friend to send a fresh invite link or paste the invite code below."
            }
            InviteError::InvalidSignature => {
                "This invite link couldn't be verified and may have been altered or corrupted. Ask your friend to send a fresh invite link."
            }
            InviteError::Expired { .. } => {
                "This invite has expired because the host's session ended. Ask your friend for a new invite link."
            }
            InviteError::OfflinePeer => {
                "We couldn't reach your friend's world right now. Make sure they are still online and try again."
            }
            InviteError::UnsupportedVersion { .. } => {
                "This invite was created with a newer version of Linkpoint Worlds. Please update the app and try again."
            }
            InviteError::MissingGroupChannel => {
                "This group world invite is incomplete. Ask the host to copy a fresh invite link."
            }
            InviteError::QrGenerationFailed => {
                "We couldn't create a QR code for this invite. You can still copy and share the invite link."
            }
        }
    }

    /// Suggested primary action for the UI error state.
    pub fn suggested_action(&self) -> InviteRecoveryAction {
        match self {
            InviteError::OfflinePeer => InviteRecoveryAction::Retry,
            InviteError::EmptyInput
            | InviteError::PayloadTooLarge { .. }
            | InviteError::UnsupportedScheme(_)
            | InviteError::MissingPayload
            | InviteError::MalformedPayload(_)
            | InviteError::MalformedTicket(_)
            | InviteError::UnsupportedVersion { .. }
            | InviteError::InvalidMetadata(_)
            | InviteError::InvalidSignature
            | InviteError::Expired { .. }
            | InviteError::MissingGroupChannel
            | InviteError::QrGenerationFailed => InviteRecoveryAction::PasteInviteCode,
        }
    }
}

impl fmt::Display for InviteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InviteError::EmptyInput => write!(f, "Please paste an invite link or invite code."),
            InviteError::PayloadTooLarge { max_bytes } => {
                write!(
                    f,
                    "Invite link exceeds the maximum allowed size ({max_bytes} bytes)."
                )
            }
            InviteError::UnsupportedScheme(s) => {
                write!(f, "Unsupported link scheme '{s}'. Expected a linkpoint:// or https:// invite link.")
            }
            InviteError::MissingPayload => {
                write!(f, "Invite link is missing its payload fragment (#...). Ask the host to copy the full link.")
            }
            InviteError::MalformedPayload(reason) => {
                write!(f, "Malformed invite link: {reason}.")
            }
            InviteError::MalformedTicket(reason) => {
                write!(f, "Malformed invite ticket: {reason}.")
            }
            InviteError::UnsupportedVersion { found, supported } => {
                write!(f, "Incompatible invite protocol version v{found} (this client supports v{supported}).")
            }
            InviteError::InvalidMetadata(reason) => {
                write!(f, "Invalid world metadata in invite link: {reason}.")
            }
            InviteError::InvalidSignature => {
                write!(f, "Invite link signature verification failed. The link may have been tampered with or corrupted.")
            }
            InviteError::Expired { .. } => {
                write!(
                    f,
                    "This invite link has expired. Ask the host for a fresh invite link."
                )
            }
            InviteError::OfflinePeer
            | InviteError::MissingGroupChannel
            | InviteError::QrGenerationFailed => write!(f, "{}", self.plain_language_message()),
        }
    }
}

impl std::error::Error for InviteError {}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl InvitePayload {
    /// Builds and Ed25519-signs a compact invite payload for a hosted world.
    pub fn create_signed(
        world: &WorldConfig,
        ticket: &EndpointTicket,
        host_signing_key: &SigningKey,
        ttl_secs: Option<u64>,
    ) -> Self {
        Self::create_signed_with_ticket(world, ticket.encode(), host_signing_key, ttl_secs)
    }

    /// Builds and Ed25519-signs a compact invite payload wrapping a raw ticket string
    /// (such as a live `iroh` `EndpointTicket` string or `lpticket1_...`).
    pub fn create_signed_with_ticket(
        world: &WorldConfig,
        ticket_str: impl Into<String>,
        host_signing_key: &SigningKey,
        ttl_secs: Option<u64>,
    ) -> Self {
        let issued_at = now_unix_secs();
        let expires_at = ttl_secs.map(|ttl| issued_at.saturating_add(ttl));
        Self::create_signed_with_ticket_and_expiry(
            world,
            ticket_str,
            host_signing_key,
            issued_at,
            expires_at,
        )
    }

    /// Builds and Ed25519-signs a compact invite payload with an explicit
    /// `issued_at` and optional absolute `expires_at` Unix timestamp (seconds).
    pub fn create_signed_with_expiry(
        world: &WorldConfig,
        ticket: &EndpointTicket,
        host_signing_key: &SigningKey,
        issued_at: u64,
        expires_at: Option<u64>,
    ) -> Self {
        Self::create_signed_with_ticket_and_expiry(
            world,
            ticket.encode(),
            host_signing_key,
            issued_at,
            expires_at,
        )
    }

    fn create_signed_with_ticket_and_expiry(
        world: &WorldConfig,
        ticket_str: impl Into<String>,
        host_signing_key: &SigningKey,
        issued_at: u64,
        expires_at: Option<u64>,
    ) -> Self {
        let host_pubkey = host_signing_key.verifying_key().to_bytes();
        let ticket_str = ticket_str.into();
        let signing_bytes = canonical_signing_bytes(
            INVITE_PROTOCOL_VERSION,
            &ticket_str,
            &world.topic_id,
            &world.world_name,
            world.manifold,
            world.radius,
            world.world_seed,
            &host_pubkey,
            issued_at,
            expires_at,
        );
        let signature = host_signing_key.sign(&signing_bytes).to_bytes();
        Self {
            version: INVITE_PROTOCOL_VERSION,
            ticket: ticket_str,
            topic_id: world.topic_id,
            world_name: world.world_name.clone(),
            manifold: world.manifold,
            radius: world.radius,
            world_seed: world.world_seed,
            host_pubkey,
            issued_at,
            expires_at,
            signature,
        }
    }

    /// Encodes the signed invite payload into a compact URL-safe base64url string.
    pub fn encode_compact(&self) -> String {
        let mut map = Map::new();
        map.insert("v".into(), json!(self.version));
        map.insert("t".into(), json!(self.ticket));
        map.insert("tp".into(), json!(URL_SAFE_NO_PAD.encode(self.topic_id)));
        map.insert("n".into(), json!(self.world_name));
        map.insert("m".into(), json!(self.manifold.as_str()));
        map.insert("r".into(), json_radius(self.radius));
        map.insert("sd".into(), json!(self.world_seed.to_string()));
        map.insert("pk".into(), json!(URL_SAFE_NO_PAD.encode(self.host_pubkey)));
        map.insert("iat".into(), json!(self.issued_at));
        map.insert("sig".into(), json!(URL_SAFE_NO_PAD.encode(self.signature)));
        if let Some(exp) = self.expires_at {
            map.insert("exp".into(), json!(exp));
        }
        let json_str = Value::Object(map).to_string();
        URL_SAFE_NO_PAD.encode(json_str.as_bytes())
    }

    /// Formats the native custom URI: `linkpoint://join#<compact-payload>`.
    pub fn to_custom_uri(&self) -> String {
        format!("{CUSTOM_URI_PREFIX}#{}", self.encode_compact())
    }

    /// Formats the static HTTPS fallback URL using the URL fragment (`#`) so
    /// sensitive ticket data is never transmitted to web server logs.
    /// Any query string or existing fragment on `base_url` is stripped first.
    pub fn to_https_url(&self, base_url: &str) -> String {
        let clean_base = base_url
            .split('#')
            .next()
            .unwrap_or(DEFAULT_HTTPS_FALLBACK_BASE)
            .split('?')
            .next()
            .unwrap_or(DEFAULT_HTTPS_FALLBACK_BASE)
            .trim();
        format!("{clean_base}#{}", self.encode_compact())
    }

    /// Packages the full signed `InviteBundle` (deep link, HTTPS fragment URL, QR SVG).
    pub fn build_bundle(&self, redirect_base: &str) -> Result<InviteBundle, InviteError> {
        let invite_code = self.encode_compact();
        let deep_link = format!("{CUSTOM_URI_PREFIX}#{invite_code}");
        let https_fragment_url = self.to_https_url(redirect_base);
        let qr_svg = render_qr_svg(&https_fragment_url)?;
        Ok(InviteBundle {
            payload: self.clone(),
            invite_code,
            deep_link,
            https_fragment_url,
            qr_svg,
        })
    }

    pub fn decoded_ticket(&self) -> Result<EndpointTicket, InviteError> {
        EndpointTicket::decode(&self.ticket)
    }

    pub fn to_preview_json(&self) -> Value {
        json!({
            "version": self.version,
            "world_name": self.world_name,
            "manifold": self.manifold.as_str(),
            "radius": json_radius(self.radius),
            "world_seed": self.world_seed.to_string(),
            "topic_id": hex::encode(self.topic_id),
            "topic_fingerprint": hex::encode(&self.topic_id[..6]),
            "host_fingerprint": hex::encode(&self.host_pubkey[..8]),
            "issued_at": self.issued_at,
            "expires_at": self.expires_at,
            "custom_uri": self.to_custom_uri(),
            "https_url": self.to_https_url(DEFAULT_HTTPS_FALLBACK_BASE),
        })
    }
}

fn json_radius(radius: f64) -> Value {
    if radius.is_finite() {
        if radius.fract() == 0.0 && radius.abs() < 9_007_199_254_740_992.0 {
            json!(radius as i64)
        } else {
            json!(radius)
        }
    } else {
        Value::Null
    }
}

#[allow(clippy::too_many_arguments)]
fn canonical_signing_bytes(
    version: u32,
    ticket: &str,
    topic_id: &TopicId,
    world_name: &str,
    manifold: ManifoldKind,
    radius: f64,
    world_seed: u64,
    host_pubkey: &[u8; 32],
    issued_at: u64,
    expires_at: Option<u64>,
) -> Vec<u8> {
    let mut map = Map::new();
    map.insert("iat".into(), json!(issued_at));
    map.insert("m".into(), json!(manifold.as_str()));
    map.insert("n".into(), json!(world_name));
    map.insert("pk".into(), json!(URL_SAFE_NO_PAD.encode(host_pubkey)));
    map.insert("r".into(), json_radius(radius));
    map.insert("sd".into(), json!(world_seed.to_string()));
    map.insert("t".into(), json!(ticket));
    map.insert("tp".into(), json!(URL_SAFE_NO_PAD.encode(topic_id)));
    map.insert("v".into(), json!(version));
    if let Some(exp) = expires_at {
        map.insert("exp".into(), json!(exp));
    }
    let mut bytes = b"linkpoint-world-invite-v1:".to_vec();
    bytes.extend_from_slice(Value::Object(map).to_string().as_bytes());
    bytes
}

/// Parses and validates a canonical signed invite link (`linkpoint://join#...`,
/// `https://...#...`), legacy invite links (`linkpoint://join?t=...`,
/// `linkpoint://world/join?v=1&...`), or a backward-compatible raw ticket
/// (`lpticket1_...` or `iroh` `endpoint...`).
pub fn parse_join_input(raw_input: &str) -> Result<JoinInput, InviteError> {
    parse_join_input_at(raw_input, now_unix_secs())
}

pub fn parse_join_input_at(raw_input: &str, now_secs: u64) -> Result<JoinInput, InviteError> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(InviteError::EmptyInput);
    }
    if trimmed.len() > MAX_INVITE_PAYLOAD_BYTES + 256 {
        return Err(InviteError::PayloadTooLarge {
            max_bytes: MAX_INVITE_PAYLOAD_BYTES,
        });
    }

    // Backward-compatible raw lpticket1_ or iroh EndpointTicket
    if trimmed.starts_with(RAW_TICKET_PREFIX) {
        let ticket = EndpointTicket::decode(trimmed)?;
        return Ok(JoinInput::RawTicket(ticket));
    }
    if let Ok(iroh_ticket) = iroh_tickets::endpoint::EndpointTicket::from_str(trimmed) {
        return Ok(JoinInput::RawTicket(EndpointTicket::from_iroh_ticket(
            &iroh_ticket,
        )));
    }

    // Legacy Android / Godot format: linkpoint://world/join?v=1&ticket=...&world_id=...&manifold=...&name=...
    if let Some(query) = trimmed.strip_prefix(LEGACY_ANDROID_URI_PREFIX) {
        let legacy = parse_legacy_android_query(query)?;
        return Ok(JoinInput::LegacyInvite(legacy));
    }

    // Legacy unsigned linkpoint://join?t=<compact>
    if let Some(rest) = trimmed.strip_prefix("linkpoint://") {
        if let Some((host_and_path, query)) = rest.split_once('?') {
            if host_and_path.trim_end_matches('/') == "join" {
                if let Some(t_token) = extract_query_param(query, "t") {
                    if let Ok(legacy) = parse_legacy_compact_token(t_token, now_secs) {
                        return Ok(JoinInput::LegacyInvite(legacy));
                    }
                    // Also allow signed payload passed via ?t=
                    if let Ok(invite) = decode_and_verify_payload(t_token, now_secs) {
                        return Ok(JoinInput::Invite(invite));
                    }
                    return Err(InviteError::MalformedPayload(
                        "invalid legacy invite token".into(),
                    ));
                }
            }
        }
    }

    // Extract payload from linkpoint://, https://, http://, file://, or raw compact payload
    let (payload_token, allow_legacy_fallback) =
        if let Some(rest) = trimmed.strip_prefix("linkpoint://") {
            (extract_payload_from_uri_body(rest, true)?, true)
        } else if let Some(rest) = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .or_else(|| trimmed.strip_prefix("file://"))
        {
            // Fragment-only for HTTP(S)/file URLs: never read payloads from query strings.
            (extract_payload_from_uri_body(rest, false)?, true)
        } else if let Some(idx) = trimmed.find("://") {
            return Err(InviteError::UnsupportedScheme(trimmed[..idx].to_string()));
        } else {
            // Also allow pasting just the compact base64url payload directly
            (trimmed, true)
        };

    match decode_and_verify_payload(payload_token, now_secs) {
        Ok(invite) => Ok(JoinInput::Invite(invite)),
        Err(primary_err) => {
            if allow_legacy_fallback {
                if let Ok(legacy) = parse_legacy_compact_token(payload_token, now_secs) {
                    return Ok(JoinInput::LegacyInvite(legacy));
                }
            }
            Err(primary_err)
        }
    }
}

/// Renders a scannable SVG QR code for the given invite URL.
pub fn render_qr_svg(url: &str) -> Result<String, InviteError> {
    let code = QrCode::new(url.as_bytes()).map_err(|_| InviteError::QrGenerationFailed)?;
    let image = code
        .render::<svg::Color>()
        .min_dimensions(220, 220)
        .dark_color(svg::Color("#0f172a"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(image)
}

fn extract_payload_from_uri_body(rest: &str, allow_query: bool) -> Result<&str, InviteError> {
    if let Some((_, frag)) = rest.split_once('#') {
        let clean = frag
            .strip_prefix("invite=")
            .or_else(|| frag.strip_prefix("p="))
            .or_else(|| frag.strip_prefix("t="))
            .unwrap_or(frag)
            .trim();
        if clean.is_empty() {
            return Err(InviteError::MissingPayload);
        }
        return Ok(clean);
    }
    // Fallback support for ?p=<payload> or ?invite=<payload> on linkpoint://join only
    if allow_query {
        if let Some((_, query)) = rest.split_once('?') {
            for pair in query.split('&') {
                if let Some(val) = pair
                    .strip_prefix("p=")
                    .or_else(|| pair.strip_prefix("invite="))
                {
                    if !val.trim().is_empty() {
                        return Ok(val.trim());
                    }
                }
            }
        }
    }
    Err(InviteError::MissingPayload)
}

fn extract_query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.trim().is_empty() {
                return Some(v.trim());
            }
        }
    }
    None
}

#[derive(Deserialize)]
struct LegacyCompactPayload {
    v: u32,
    mode: SessionMode,
    ticket: String,
    #[serde(default)]
    topic_id: Option<String>,
    world_name: String,
    #[serde(default)]
    host_name: String,
    #[serde(default)]
    expires_at: Option<u64>,
}

fn parse_legacy_compact_token(token: &str, now_secs: u64) -> Result<LegacyInvite, InviteError> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(InviteError::MalformedPayload("empty legacy token".into()));
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(trimmed.trim_end_matches('='))
        .map_err(|_| InviteError::MalformedPayload("invalid legacy base64url".into()))?;
    let legacy: LegacyCompactPayload = serde_json::from_slice(&bytes)
        .map_err(|_| InviteError::MalformedPayload("invalid legacy JSON".into()))?;
    if legacy.v != INVITE_PROTOCOL_VERSION {
        return Err(InviteError::UnsupportedVersion {
            found: legacy.v,
            supported: INVITE_PROTOCOL_VERSION,
        });
    }
    if legacy.ticket.trim().is_empty() || legacy.world_name.trim().is_empty() {
        return Err(InviteError::MalformedPayload(
            "missing ticket or world_name".into(),
        ));
    }
    if legacy.mode == SessionMode::GossipSwarm
        && !legacy
            .topic_id
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
    {
        return Err(InviteError::MissingGroupChannel);
    }
    if let Some(exp) = legacy.expires_at {
        if now_secs > exp {
            return Err(InviteError::Expired { expires_at: exp });
        }
    }
    Ok(LegacyInvite {
        world_name: legacy.world_name,
        host_name: if legacy.host_name.trim().is_empty() {
            None
        } else {
            Some(legacy.host_name)
        },
        manifold: ManifoldKind::Sphere,
        radius: DEFAULT_WORLD_RADIUS_METERS,
        ticket: legacy.ticket,
        topic_id: legacy.topic_id,
        world_id: None,
        expires_at: legacy.expires_at,
        legacy_format: "linkpoint://join?t=",
    })
}

fn parse_legacy_android_query(query: &str) -> Result<LegacyInvite, InviteError> {
    let mut version: Option<u32> = None;
    let mut ticket: Option<String> = None;
    let mut world_id: Option<String> = None;
    let mut manifold = ManifoldKind::Sphere;
    let mut world_name = String::new();

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').ok_or_else(|| {
            InviteError::MalformedPayload("invalid legacy query parameter".into())
        })?;
        let decoded = percent_decode(v)
            .ok_or_else(|| InviteError::MalformedPayload("invalid percent encoding".into()))?;
        match k {
            "v" => {
                version = Some(
                    decoded
                        .parse::<u32>()
                        .map_err(|_| InviteError::MalformedPayload("invalid version".into()))?,
                );
            }
            "ticket" => ticket = Some(decoded),
            "world_id" => world_id = Some(decoded),
            "manifold" => {
                manifold = ManifoldKind::from_str_loose(&decoded).ok_or_else(|| {
                    InviteError::InvalidMetadata(format!("unknown manifold '{decoded}'"))
                })?;
            }
            "name" => world_name = decoded,
            _ => {}
        }
    }

    let found =
        version.ok_or_else(|| InviteError::MalformedPayload("missing version 'v'".into()))?;
    if found != INVITE_PROTOCOL_VERSION {
        return Err(InviteError::UnsupportedVersion {
            found,
            supported: INVITE_PROTOCOL_VERSION,
        });
    }
    let ticket = ticket
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| InviteError::MalformedPayload("missing ticket".into()))?;
    let world_id = world_id.filter(|w| !w.trim().is_empty());
    let display_name = if world_name.trim().is_empty() {
        world_id
            .clone()
            .unwrap_or_else(|| "Shared World".to_string())
    } else {
        world_name.trim().to_string()
    };

    Ok(LegacyInvite {
        world_name: display_name,
        host_name: None,
        manifold,
        radius: DEFAULT_WORLD_RADIUS_METERS,
        ticket,
        topic_id: None,
        world_id,
        expires_at: None,
        legacy_format: "linkpoint://world/join?",
    })
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn decode_and_verify_payload(
    compact_b64: &str,
    now_secs: u64,
) -> Result<InvitePayload, InviteError> {
    if compact_b64.len() > MAX_INVITE_PAYLOAD_BYTES {
        return Err(InviteError::PayloadTooLarge {
            max_bytes: MAX_INVITE_PAYLOAD_BYTES,
        });
    }

    let raw_bytes = URL_SAFE_NO_PAD
        .decode(compact_b64.trim_end_matches('='))
        .map_err(|e| InviteError::MalformedPayload(format!("invalid base64url encoding ({e})")))?;
    if raw_bytes.len() > MAX_INVITE_PAYLOAD_BYTES {
        return Err(InviteError::PayloadTooLarge {
            max_bytes: MAX_INVITE_PAYLOAD_BYTES,
        });
    }
    let json_text = String::from_utf8(raw_bytes)
        .map_err(|_| InviteError::MalformedPayload("payload is not valid UTF-8".into()))?;
    let val: Value = serde_json::from_str(&json_text)
        .map_err(|e| InviteError::MalformedPayload(format!("invalid JSON ({e})")))?;

    let version = val
        .get("v")
        .and_then(Value::as_u64)
        .ok_or_else(|| InviteError::MalformedPayload("missing protocol version 'v'".into()))?
        as u32;
    if version != INVITE_PROTOCOL_VERSION {
        return Err(InviteError::UnsupportedVersion {
            found: version,
            supported: INVITE_PROTOCOL_VERSION,
        });
    }

    let ticket = val
        .get("t")
        .and_then(Value::as_str)
        .ok_or_else(|| InviteError::MalformedPayload("missing endpoint ticket 't'".into()))?
        .to_string();
    // Validate the embedded ticket structure before dialing anything
    let decoded_ticket = EndpointTicket::decode(&ticket)?;

    let topic_b64 = val
        .get("tp")
        .and_then(Value::as_str)
        .ok_or_else(|| InviteError::MalformedPayload("missing topic_id 'tp'".into()))?;
    let topic_id: TopicId = URL_SAFE_NO_PAD
        .decode(topic_b64.trim_end_matches('='))
        .map_err(|_| InviteError::MalformedPayload("invalid topic_id encoding".into()))?
        .try_into()
        .map_err(|_| InviteError::MalformedPayload("topic_id must be 32 bytes".into()))?;

    let world_name = val
        .get("n")
        .and_then(Value::as_str)
        .ok_or_else(|| InviteError::InvalidMetadata("missing world_name 'n'".into()))?
        .trim()
        .to_string();
    if world_name.is_empty() || world_name.chars().count() > MAX_WORLD_NAME_LEN {
        return Err(InviteError::InvalidMetadata(format!(
            "world_name must be 1..={MAX_WORLD_NAME_LEN} characters"
        )));
    }

    let manifold_str = val
        .get("m")
        .and_then(Value::as_str)
        .ok_or_else(|| InviteError::InvalidMetadata("missing manifold 'm'".into()))?;
    let manifold = ManifoldKind::from_str_loose(manifold_str).ok_or_else(|| {
        InviteError::InvalidMetadata(format!("unknown manifold '{manifold_str}'"))
    })?;

    let radius = val
        .get("r")
        .and_then(Value::as_f64)
        .ok_or_else(|| InviteError::InvalidMetadata("missing radius 'r'".into()))?;
    if !radius.is_finite() || radius < MIN_WORLD_RADIUS_METERS || radius > MAX_WORLD_RADIUS_METERS {
        return Err(InviteError::InvalidMetadata(format!(
            "radius {radius} out of bounds ({MIN_WORLD_RADIUS_METERS}..={MAX_WORLD_RADIUS_METERS})"
        )));
    }

    let seed_str = val
        .get("sd")
        .and_then(Value::as_str)
        .ok_or_else(|| InviteError::InvalidMetadata("missing world_seed 'sd'".into()))?;
    let world_seed = seed_str
        .parse::<u64>()
        .map_err(|_| InviteError::InvalidMetadata("invalid world_seed integer".into()))?;

    let pk_b64 = val
        .get("pk")
        .and_then(Value::as_str)
        .ok_or_else(|| InviteError::MalformedPayload("missing host_pubkey 'pk'".into()))?;
    let host_pubkey: [u8; 32] = URL_SAFE_NO_PAD
        .decode(pk_b64.trim_end_matches('='))
        .map_err(|_| InviteError::MalformedPayload("invalid host_pubkey encoding".into()))?
        .try_into()
        .map_err(|_| InviteError::MalformedPayload("host_pubkey must be 32 bytes".into()))?;

    if decoded_ticket.node_id != host_pubkey {
        return Err(InviteError::InvalidSignature);
    }

    let issued_at = val
        .get("iat")
        .and_then(Value::as_u64)
        .ok_or_else(|| InviteError::MalformedPayload("missing issued_at 'iat'".into()))?;

    let expires_at = match val.get("exp") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| InviteError::MalformedPayload("invalid expires_at 'exp'".into()))?,
        ),
    };

    let sig_b64 = val
        .get("sig")
        .and_then(Value::as_str)
        .ok_or_else(|| InviteError::MalformedPayload("missing signature 'sig'".into()))?;
    let signature: [u8; 64] = URL_SAFE_NO_PAD
        .decode(sig_b64.trim_end_matches('='))
        .map_err(|_| InviteError::MalformedPayload("invalid signature encoding".into()))?
        .try_into()
        .map_err(|_| InviteError::MalformedPayload("signature must be 64 bytes".into()))?;

    // Verify Ed25519 signature BEFORE checking expiry or dialing any peer
    let signing_bytes = canonical_signing_bytes(
        version,
        &ticket,
        &topic_id,
        &world_name,
        manifold,
        radius,
        world_seed,
        &host_pubkey,
        issued_at,
        expires_at,
    );
    let verifying_key =
        VerifyingKey::from_bytes(&host_pubkey).map_err(|_| InviteError::InvalidSignature)?;
    let sig = Ed25519Signature::from_bytes(&signature);
    if verifying_key.verify(&signing_bytes, &sig).is_err() {
        return Err(InviteError::InvalidSignature);
    }

    if let Some(exp) = expires_at {
        if now_secs > exp {
            return Err(InviteError::Expired { expires_at: exp });
        }
    }

    Ok(InvitePayload {
        version,
        ticket,
        topic_id,
        world_name,
        manifold,
        radius,
        world_seed,
        host_pubkey,
        issued_at,
        expires_at,
        signature,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::OsRng;

    fn sample_world_and_invite(
        ttl: Option<u64>,
    ) -> (SigningKey, WorldConfig, EndpointTicket, InvitePayload) {
        let kp = SigningKey::generate(&mut OsRng);
        let pubkey = kp.verifying_key().to_bytes();
        let world =
            WorldConfig::new_random("Aether Sphere", ManifoldKind::Sphere, 72.0, pubkey).unwrap();
        let ticket = EndpointTicket {
            node_id: pubkey,
            addrs: vec!["127.0.0.1:4433".into()],
            relay_url: Some("https://relay.linkpoint.world".into()),
        };
        let invite = InvitePayload::create_signed(&world, &ticket, &kp, ttl);
        (kp, world, ticket, invite)
    }

    #[test]
    fn round_trip_custom_uri_and_https_fragment() {
        let (_, world, _, invite) = sample_world_and_invite(Some(3600));
        let custom_uri = invite.to_custom_uri();
        let https_url = invite.to_https_url(DEFAULT_HTTPS_FALLBACK_BASE);

        assert!(custom_uri.starts_with("linkpoint://join#"));
        assert!(https_url.starts_with("https://linkpoint.world/join#"));
        assert!(!https_url.contains("?"));

        let parsed_custom = parse_join_input(&custom_uri).unwrap();
        let parsed_https = parse_join_input(&https_url).unwrap();
        assert_eq!(parsed_custom, JoinInput::Invite(invite.clone()));
        assert_eq!(parsed_https, JoinInput::Invite(invite));

        if let JoinInput::Invite(p) = parsed_custom {
            assert_eq!(p.world_name, world.world_name);
            assert_eq!(p.topic_id, world.topic_id);
            assert_eq!(p.world_seed, world.world_seed);
            assert_eq!(p.radius, 72.0);
        }
    }

    #[test]
    fn backward_compatible_raw_ticket_parses() {
        let (_, _, ticket, _) = sample_world_and_invite(None);
        let raw = ticket.encode();
        let parsed = parse_join_input(&raw).unwrap();
        assert_eq!(parsed, JoinInput::RawTicket(ticket));
    }

    #[test]
    fn rejects_tampered_payload_signature() {
        let (_, _, _, invite) = sample_world_and_invite(None);
        let mut tampered = invite.clone();
        tampered.world_name = "Hijacked World".into();
        let bad_uri = tampered.to_custom_uri();
        assert_eq!(
            parse_join_input(&bad_uri).unwrap_err(),
            InviteError::InvalidSignature
        );
    }

    #[test]
    fn rejects_expired_invite() {
        let (_, _, _, invite) = sample_world_and_invite(Some(60));
        let uri = invite.to_custom_uri();
        let future = invite.issued_at + 120;
        assert!(matches!(
            parse_join_input_at(&uri, future),
            Err(InviteError::Expired { .. })
        ));
    }

    #[test]
    fn rejects_oversized_and_unsupported_version() {
        let huge = format!(
            "linkpoint://join#{}",
            "a".repeat(MAX_INVITE_PAYLOAD_BYTES + 10)
        );
        assert!(matches!(
            parse_join_input(&huge),
            Err(InviteError::PayloadTooLarge { .. })
        ));

        let v99 = URL_SAFE_NO_PAD.encode(br#"{"v":99}"#);
        let uri = format!("linkpoint://join#{v99}");
        assert_eq!(
            parse_join_input(&uri).unwrap_err(),
            InviteError::UnsupportedVersion {
                found: 99,
                supported: INVITE_PROTOCOL_VERSION
            }
        );
    }

    #[test]
    fn bundle_qr_and_fragment_only_privacy() {
        let (_, _, _, invite) = sample_world_and_invite(Some(3600));
        let bundle = invite
            .build_bundle("https://linkpoint.world/join?leak=1#old")
            .unwrap();
        let (before_hash, after_hash) = bundle.https_fragment_url.split_once('#').unwrap();
        assert_eq!(before_hash, DEFAULT_HTTPS_FALLBACK_BASE);
        assert!(!before_hash.contains('?'));
        assert_eq!(after_hash, bundle.invite_code);
        assert!(bundle.deep_link.starts_with("linkpoint://join#"));
        assert!(bundle.qr_svg.contains("<svg"));

        // HTTPS query-string invite URLs without a fragment must be rejected so
        // tickets never leak to server access logs.
        let leaky_https = format!("https://linkpoint.world/join?t={}", bundle.invite_code);
        assert_eq!(
            parse_join_input(&leaky_https).unwrap_err(),
            InviteError::MissingPayload
        );
    }

    #[test]
    fn error_messages_contain_zero_protocol_jargon() {
        let errors = [
            InviteError::EmptyInput,
            InviteError::PayloadTooLarge { max_bytes: 4096 },
            InviteError::UnsupportedScheme("ftp".into()),
            InviteError::MissingPayload,
            InviteError::MalformedPayload("bad".into()),
            InviteError::MalformedTicket("bad".into()),
            InviteError::UnsupportedVersion {
                found: 99,
                supported: 1,
            },
            InviteError::InvalidMetadata("bad".into()),
            InviteError::InvalidSignature,
            InviteError::Expired { expires_at: 1000 },
            InviteError::OfflinePeer,
            InviteError::MissingGroupChannel,
            InviteError::QrGenerationFailed,
        ];
        for err in errors {
            let msg = err.plain_language_message();
            assert!(!msg.contains("EndpointTicket"), "jargon leaked: {msg}");
            assert!(!msg.contains("ALPN"), "jargon leaked: {msg}");
            assert!(!msg.contains("TopicId"), "jargon leaked: {msg}");
            let display = err.to_string();
            assert!(
                !display.contains("EndpointTicket"),
                "jargon leaked: {display}"
            );
            assert!(!display.contains("ALPN"), "jargon leaked: {display}");
            assert!(!display.contains("TopicId"), "jargon leaked: {display}");
        }
        assert_eq!(
            InviteError::OfflinePeer.suggested_action(),
            InviteRecoveryAction::Retry
        );
        assert_eq!(
            InviteError::Expired { expires_at: 1000 }.suggested_action(),
            InviteRecoveryAction::PasteInviteCode
        );
    }

    #[test]
    fn parses_all_three_uri_forms_and_iroh_ticket() {
        // 1. Canonical signed linkpoint://join#<payload> wrapping a real iroh EndpointTicket
        let secret = iroh::SecretKey::generate();
        let kp = SigningKey::from_bytes(&secret.to_bytes());
        let pubkey = kp.verifying_key().to_bytes();
        assert_eq!(pubkey, *secret.public().as_bytes());
        let world =
            WorldConfig::new_random("Solstice Sphere", ManifoldKind::Sphere, 64.0, pubkey).unwrap();
        let iroh_addr = iroh::EndpointAddr::new(secret.public());
        let iroh_ticket = iroh_tickets::endpoint::EndpointTicket::new(iroh_addr);
        let iroh_ticket_str = iroh_ticket.to_string();

        let signed = InvitePayload::create_signed_with_ticket(&world, &iroh_ticket_str, &kp, None);
        let canonical_uri = signed.to_custom_uri();
        assert!(canonical_uri.starts_with("linkpoint://join#"));
        match parse_join_input(&canonical_uri).unwrap() {
            JoinInput::Invite(inv) => {
                assert_eq!(inv.world_name, "Solstice Sphere");
                assert_eq!(inv.ticket, iroh_ticket_str);
            }
            other => panic!("expected canonical Invite, got {other:?}"),
        }

        // Raw iroh ticket also parses directly
        match parse_join_input(&iroh_ticket_str).unwrap() {
            JoinInput::RawTicket(t) => assert_eq!(t.node_id, pubkey),
            other => panic!("expected RawTicket, got {other:?}"),
        }

        // 2. Legacy unsigned linkpoint://join?t=<compact>
        let legacy_json = json!({
            "v": INVITE_PROTOCOL_VERSION,
            "mode": "direct",
            "ticket": iroh_ticket_str,
            "world_name": "Legacy Planet",
            "host_name": "Nova",
            "expires_at": 2_000_000_000u64,
        });
        let legacy_token = URL_SAFE_NO_PAD.encode(legacy_json.to_string().as_bytes());
        let legacy_query_uri = format!("linkpoint://join?t={legacy_token}");
        match parse_join_input_at(&legacy_query_uri, 1_900_000_000).unwrap() {
            JoinInput::LegacyInvite(leg) => {
                assert_eq!(leg.world_name, "Legacy Planet");
                assert_eq!(leg.host_name.as_deref(), Some("Nova"));
                assert_eq!(leg.ticket, iroh_ticket_str);
                assert_eq!(leg.legacy_format, "linkpoint://join?t=");
            }
            other => panic!("expected LegacyInvite, got {other:?}"),
        }

        // 3. Legacy Android/Godot linkpoint://world/join?v=1&...
        let android_uri = format!(
            "linkpoint://world/join?v=1&ticket={iroh_ticket_str}&world_id=w-42&manifold=ring&name=Ring%20Station"
        );
        match parse_join_input(&android_uri).unwrap() {
            JoinInput::LegacyInvite(leg) => {
                assert_eq!(leg.world_name, "Ring Station");
                assert_eq!(leg.manifold, ManifoldKind::Ring);
                assert_eq!(leg.world_id.as_deref(), Some("w-42"));
                assert_eq!(leg.ticket, iroh_ticket_str);
                assert_eq!(leg.legacy_format, "linkpoint://world/join?");
            }
            other => panic!("expected LegacyInvite, got {other:?}"),
        }
    }

    #[test]
    fn canonical_signing_bytes_preserve_sorted_keys_and_integer_radius() {
        // RFC 8032 Section 7.1 Test Vector 1 secret key
        let secret: [u8; 32] =
            hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .unwrap()
                .try_into()
                .unwrap();
        let signing_key = SigningKey::from_bytes(&secret);
        let pubkey = signing_key.verifying_key().to_bytes();
        assert_eq!(
            hex::encode(pubkey),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );

        let topic_id = [0x42u8; 32];
        let ticket = EndpointTicket {
            node_id: pubkey,
            addrs: vec!["127.0.0.1:4433".into()],
            relay_url: None,
        };
        let ticket_str = ticket.encode();
        let signing_bytes = canonical_signing_bytes(
            INVITE_PROTOCOL_VERSION,
            &ticket_str,
            &topic_id,
            "Solstice",
            ManifoldKind::Sphere,
            72.0,
            12345,
            &pubkey,
            1_700_000_000,
            Some(1_700_003_600),
        );

        let expected_canonical = format!(
            "linkpoint-world-invite-v1:{{\"exp\":1700003600,\"iat\":1700000000,\"m\":\"sphere\",\"n\":\"Solstice\",\"pk\":\"{}\",\"r\":72,\"sd\":\"12345\",\"t\":\"{}\",\"tp\":\"{}\",\"v\":1}}",
            URL_SAFE_NO_PAD.encode(pubkey),
            ticket_str,
            URL_SAFE_NO_PAD.encode(topic_id),
        );
        assert_eq!(signing_bytes, expected_canonical.as_bytes());

        // Sign the pre-migration canonical bytes and verify decode_and_verify_payload accepts it.
        let sig = signing_key.sign(expected_canonical.as_bytes()).to_bytes();
        let invite = InvitePayload {
            version: INVITE_PROTOCOL_VERSION,
            ticket: ticket_str,
            topic_id,
            world_name: "Solstice".into(),
            manifold: ManifoldKind::Sphere,
            radius: 72.0,
            world_seed: 12345,
            host_pubkey: pubkey,
            issued_at: 1_700_000_000,
            expires_at: Some(1_700_003_600),
            signature: sig,
        };
        let parsed = decode_and_verify_payload(&invite.encode_compact(), 1_700_000_100).unwrap();
        assert_eq!(parsed, invite);
    }

    #[test]
    fn shared_web_test_vectors_match_rust_verifier() {
        const NOW_UNIX: u64 = 1_700_000_100;
        const ISSUED_AT: u64 = 1_700_000_000;
        const FUTURE_EXP: u64 = 4_102_444_800; // 2100-01-01T00:00:00Z
        const PAST_EXP: u64 = 1_700_000_050;

        // RFC 8032 Section 7.1 Test Vector 1 & 2 secret keys
        let secret_a: [u8; 32] =
            hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .unwrap()
                .try_into()
                .unwrap();
        let secret_b: [u8; 32] =
            hex::decode("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb")
                .unwrap()
                .try_into()
                .unwrap();

        let key_a = SigningKey::from_bytes(&secret_a);
        let pubkey_a = key_a.verifying_key().to_bytes();
        let key_b = SigningKey::from_bytes(&secret_b);

        let ticket_a = EndpointTicket {
            node_id: pubkey_a,
            addrs: vec!["127.0.0.1:4433".into()],
            relay_url: Some("https://relay.linkpoint.world".into()),
        };

        let sphere_world = WorldConfig {
            world_name: "Solstice Sphere".into(),
            manifold: ManifoldKind::Sphere,
            radius: 72.0,
            world_seed: 123456789,
            gen_version: 1,
            topic_id: [0x42u8; 32],
            owner_pubkey: pubkey_a,
            locked: false,
            privacy: crate::world::InstancePrivacy::InviteOnly,
            max_peers: crate::world::DEFAULT_MAX_PEERS,
        };
        let valid_sphere = InvitePayload::create_signed_with_expiry(
            &sphere_world,
            &ticket_a,
            &key_a,
            ISSUED_AT,
            Some(FUTURE_EXP),
        );
        assert!(decode_and_verify_payload(&valid_sphere.encode_compact(), NOW_UNIX).is_ok());

        let ring_world = WorldConfig {
            world_name: "Orbital Ring".into(),
            manifold: ManifoldKind::Ring,
            radius: 256.0,
            world_seed: 987654321,
            gen_version: 1,
            topic_id: [0x24u8; 32],
            owner_pubkey: pubkey_a,
            locked: false,
            privacy: crate::world::InstancePrivacy::InviteOnly,
            max_peers: crate::world::DEFAULT_MAX_PEERS,
        };
        let valid_ring = InvitePayload::create_signed_with_expiry(
            &ring_world,
            &ticket_a,
            &key_a,
            ISSUED_AT,
            Some(FUTURE_EXP),
        );
        assert!(decode_and_verify_payload(&valid_ring.encode_compact(), NOW_UNIX).is_ok());

        let mut tampered_name = valid_sphere.clone();
        tampered_name.world_name = "Hijacked World".into();
        assert_eq!(
            decode_and_verify_payload(&tampered_name.encode_compact(), NOW_UNIX).unwrap_err(),
            InviteError::InvalidSignature
        );

        let mut mutated_sig = valid_sphere.clone();
        mutated_sig.signature[0] ^= 0xff;
        assert_eq!(
            decode_and_verify_payload(&mutated_sig.encode_compact(), NOW_UNIX).unwrap_err(),
            InviteError::InvalidSignature
        );

        // Signed by key_b (so pk = pubkey_b) but embedded ticket belongs to pubkey_a
        let mismatched_pk = InvitePayload::create_signed_with_expiry(
            &sphere_world,
            &ticket_a,
            &key_b,
            ISSUED_AT,
            Some(FUTURE_EXP),
        );
        assert_eq!(
            decode_and_verify_payload(&mismatched_pk.encode_compact(), NOW_UNIX).unwrap_err(),
            InviteError::InvalidSignature
        );

        let expired = InvitePayload::create_signed_with_expiry(
            &sphere_world,
            &ticket_a,
            &key_a,
            ISSUED_AT,
            Some(PAST_EXP),
        );
        assert_eq!(
            decode_and_verify_payload(&expired.encode_compact(), NOW_UNIX).unwrap_err(),
            InviteError::Expired {
                expires_at: PAST_EXP
            }
        );

        let unsupported_version_token = URL_SAFE_NO_PAD.encode(br#"{"v":99}"#);
        assert_eq!(
            decode_and_verify_payload(&unsupported_version_token, NOW_UNIX).unwrap_err(),
            InviteError::UnsupportedVersion {
                found: 99,
                supported: INVITE_PROTOCOL_VERSION,
            }
        );

        let legacy_json = json!({
            "v": INVITE_PROTOCOL_VERSION,
            "mode": "direct",
            "ticket": ticket_a.encode(),
            "world_name": "Legacy Planet",
            "host_name": "Nova",
            "expires_at": FUTURE_EXP,
        });
        let legacy_token = URL_SAFE_NO_PAD.encode(legacy_json.to_string().as_bytes());

        let expected_doc = json!({
            "now_unix": NOW_UNIX,
            "vectors": [
                {
                    "name": "valid_sphere",
                    "token": valid_sphere.encode_compact(),
                    "expected_status": "verified",
                    "expected_world_name": "Solstice Sphere",
                    "expected_manifold": "sphere",
                    "expected_radius": 72
                },
                {
                    "name": "valid_ring_group",
                    "token": valid_ring.encode_compact(),
                    "expected_status": "verified",
                    "expected_world_name": "Orbital Ring",
                    "expected_manifold": "ring",
                    "expected_radius": 256
                },
                {
                    "name": "tampered_world_name",
                    "token": tampered_name.encode_compact(),
                    "expected_status": "invalid_signature"
                },
                {
                    "name": "mutated_signature",
                    "token": mutated_sig.encode_compact(),
                    "expected_status": "invalid_signature"
                },
                {
                    "name": "mismatched_pk",
                    "token": mismatched_pk.encode_compact(),
                    "expected_status": "invalid_signature"
                },
                {
                    "name": "expired",
                    "token": expired.encode_compact(),
                    "expected_status": "expired"
                },
                {
                    "name": "unsupported_version",
                    "token": unsupported_version_token,
                    "expected_status": "malformed",
                    "expected_error_code": "unsupported_version"
                },
                {
                    "name": "malformed_encoding",
                    "token": "!!!not-base64url!!!",
                    "expected_status": "malformed"
                },
                {
                    "name": "legacy_unsigned",
                    "token": legacy_token,
                    "expected_status": "legacy",
                    "expected_world_name": "Legacy Planet"
                }
            ]
        });

        let fixture_raw = include_str!("../../web/shared/test-vectors.json");
        let fixture_doc: Value = serde_json::from_str(fixture_raw).unwrap_or_else(|e| {
            panic!(
                "invalid web/shared/test-vectors.json: {e}\nexpected:\n{}",
                serde_json::to_string_pretty(&expected_doc).unwrap()
            );
        });
        assert_eq!(
            fixture_doc,
            expected_doc,
            "web/shared/test-vectors.json is out of sync with worlds-core; expected:\n{}",
            serde_json::to_string_pretty(&expected_doc).unwrap()
        );
    }
}
