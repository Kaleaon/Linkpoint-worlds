//! Compact URL-safe invite link codec, Ed25519 signature verification,
//! `linkpoint://join` custom URI parser, fragment-only HTTPS fallback URL builder,
//! and backward-compatible raw `EndpointTicket` support.

use crate::crypto::{
    base64url_decode, base64url_encode, hex_decode, hex_encode, verify_signature, Keypair,
    PublicKey, Signature,
};
use crate::json::{self, obj, JsonValue};
use crate::world::{
    ManifoldKind, TopicId, WorldConfig, MAX_WORLD_NAME_LEN, MAX_WORLD_RADIUS_METERS,
    MIN_WORLD_RADIUS_METERS,
};
use qrcode::render::svg;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

pub const INVITE_PROTOCOL_VERSION: u32 = 1;
pub const MAX_INVITE_PAYLOAD_BYTES: usize = 4096;
pub const CUSTOM_URI_SCHEME: &str = "linkpoint";
pub const CUSTOM_URI_PREFIX: &str = "linkpoint://join";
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
    pub node_id: PublicKey,
    pub addrs: Vec<String>,
    pub relay_url: Option<String>,
}

impl EndpointTicket {
    pub fn encode(&self) -> String {
        let mut fields = vec![
            ("n", JsonValue::String(hex_encode(&self.node_id))),
            (
                "a",
                JsonValue::Array(
                    self.addrs
                        .iter()
                        .map(|a| JsonValue::String(a.clone()))
                        .collect(),
                ),
            ),
        ];
        if let Some(relay) = &self.relay_url {
            fields.push(("r", JsonValue::String(relay.clone())));
        }
        let raw = obj(fields).to_json_string();
        format!("{RAW_TICKET_PREFIX}{}", base64url_encode(raw.as_bytes()))
    }

    pub fn decode(ticket: &str) -> Result<Self, InviteError> {
        let trimmed = ticket.trim();
        let b64 = trimmed
            .strip_prefix(RAW_TICKET_PREFIX)
            .ok_or_else(|| InviteError::MalformedTicket("missing ticket prefix".into()))?;
        if b64.len() > MAX_INVITE_PAYLOAD_BYTES {
            return Err(InviteError::PayloadTooLarge {
                max_bytes: MAX_INVITE_PAYLOAD_BYTES,
            });
        }
        let bytes = base64url_decode(b64)
            .map_err(|e| InviteError::MalformedTicket(format!("invalid base64url: {e}")))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| InviteError::MalformedTicket("ticket is not valid UTF-8".into()))?;
        let val = json::parse(&text)
            .map_err(|e| InviteError::MalformedTicket(format!("invalid ticket JSON: {e}")))?;
        let node_hex = val
            .get("n")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| InviteError::MalformedTicket("missing node_id".into()))?;
        let node_bytes = hex_decode(node_hex)
            .map_err(|_| InviteError::MalformedTicket("invalid node_id hex".into()))?;
        let node_id: PublicKey = node_bytes
            .try_into()
            .map_err(|_| InviteError::MalformedTicket("node_id must be 32 bytes".into()))?;
        let addrs: Vec<String> = val
            .get("a")
            .and_then(JsonValue::as_arr)
            .ok_or_else(|| InviteError::MalformedTicket("missing endpoint addresses".into()))?
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        if addrs.is_empty() {
            return Err(InviteError::MalformedTicket(
                "endpoint ticket contains no reachable addresses".into(),
            ));
        }
        let relay_url = val.get("r").and_then(JsonValue::as_str).map(String::from);
        Ok(Self {
            node_id,
            addrs,
            relay_url,
        })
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
    pub host_pubkey: PublicKey,
    pub issued_at: u64,
    pub expires_at: Option<u64>,
    pub signature: Signature,
}

