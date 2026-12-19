//! Compact deep-link invite packaging, HTTPS fragment URLs, QR rendering,
//! and plain-language invite error handling.
//!
//! Security & privacy invariants:
//! - HTTPS invite URLs place the encoded payload strictly in the URL fragment
//!   (`#t=...`), never in the path or query string, so static redirect hosts
//!   never observe or log peer addresses.
//! - User-facing labels and error messages use plain language and never expose
//!   protocol jargon (`EndpointTicket`, `ALPN`, `TopicId`).

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use qrcode::render::svg;
use qrcode::QrCode;
use serde::{Deserialize, Serialize};

/// Ed25519 signed invite links re-exported under canonical `invite::signed`.
pub mod signed {
    pub use crate::signed_invite::*;
}

pub const INVITE_SCHEMA_VERSION: u8 = 1;
pub const DEEP_LINK_SCHEME: &str = crate::signed_invite::CUSTOM_URI_SCHEME;
pub const DEEP_LINK_HOST: &str = "join";
pub const DEFAULT_HTTPS_REDIRECT_BASE: &str = crate::signed_invite::DEFAULT_HTTPS_FALLBACK_BASE;

/// Underlying P2P session mode packaged inside an invite.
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

/// Compact invite payload encoded into `linkpoint://join` and HTTPS `#fragment` links.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitePayload {
    pub v: u8,
    pub mode: SessionMode,
    /// Raw iroh `EndpointTicket` string (kept hidden unless the user opens the advanced toggle).
    pub ticket: String,
    /// Optional `iroh-gossip` `TopicId` (required when `mode == SessionMode::GossipSwarm`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<String>,
    pub world_name: String,
    pub host_name: String,
    /// Optional Unix timestamp (seconds) after which this invite is considered expired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// Suggested user recovery action shown alongside a plain-language invite error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteRecoveryAction {
    Retry,
    PasteInviteCode,
}

/// Plain-language invite and connection error states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteError {
    InvalidLink,
    ExpiredHost,
    OfflinePeer,
    UnsupportedVersion(u8),
    MissingGroupChannel,
    QrGenerationFailed,
}

impl InviteError {
    /// Plain-language message suitable for direct display in onboarding UI.
    /// Guaranteed never to contain `EndpointTicket`, `ALPN`, or `TopicId`.
    pub fn plain_language_message(&self) -> &'static str {
        match self {
            InviteError::InvalidLink => {
                "This invite link doesn't look right. Ask your friend to send a fresh invite link or paste the invite code below."
            }
            InviteError::ExpiredHost => {
                "This invite has expired because the host's session ended. Ask your friend for a new invite link."
            }
            InviteError::OfflinePeer => {
                "We couldn't reach your friend's world right now. Make sure they are still online and try again."
            }
            InviteError::UnsupportedVersion(_) => {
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
            InviteError::InvalidLink
            | InviteError::ExpiredHost
            | InviteError::UnsupportedVersion(_)
            | InviteError::MissingGroupChannel
            | InviteError::QrGenerationFailed => InviteRecoveryAction::PasteInviteCode,
        }
    }
}

impl std::fmt::Display for InviteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.plain_language_message())
    }
}

impl std::error::Error for InviteError {}

/// Complete invite bundle produced by the host flow for the "Invite Friends" panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteBundle {
    pub payload: InvitePayload,
    /// Compact URL-safe invite code suitable for copy/paste fallback.
    pub invite_code: String,
    /// Native OS deep link (`linkpoint://join?t=...`).
    pub deep_link: String,
    /// Privacy-preserving HTTPS redirect link with payload strictly in `#t=...` fragment.
    pub https_fragment_url: String,
    /// Scannable SVG QR code encoding the HTTPS fragment URL.
    pub qr_svg: String,
}

impl InvitePayload {
    /// Creates a validated 1-to-1 invite payload.
    pub fn new_direct(
        world_name: impl Into<String>,
        host_name: impl Into<String>,
        endpoint_ticket: impl Into<String>,
        expires_at: Option<u64>,
    ) -> Self {
        Self {
            v: INVITE_SCHEMA_VERSION,
            mode: SessionMode::Direct,
            ticket: endpoint_ticket.into(),
            topic_id: None,
            world_name: world_name.into(),
            host_name: host_name.into(),
            expires_at,
        }
    }

    /// Creates a validated multi-peer `iroh-gossip` swarm invite payload.
    pub fn new_gossip_swarm(
        world_name: impl Into<String>,
        host_name: impl Into<String>,
        endpoint_ticket: impl Into<String>,
        topic_id: impl Into<String>,
        expires_at: Option<u64>,
    ) -> Self {
        Self {
            v: INVITE_SCHEMA_VERSION,
            mode: SessionMode::GossipSwarm,
            ticket: endpoint_ticket.into(),
            topic_id: Some(topic_id.into()),
            world_name: world_name.into(),
            host_name: host_name.into(),
            expires_at,
        }
    }

    /// Validates structural invariants (non-empty ticket, topic present for swarm, etc.).
    pub fn validate(&self) -> Result<(), InviteError> {
        if self.v != INVITE_SCHEMA_VERSION {
            return Err(InviteError::UnsupportedVersion(self.v));
        }
        if self.ticket.trim().is_empty() || self.world_name.trim().is_empty() {
            return Err(InviteError::InvalidLink);
        }
        if self.mode == SessionMode::GossipSwarm {
            match &self.topic_id {
                Some(t) if !t.trim().is_empty() => {}
                _ => return Err(InviteError::MissingGroupChannel),
            }
        }
        Ok(())
    }

    /// Encodes the payload as a compact URL-safe Base64 token.
    pub fn encode_compact(&self) -> Result<String, InviteError> {
        self.validate()?;
        let json = serde_json::to_vec(self).map_err(|_| InviteError::InvalidLink)?;
        Ok(URL_SAFE_NO_PAD.encode(json))
    }

    /// Decodes a compact URL-safe Base64 token into a validated `InvitePayload`.
    pub fn decode_compact(token: &str) -> Result<Self, InviteError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(InviteError::InvalidLink);
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(trimmed)
            .map_err(|_| InviteError::InvalidLink)?;
        let payload: InvitePayload =
            serde_json::from_slice(&bytes).map_err(|_| InviteError::InvalidLink)?;
        payload.validate()?;
        Ok(payload)
    }

    /// Formats the invite as a canonical OS deep link (`linkpoint://join#<compact>`).
    pub fn to_deep_link(&self) -> Result<String, InviteError> {
        let token = self.encode_compact()?;
        Ok(format!("{DEEP_LINK_SCHEME}://{DEEP_LINK_HOST}#{token}"))
    }

    /// Formats the invite as a privacy-preserving HTTPS URL with the encoded
    /// payload placed strictly in the URL fragment (`#<compact>`).
    ///
    /// Any query string or existing fragment on `redirect_base` is stripped so
    /// the encoded ticket can never leak to server access logs.
    pub fn to_https_fragment_url(&self, redirect_base: &str) -> Result<String, InviteError> {
        let token = self.encode_compact()?;
        let clean_base = redirect_base
            .split('#')
            .next()
            .unwrap_or(DEFAULT_HTTPS_REDIRECT_BASE)
            .split('?')
            .next()
            .unwrap_or(DEFAULT_HTTPS_REDIRECT_BASE)
            .trim();
        if !clean_base.starts_with("https://") {
            return Err(InviteError::InvalidLink);
        }
        Ok(format!("{clean_base}#{token}"))
    }

    /// Packages the full `InviteBundle` (deep link, HTTPS fragment URL, QR SVG).
    pub fn build_bundle(&self, redirect_base: &str) -> Result<InviteBundle, InviteError> {
        let invite_code = self.encode_compact()?;
        let deep_link = self.to_deep_link()?;
        let https_fragment_url = self.to_https_fragment_url(redirect_base)?;
        let qr_svg = render_qr_svg(&https_fragment_url)?;
        Ok(InviteBundle {
            payload: self.clone(),
            invite_code,
            deep_link,
            https_fragment_url,
            qr_svg,
        })
    }
}