/// Parsed user input from the "Join by Link" box or OS URI handler.
#[derive(Debug, Clone, PartialEq)]
pub enum JoinInput {
    /// Full signed invite link (`linkpoint://join#...` or `https://...#...`).
    Invite(InvitePayload),
    /// Backward-compatible raw `EndpointTicket` string (`lpticket1_...`).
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
        host_keypair: &Keypair,
        ttl_secs: Option<u64>,
    ) -> Self {
        let issued_at = now_unix_secs();
        let expires_at = ttl_secs.map(|ttl| issued_at.saturating_add(ttl));
        Self::create_signed_with_expiry(world, ticket, host_keypair, issued_at, expires_at)
    }

    /// Builds and Ed25519-signs a compact invite payload with an explicit
    /// `issued_at` and optional absolute `expires_at` Unix timestamp (seconds).
    pub fn create_signed_with_expiry(
        world: &WorldConfig,
        ticket: &EndpointTicket,
        host_keypair: &Keypair,
        issued_at: u64,
        expires_at: Option<u64>,
    ) -> Self {
        let ticket_str = ticket.encode();
        let signing_bytes = canonical_signing_bytes(
            INVITE_PROTOCOL_VERSION,
            &ticket_str,
            &world.topic_id,
            &world.world_name,
            world.manifold,
            world.radius,
            world.world_seed,
            &host_keypair.public,
            issued_at,
            expires_at,
        );
        let signature = host_keypair.sign(&signing_bytes);
        Self {
            version: INVITE_PROTOCOL_VERSION,
            ticket: ticket_str,
            topic_id: world.topic_id,
            world_name: world.world_name.clone(),
            manifold: world.manifold,
            radius: world.radius,
            world_seed: world.world_seed,
            host_pubkey: host_keypair.public,
            issued_at,
            expires_at,
            signature,
        }
    }

    /// Encodes the signed invite payload into a compact URL-safe base64url string.
    pub fn encode_compact(&self) -> String {
        let mut fields = vec![
            ("v", JsonValue::Number(self.version as f64)),
            ("t", JsonValue::String(self.ticket.clone())),
            ("tp", JsonValue::String(base64url_encode(&self.topic_id))),
            ("n", JsonValue::String(self.world_name.clone())),
            ("m", JsonValue::String(self.manifold.as_str().into())),
            ("r", JsonValue::Number(self.radius)),
            ("sd", JsonValue::String(self.world_seed.to_string())),
            ("pk", JsonValue::String(base64url_encode(&self.host_pubkey))),
            ("iat", JsonValue::Number(self.issued_at as f64)),
            ("sig", JsonValue::String(base64url_encode(&self.signature))),
        ];
        if let Some(exp) = self.expires_at {
            fields.push(("exp", JsonValue::Number(exp as f64)));
        }
        let json_str = obj(fields).to_json_string();
        base64url_encode(json_str.as_bytes())
    }

    /// Formats the native custom URI: `linkpoint://join#<compact-payload>`.
    pub fn to_custom_uri(&self) -> String {
        format!("{CUSTOM_URI_PREFIX}#{}", self.encode_compact())
    }

    /// Formats the static HTTPS fallback URL using the URL fragment (`#`) so
    /// sensitive `EndpointTicket` data is never transmitted to web server logs.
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

    pub fn to_preview_json(&self) -> JsonValue {
        obj(vec![
            ("version", JsonValue::Number(self.version as f64)),
            ("world_name", JsonValue::String(self.world_name.clone())),
            ("manifold", JsonValue::String(self.manifold.as_str().into())),
            ("radius", JsonValue::Number(self.radius)),
            ("world_seed", JsonValue::String(self.world_seed.to_string())),
            ("topic_id", JsonValue::String(hex_encode(&self.topic_id))),
            (
                "topic_fingerprint",
                JsonValue::String(hex_encode(&self.topic_id[..6])),
            ),
            (
                "host_fingerprint",
                JsonValue::String(hex_encode(&self.host_pubkey[..8])),
            ),
            ("issued_at", JsonValue::Number(self.issued_at as f64)),
            (
                "expires_at",
                self.expires_at
                    .map(|e| JsonValue::Number(e as f64))
                    .unwrap_or(JsonValue::Null),
            ),
            ("custom_uri", JsonValue::String(self.to_custom_uri())),
            (
                "https_url",
                JsonValue::String(self.to_https_url(DEFAULT_HTTPS_FALLBACK_BASE)),
            ),
        ])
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
    host_pubkey: &PublicKey,
    issued_at: u64,
    expires_at: Option<u64>,
) -> Vec<u8> {
    let mut fields = vec![
        ("iat", JsonValue::Number(issued_at as f64)),
        ("m", JsonValue::String(manifold.as_str().into())),
        ("n", JsonValue::String(world_name.to_string())),
        ("pk", JsonValue::String(base64url_encode(host_pubkey))),
        ("r", JsonValue::Number(radius)),
        ("sd", JsonValue::String(world_seed.to_string())),
        ("t", JsonValue::String(ticket.to_string())),
        ("tp", JsonValue::String(base64url_encode(topic_id))),
        ("v", JsonValue::Number(version as f64)),
    ];
    if let Some(exp) = expires_at {
        fields.push(("exp", JsonValue::Number(exp as f64)));
    }
    let mut bytes = b"linkpoint-world-invite-v1:".to_vec();
    bytes.extend_from_slice(obj(fields).to_json_string().as_bytes());
    bytes
}