/// Parses any user-supplied invite input:
/// - canonical signed `linkpoint://join#<payload>` or `https://linkpoint.world/join#<payload>`
/// - legacy `linkpoint://join?t=<token>` or `https://.../#t=<token>`
/// - legacy `linkpoint://world/join?v=1&ticket=...`
/// - raw compact invite code `<token>`
///
/// Delegates to `signed_invite::parse_join_input_at` for signed and legacy Android
/// formats, and checks expiration against `now_unix` (Unix timestamp in seconds).
pub fn parse_invite_input(input: &str, now_unix: u64) -> Result<InvitePayload, InviteError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(InviteError::InvalidLink);
    }

    // First, try the canonical signed/unified parser so signed invites and
    // legacy `linkpoint://world/join?...` links work seamlessly here too.
    match crate::signed_invite::parse_join_input_at(trimmed, now_unix) {
        Ok(crate::signed_invite::JoinInput::Invite(signed)) => {
            return Ok(InvitePayload {
                v: INVITE_SCHEMA_VERSION,
                mode: SessionMode::GossipSwarm,
                ticket: signed.ticket,
                topic_id: Some(hex::encode(signed.topic_id)),
                world_name: signed.world_name,
                host_name: hex::encode(&signed.host_pubkey[..8]),
                expires_at: signed.expires_at,
            });
        }
        Ok(crate::signed_invite::JoinInput::LegacyInvite(legacy))
            if legacy.legacy_format == "linkpoint://world/join?" =>
        {
            return Ok(InvitePayload {
                v: INVITE_SCHEMA_VERSION,
                mode: SessionMode::Direct,
                ticket: legacy.ticket,
                topic_id: legacy.topic_id,
                world_name: legacy.world_name,
                host_name: legacy.host_name.unwrap_or_else(|| "Host".into()),
                expires_at: legacy.expires_at,
            });
        }
        Err(crate::signed_invite::InviteError::Expired { .. }) => {
            return Err(InviteError::ExpiredHost);
        }
        _ => {}
    }

    let token = if let Some(rest) = trimmed.strip_prefix("linkpoint://") {
        if let Some((host_and_path, fragment)) = rest.split_once('#') {
            let host = host_and_path.trim_end_matches('/');
            if host != DEEP_LINK_HOST {
                return Err(InviteError::InvalidLink);
            }
            if let Some(t) = extract_param(fragment, "t") {
                t
            } else {
                fragment.trim()
            }
        } else if let Some((host_and_path, query)) = rest.split_once('?') {
            let host = host_and_path.trim_end_matches('/');
            if host != DEEP_LINK_HOST {
                return Err(InviteError::InvalidLink);
            }
            extract_param(query, "t").ok_or(InviteError::InvalidLink)?
        } else {
            return Err(InviteError::InvalidLink);
        }
    } else if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        // Strictly read from the URL fragment (#...) — never accept tickets in query strings.
        let (_, fragment) = trimmed.split_once('#').ok_or(InviteError::InvalidLink)?;
        if let Some(t) = extract_param(fragment, "t") {
            t
        } else {
            fragment.trim()
        }
    } else {
        trimmed
    };

    let payload = InvitePayload::decode_compact(token)?;
    if let Some(exp) = payload.expires_at {
        if now_unix > exp {
            return Err(InviteError::ExpiredHost);
        }
    }
    Ok(payload)
}