/// Parses and validates an invite link (`linkpoint://join#...`, `https://...#...`)
/// or a backward-compatible raw `EndpointTicket` (`lpticket1_...`).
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

    // Backward-compatible raw EndpointTicket
    if trimmed.starts_with(RAW_TICKET_PREFIX) {
        let ticket = EndpointTicket::decode(trimmed)?;
        return Ok(JoinInput::RawTicket(ticket));
    }

    // Extract payload from linkpoint://join#<compact>, https://...#<compact>,
    // http://...#<compact>, file://...#<compact>, or raw compact payload.
    // Query-string parameters (?t=, ?p=, ?invite=) are rejected to preserve
    // fragment-only privacy and the single signed `#` wire format.
    let payload_token = if let Some(rest) = trimmed.strip_prefix("linkpoint://") {
        let (host_and_path, frag) = rest.split_once('#').ok_or(InviteError::MissingPayload)?;
        let host = host_and_path.trim_end_matches('/');
        if host != "join" {
            return Err(InviteError::MalformedPayload(format!(
                "expected 'linkpoint://join#<payload>', got host '{host}'"
            )));
        }
        extract_fragment_payload(frag)?
    } else if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("file://"))
    {
        let (_, frag) = rest.split_once('#').ok_or(InviteError::MissingPayload)?;
        extract_fragment_payload(frag)?
    } else if let Some(idx) = trimmed.find("://") {
        return Err(InviteError::UnsupportedScheme(trimmed[..idx].to_string()));
    } else {
        // Also allow pasting just the compact base64url payload directly
        trimmed
    };

    let invite = decode_and_verify_payload(payload_token, now_secs)?;
    Ok(JoinInput::Invite(invite))
}