fn extract_param<'a>(params: &'a str, key: &str) -> Option<&'a str> {
    for pair in params.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key && !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_and_swarm_roundtrip_and_fragment_privacy() {
        let direct = InvitePayload::new_direct(
            "Nova's Planet",
            "Nova",
            "node_ticket_direct_abc123",
            Some(2_000_000_000),
        );
        let bundle = direct.build_bundle(DEFAULT_HTTPS_REDIRECT_BASE).unwrap();

        // Fragment-only guarantee: no query string before '#'
        let (before_hash, after_hash) = bundle.https_fragment_url.split_once('#').unwrap();
        assert_eq!(before_hash, "https://linkpoint.world/join");
        assert!(!before_hash.contains('?'));
        assert!(!before_hash.contains(&bundle.invite_code));
        assert_eq!(after_hash, bundle.invite_code);
        assert!(bundle.deep_link.starts_with("linkpoint://join#"));
        assert!(bundle.qr_svg.contains("<svg"));

        let parsed_deep = parse_invite_input(&bundle.deep_link, 1_900_000_000).unwrap();
        let parsed_https = parse_invite_input(&bundle.https_fragment_url, 1_900_000_000).unwrap();
        assert_eq!(parsed_deep, direct);
        assert_eq!(parsed_https, direct);

        // Legacy linkpoint://join?t= and linkpoint://world/join? also parse
        let legacy_query = format!("linkpoint://join?t={}", bundle.invite_code);
        assert_eq!(
            parse_invite_input(&legacy_query, 1_900_000_000).unwrap(),
            direct
        );

        let legacy_android =
            "linkpoint://world/join?v=1&ticket=node_ticket_direct_abc123&world_id=w1&manifold=sphere&name=Nova%27s%20Planet";
        let parsed_android = parse_invite_input(legacy_android, 1_900_000_000).unwrap();
        assert_eq!(parsed_android.world_name, "Nova's Planet");
        assert_eq!(parsed_android.ticket, "node_ticket_direct_abc123");

        let swarm = InvitePayload::new_gossip_swarm(
            "Starlight Commons",
            "Nova",
            "node_ticket_swarm_xyz789",
            "topic_9f8e7d6c",
            Some(2_000_000_000),
        );
        let swarm_bundle = swarm.build_bundle(DEFAULT_HTTPS_REDIRECT_BASE).unwrap();
        let parsed_swarm =
            parse_invite_input(&swarm_bundle.https_fragment_url, 1_900_000_000).unwrap();
        assert_eq!(parsed_swarm, swarm);
        assert_eq!(parsed_swarm.mode, SessionMode::GossipSwarm);
        assert_eq!(parsed_swarm.topic_id.as_deref(), Some("topic_9f8e7d6c"));
    }

    #[test]
    fn https_query_ticket_without_fragment_is_rejected() {
        let payload = InvitePayload::new_direct("Planet", "Host", "ticket123", None);
        let code = payload.encode_compact().unwrap();
        let leaky_url = format!("https://join.linkpoint.worlds/?t={code}");
        assert_eq!(
            parse_invite_input(&leaky_url, 1000),
            Err(InviteError::InvalidLink)
        );
    }

    #[test]
    fn expired_invite_returns_plain_language_error() {
        let payload = InvitePayload::new_direct("Planet", "Host", "ticket123", Some(1000));
        let link = payload.to_deep_link().unwrap();
        let err = parse_invite_input(&link, 1001).unwrap_err();
        assert_eq!(err, InviteError::ExpiredHost);
        assert_eq!(
            err.suggested_action(),
            InviteRecoveryAction::PasteInviteCode
        );
    }

    #[test]
    fn error_messages_contain_zero_protocol_jargon() {
        let errors = [
            InviteError::InvalidLink,
            InviteError::ExpiredHost,
            InviteError::OfflinePeer,
            InviteError::UnsupportedVersion(99),
            InviteError::MissingGroupChannel,
            InviteError::QrGenerationFailed,
        ];
        for err in errors {
            let msg = err.plain_language_message();
            assert!(!msg.contains("EndpointTicket"), "jargon leaked: {msg}");
            assert!(!msg.contains("ALPN"), "jargon leaked: {msg}");
            assert!(!msg.contains("TopicId"), "jargon leaked: {msg}");
        }
    }
}