fn extract_fragment_payload(frag: &str) -> Result<&str, InviteError> {
    let clean = frag
        .strip_prefix("invite=")
        .or_else(|| frag.strip_prefix("p="))
        .unwrap_or(frag)
        .trim();
    if clean.is_empty() {
        return Err(InviteError::MissingPayload);
    }
    Ok(clean)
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

pub fn decode_and_verify_payload(
    compact_b64: &str,
    now_secs: u64,
) -> Result<InvitePayload, InviteError> {
    if compact_b64.len() > MAX_INVITE_PAYLOAD_BYTES {
        return Err(InviteError::PayloadTooLarge {
            max_bytes: MAX_INVITE_PAYLOAD_BYTES,
        });
    }

    let raw_bytes = base64url_decode(compact_b64)
        .map_err(|e| InviteError::MalformedPayload(format!("invalid base64url encoding ({e})")))?;
    if raw_bytes.len() > MAX_INVITE_PAYLOAD_BYTES {
        return Err(InviteError::PayloadTooLarge {
            max_bytes: MAX_INVITE_PAYLOAD_BYTES,
        });
    }
    let json_text = String::from_utf8(raw_bytes)
        .map_err(|_| InviteError::MalformedPayload("payload is not valid UTF-8".into()))?;
    let val = json::parse(&json_text)
        .map_err(|e| InviteError::MalformedPayload(format!("invalid JSON ({e})")))?;

    let version = val
        .get("v")
        .and_then(JsonValue::as_u64)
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
        .and_then(JsonValue::as_str)
        .ok_or_else(|| InviteError::MalformedPayload("missing endpoint ticket 't'".into()))?
        .to_string();
    // Validate the embedded ticket structure before dialing anything
    let decoded_ticket = EndpointTicket::decode(&ticket)?;

    let topic_b64 = val
        .get("tp")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| InviteError::MalformedPayload("missing topic_id 'tp'".into()))?;
    let topic_id: TopicId = base64url_decode(topic_b64)
        .map_err(|_| InviteError::MalformedPayload("invalid topic_id encoding".into()))?
        .try_into()
        .map_err(|_| InviteError::MalformedPayload("topic_id must be 32 bytes".into()))?;

    let world_name = val
        .get("n")
        .and_then(JsonValue::as_str)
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
        .and_then(JsonValue::as_str)
        .ok_or_else(|| InviteError::InvalidMetadata("missing manifold 'm'".into()))?;
    let manifold = ManifoldKind::from_str_loose(manifold_str).ok_or_else(|| {
        InviteError::InvalidMetadata(format!("unknown manifold '{manifold_str}'"))
    })?;

    let radius = val
        .get("r")
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| InviteError::InvalidMetadata("missing radius 'r'".into()))?;
    if !radius.is_finite() || radius < MIN_WORLD_RADIUS_METERS || radius > MAX_WORLD_RADIUS_METERS {
        return Err(InviteError::InvalidMetadata(format!(
            "radius {radius} out of bounds ({MIN_WORLD_RADIUS_METERS}..={MAX_WORLD_RADIUS_METERS})"
        )));
    }

    let seed_str = val
        .get("sd")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| InviteError::InvalidMetadata("missing world_seed 'sd'".into()))?;
    let world_seed = seed_str
        .parse::<u64>()
        .map_err(|_| InviteError::InvalidMetadata("invalid world_seed integer".into()))?;

    let pk_b64 = val
        .get("pk")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| InviteError::MalformedPayload("missing host_pubkey 'pk'".into()))?;
    let host_pubkey: PublicKey = base64url_decode(pk_b64)
        .map_err(|_| InviteError::MalformedPayload("invalid host_pubkey encoding".into()))?
        .try_into()
        .map_err(|_| InviteError::MalformedPayload("host_pubkey must be 32 bytes".into()))?;

    if decoded_ticket.node_id != host_pubkey {
        return Err(InviteError::InvalidSignature);
    }

    let issued_at = val
        .get("iat")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| InviteError::MalformedPayload("missing issued_at 'iat'".into()))?;

    let expires_at = match val.get("exp") {
        None | Some(JsonValue::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| InviteError::MalformedPayload("invalid expires_at 'exp'".into()))?,
        ),
    };

    let sig_b64 = val
        .get("sig")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| InviteError::MalformedPayload("missing signature 'sig'".into()))?;
    let signature: Signature = base64url_decode(sig_b64)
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
    if !verify_signature(&host_pubkey, &signing_bytes, &signature) {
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

    fn sample_world_and_invite(
        ttl: Option<u64>,
    ) -> (Keypair, WorldConfig, EndpointTicket, InvitePayload) {
        let kp = Keypair::generate();
        let world = WorldConfig::new_random("Aether Sphere", ManifoldKind::Sphere, 72.0, kp.public)
            .unwrap();
        let ticket = EndpointTicket {
            node_id: kp.public,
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

        let v99 = base64url_encode(br#"{"v":99}"#);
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

        // Query-string invite URLs without a fragment must be rejected.
        let leaky_https = format!("https://linkpoint.world/join?t={}", bundle.invite_code);
        assert_eq!(
            parse_join_input(&leaky_https).unwrap_err(),
            InviteError::MissingPayload
        );
        let legacy_query_deep = format!("linkpoint://join?t={}", bundle.invite_code);
        assert_eq!(
            parse_join_input(&legacy_query_deep).unwrap_err(),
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
}
