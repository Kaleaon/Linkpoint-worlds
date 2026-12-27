//! Ephemeral in-world text chat (`TAG_CHAT = 0x08`) wire codec, distance channels,
//! direct message framing, control-character sanitization, and per-peer token-bucket
//! rate limiting (`docs/SUBSYSTEM-SPECS.md` §1.4).
//!
//! Chat messages travel strictly over the reliable QUIC stream (`ALPN = b"linkpoint-worlds/1"`)
//! and are NEVER written into `WorldDoc` CRDT.

use std::time::Instant;

use iroh::EndpointId;
use thiserror::Error;

/// Framed QUIC stream tag for ephemeral in-world chat (`docs/SUBSYSTEM-SPECS.md` §1.4).
pub const TAG_CHAT: u8 = 0x08;

/// Current binary wire format version for `TAG_CHAT` payloads.
pub const CHAT_PAYLOAD_VERSION: u8 = 1;

/// Maximum UTF-8 chat body length in bytes (inclusive).
pub const MAX_CHAT_BODY_BYTES: usize = 2048;

/// Maximum number of buffered chat messages in `WorldSession` (drop-oldest backpressure).
pub const CHAT_INBOX_CAPACITY: usize = 256;

/// Proximity range for Whisper channel in meters.
pub const WHISPER_RANGE_METERS: f32 = 10.0;
/// Proximity range for Say channel in meters.
pub const SAY_RANGE_METERS: f32 = 20.0;
/// Proximity range for Shout channel in meters.
pub const SHOUT_RANGE_METERS: f32 = 100.0;

/// Sustained rate limit: 5 messages per 5 seconds (1.0 msg/s).
pub const CHAT_RATE_REFILL_PER_SEC: f64 = 1.0;
/// Token bucket burst capacity: 8 messages.
pub const CHAT_RATE_BURST: f64 = 8.0;

/// Status error returned via `TAG_STATUS` when a chat frame is empty, malformed, or > 2048 bytes.
pub const STATUS_CHAT_INVALID: &str = "chat message invalid or too long";
/// Status error returned via `TAG_STATUS` when a peer exceeds the chat token bucket.
pub const STATUS_CHAT_RATE_LIMITED: &str = "chat rate limited";
/// Status error returned via `TAG_STATUS` when a direct message recipient is not connected.
pub const STATUS_CHAT_RECIPIENT_NOT_FOUND: &str = "chat recipient not found";

/// In-world chat channel / routing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ChatChannel {
    /// Local say (20 m radius).
    Say = 0,
    /// Local whisper (10 m radius).
    Whisper = 1,
    /// Local shout (100 m radius).
    Shout = 2,
    /// Private unicast direct message to a specific `EndpointId`.
    DirectMessage = 3,
}

impl ChatChannel {
    pub fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Say),
            1 => Some(Self::Whisper),
            2 => Some(Self::Shout),
            3 => Some(Self::DirectMessage),
            _ => None,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// Returns the distance radius in meters for proximity channels, or `None` for DMs.
    pub fn range_meters(self) -> Option<f32> {
        match self {
            Self::Whisper => Some(WHISPER_RANGE_METERS),
            Self::Say => Some(SAY_RANGE_METERS),
            Self::Shout => Some(SHOUT_RANGE_METERS),
            Self::DirectMessage => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Say => "Say",
            Self::Whisper => "Whisper",
            Self::Shout => "Shout",
            Self::DirectMessage => "DM",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Say => Self::Whisper,
            Self::Whisper => Self::Shout,
            Self::Shout => Self::DirectMessage,
            Self::DirectMessage => Self::Say,
        }
    }
}

/// Errors returned while validating or decoding `TAG_CHAT` payloads.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ChatError {
    #[error("unsupported chat payload version {0}")]
    UnsupportedVersion(u8),
    #[error("invalid chat channel tag {0}")]
    InvalidChannel(u8),
    #[error("invalid chat payload framing")]
    InvalidFraming,
    #[error("invalid recipient endpoint id")]
    InvalidRecipient,
    #[error("invalid sender endpoint id")]
    InvalidSender,
    #[error("chat body must be valid UTF-8")]
    InvalidUtf8,
    #[error("chat body is empty after sanitization")]
    EmptyBody,
    #[error("chat body exceeds maximum length of {MAX_CHAT_BODY_BYTES} bytes")]
    BodyTooLong,
}

/// Client -> Host `TAG_CHAT` request payload.
///
/// Never carries a sender ID; the host always stamps `conn.remote_id()` (D5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatRequest {
    pub channel: ChatChannel,
    pub recipient: Option<EndpointId>,
    pub body: String,
}

/// Host -> Peer `TAG_CHAT` delivery payload with host-stamped sender and UTC timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub channel: ChatChannel,
    pub sender: EndpointId,
    pub recipient: Option<EndpointId>,
    pub timestamp_ms: u64,
    pub text: String,
}

/// Sanitizes a chat body:
/// - Rejects raw bodies longer than [`MAX_CHAT_BODY_BYTES`].
/// - Strips all Unicode control characters except `\n`.
/// - Rejects bodies that are empty or whitespace-only after sanitization.
pub fn sanitize_chat_body(raw: &str) -> Result<String, ChatError> {
    if raw.len() > MAX_CHAT_BODY_BYTES {
        return Err(ChatError::BodyTooLong);
    }
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() || c == '\n')
        .collect();
    if cleaned.trim().is_empty() {
        return Err(ChatError::EmptyBody);
    }
    if cleaned.len() > MAX_CHAT_BODY_BYTES {
        return Err(ChatError::BodyTooLong);
    }
    Ok(cleaned)
}

/// Validates channel/recipient consistency: `DirectMessage` requires `Some(recipient)`,
/// whereas proximity channels (`Say`, `Whisper`, `Shout`) must have `None`.
fn validate_channel_recipient(
    channel: ChatChannel,
    recipient: Option<EndpointId>,
) -> Result<(), ChatError> {
    match (channel, recipient) {
        (ChatChannel::DirectMessage, Some(_)) => Ok(()),
        (ChatChannel::DirectMessage, None) => Err(ChatError::InvalidRecipient),
        (_, Some(_)) => Err(ChatError::InvalidRecipient),
        (_, None) => Ok(()),
    }
}

/// Encodes a client -> host `TAG_CHAT` request payload:
///
/// ```text
/// [version: u8 = 1]
/// [channel: u8]
/// [has_recipient: u8 (0 | 1)]
/// [recipient_id: [u8; 32]]  // only when has_recipient == 1
/// [body_len: u16 LE]
/// [body: UTF-8 bytes]
/// ```
pub fn encode_chat_request(
    channel: ChatChannel,
    recipient: Option<EndpointId>,
    body: &str,
) -> Result<Vec<u8>, ChatError> {
    validate_channel_recipient(channel, recipient)?;
    let sanitized = sanitize_chat_body(body)?;
    let body_bytes = sanitized.as_bytes();
    let body_len = u16::try_from(body_bytes.len()).map_err(|_| ChatError::BodyTooLong)?;

    let extra = if recipient.is_some() { 32 } else { 0 };
    let mut out = Vec::with_capacity(5 + extra + body_bytes.len());
    out.push(CHAT_PAYLOAD_VERSION);
    out.push(channel.as_u8());
    if let Some(rcpt) = recipient {
        out.push(1);
        out.extend_from_slice(rcpt.as_bytes());
    } else {
        out.push(0);
    }
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(body_bytes);
    Ok(out)
}

/// Decodes and validates a client -> host `TAG_CHAT` request payload.
pub fn decode_chat_request(bytes: &[u8]) -> Result<ChatRequest, ChatError> {
    if bytes.len() < 5 {
        return Err(ChatError::InvalidFraming);
    }
    let version = bytes[0];
    if version != CHAT_PAYLOAD_VERSION {
        return Err(ChatError::UnsupportedVersion(version));
    }
    let channel = ChatChannel::from_u8(bytes[1]).ok_or(ChatError::InvalidChannel(bytes[1]))?;
    let has_recipient = bytes[2];
    let mut offset = 3usize;

    let recipient = match has_recipient {
        0 => None,
        1 => {
            if bytes.len() < offset + 32 + 2 {
                return Err(ChatError::InvalidFraming);
            }
            let raw: [u8; 32] = bytes[offset..offset + 32]
                .try_into()
                .map_err(|_| ChatError::InvalidRecipient)?;
            let id = EndpointId::from_bytes(&raw).map_err(|_| ChatError::InvalidRecipient)?;
            offset += 32;
            Some(id)
        }
        _ => return Err(ChatError::InvalidFraming),
    };
    validate_channel_recipient(channel, recipient)?;

    if bytes.len() < offset + 2 {
        return Err(ChatError::InvalidFraming);
    }
    let body_len = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]) as usize;
    offset += 2;

    if body_len > MAX_CHAT_BODY_BYTES {
        return Err(ChatError::BodyTooLong);
    }
    if bytes.len() != offset + body_len {
        return Err(ChatError::InvalidFraming);
    }
    let raw_body = std::str::from_utf8(&bytes[offset..]).map_err(|_| ChatError::InvalidUtf8)?;
    let body = sanitize_chat_body(raw_body)?;

    Ok(ChatRequest {
        channel,
        recipient,
        body,
    })
}

/// Encodes a host -> peer `TAG_CHAT` delivery payload:
///
/// ```text
/// [version: u8 = 1]
/// [channel: u8]
/// [sender_id: [u8; 32]]     // host-stamped from conn.remote_id()
/// [has_recipient: u8 (0 | 1)]
/// [recipient_id: [u8; 32]]  // only when has_recipient == 1
/// [timestamp_ms: u64 LE]    // host UTC epoch milliseconds
/// [body_len: u16 LE]
/// [body: UTF-8 bytes]
/// ```
pub fn encode_chat_delivery(msg: &ChatMessage) -> Result<Vec<u8>, ChatError> {
    validate_channel_recipient(msg.channel, msg.recipient)?;
    let sanitized = sanitize_chat_body(&msg.text)?;
    let body_bytes = sanitized.as_bytes();
    let body_len = u16::try_from(body_bytes.len()).map_err(|_| ChatError::BodyTooLong)?;

    let extra = if msg.recipient.is_some() { 32 } else { 0 };
    let mut out = Vec::with_capacity(45 + extra + body_bytes.len());
    out.push(CHAT_PAYLOAD_VERSION);
    out.push(msg.channel.as_u8());
    out.extend_from_slice(msg.sender.as_bytes());
    if let Some(rcpt) = msg.recipient {
        out.push(1);
        out.extend_from_slice(rcpt.as_bytes());
    } else {
        out.push(0);
    }
    out.extend_from_slice(&msg.timestamp_ms.to_le_bytes());
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(body_bytes);
    Ok(out)
}

/// Decodes a host -> peer `TAG_CHAT` delivery payload.
pub fn decode_chat_delivery(bytes: &[u8]) -> Result<ChatMessage, ChatError> {
    if bytes.len() < 45 {
        return Err(ChatError::InvalidFraming);
    }
    let version = bytes[0];
    if version != CHAT_PAYLOAD_VERSION {
        return Err(ChatError::UnsupportedVersion(version));
    }
    let channel = ChatChannel::from_u8(bytes[1]).ok_or(ChatError::InvalidChannel(bytes[1]))?;
    let sender_raw: [u8; 32] = bytes[2..34]
        .try_into()
        .map_err(|_| ChatError::InvalidSender)?;
    let sender = EndpointId::from_bytes(&sender_raw).map_err(|_| ChatError::InvalidSender)?;

    let has_recipient = bytes[34];
    let mut offset = 35usize;
    let recipient = match has_recipient {
        0 => None,
        1 => {
            if bytes.len() < offset + 32 + 10 {
                return Err(ChatError::InvalidFraming);
            }
            let raw: [u8; 32] = bytes[offset..offset + 32]
                .try_into()
                .map_err(|_| ChatError::InvalidRecipient)?;
            let id = EndpointId::from_bytes(&raw).map_err(|_| ChatError::InvalidRecipient)?;
            offset += 32;
            Some(id)
        }
        _ => return Err(ChatError::InvalidFraming),
    };
    validate_channel_recipient(channel, recipient)?;

    if bytes.len() < offset + 10 {
        return Err(ChatError::InvalidFraming);
    }
    let timestamp_ms = u64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .map_err(|_| ChatError::InvalidFraming)?,
    );
    offset += 8;
    let body_len = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]) as usize;
    offset += 2;

    if body_len > MAX_CHAT_BODY_BYTES {
        return Err(ChatError::BodyTooLong);
    }
    if bytes.len() != offset + body_len {
        return Err(ChatError::InvalidFraming);
    }
    let raw_body = std::str::from_utf8(&bytes[offset..]).map_err(|_| ChatError::InvalidUtf8)?;
    let text = sanitize_chat_body(raw_body)?;

    Ok(ChatMessage {
        channel,
        sender,
        recipient,
        timestamp_ms,
        text,
    })
}

/// Returns `true` if a proximity chat message on `channel` should be delivered between
/// `sender_pos` and `target_pos`.
///
/// If either peer has not yet reported an avatar position (`None`), they are treated as
/// co-located at spawn so newly joined peers can immediately exchange local chat.
pub fn within_chat_range(
    channel: ChatChannel,
    sender_pos: Option<[f32; 3]>,
    target_pos: Option<[f32; 3]>,
) -> bool {
    let Some(range) = channel.range_meters() else {
        return false;
    };
    let (Some(a), Some(b)) = (sender_pos, target_pos) else {
        return true;
    };
    let dx = (a[0] as f64) - (b[0] as f64);
    let dy = (a[1] as f64) - (b[1] as f64);
    let dz = (a[2] as f64) - (b[2] as f64);
    let dist_sq = dx * dx + dy * dy + dz * dz;
    let range_f64 = range as f64;
    dist_sq.is_finite() && dist_sq <= range_f64 * range_f64
}

/// Per-peer token bucket rate limiter (`5 messages / 5 s`, burst `8`).
#[derive(Debug, Clone)]
pub struct ChatRateLimiter {
    tokens: f64,
    burst: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl Default for ChatRateLimiter {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

impl ChatRateLimiter {
    pub fn new(now: Instant) -> Self {
        Self {
            tokens: CHAT_RATE_BURST,
            burst: CHAT_RATE_BURST,
            refill_per_sec: CHAT_RATE_REFILL_PER_SEC,
            last_refill: now,
        }
    }

    /// Attempts to consume 1 message token at `now`. Returns `true` if allowed,
    /// `false` if the peer is rate-limited.
    pub fn try_acquire(&mut self, now: Instant) -> bool {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.burst);
            self.last_refill = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use iroh::SecretKey;

    use super::*;

    fn test_peer(seed: u8) -> EndpointId {
        SecretKey::from_bytes(&[seed; 32]).public()
    }

    #[test]
    fn request_and_delivery_round_trip_all_channels() {
        let sender = test_peer(1);
        let recipient = test_peer(2);

        for channel in [ChatChannel::Say, ChatChannel::Whisper, ChatChannel::Shout] {
            let encoded = encode_chat_request(channel, None, "hello\nworld").unwrap();
            let decoded = decode_chat_request(&encoded).unwrap();
            assert_eq!(decoded.channel, channel);
            assert_eq!(decoded.recipient, None);
            assert_eq!(decoded.body, "hello\nworld");

            let msg = ChatMessage {
                channel,
                sender,
                recipient: None,
                timestamp_ms: 1_700_000_000_000,
                text: decoded.body,
            };
            let wire = encode_chat_delivery(&msg).unwrap();
            let parsed = decode_chat_delivery(&wire).unwrap();
            assert_eq!(parsed, msg);
        }

        let dm_req = encode_chat_request(ChatChannel::DirectMessage, Some(recipient), "psst")
            .expect("encode DM");
        let parsed_req = decode_chat_request(&dm_req).expect("decode DM");
        assert_eq!(parsed_req.channel, ChatChannel::DirectMessage);
        assert_eq!(parsed_req.recipient, Some(recipient));
        assert_eq!(parsed_req.body, "psst");

        let dm_msg = ChatMessage {
            channel: ChatChannel::DirectMessage,
            sender,
            recipient: Some(recipient),
            timestamp_ms: 1_700_000_000_123,
            text: "psst".into(),
        };
        let wire = encode_chat_delivery(&dm_msg).expect("encode DM delivery");
        assert_eq!(
            decode_chat_delivery(&wire).expect("decode DM delivery"),
            dm_msg
        );
    }

    #[test]
    fn sanitization_strips_controls_keeps_newline_and_rejects_empty_or_oversized() {
        assert_eq!(
            sanitize_chat_body("hi\x00\x07\x1b\nthere\r!").unwrap(),
            "hi\nthere!"
        );
        assert_eq!(sanitize_chat_body(""), Err(ChatError::EmptyBody));
        assert_eq!(sanitize_chat_body("\x00\x07\r"), Err(ChatError::EmptyBody));
        assert_eq!(sanitize_chat_body("   \n  "), Err(ChatError::EmptyBody));
        assert_eq!(
            sanitize_chat_body(&"a".repeat(MAX_CHAT_BODY_BYTES))
                .unwrap()
                .len(),
            MAX_CHAT_BODY_BYTES
        );
        assert_eq!(
            sanitize_chat_body(&"a".repeat(MAX_CHAT_BODY_BYTES + 1)),
            Err(ChatError::BodyTooLong)
        );
    }

    #[test]
    fn distance_filtering_enforces_whisper_say_shout_radii() {
        let origin = Some([0.0, 0.0, 0.0]);
        assert!(within_chat_range(
            ChatChannel::Whisper,
            origin,
            Some([10.0, 0.0, 0.0])
        ));
        assert!(!within_chat_range(
            ChatChannel::Whisper,
            origin,
            Some([10.1, 0.0, 0.0])
        ));

        assert!(within_chat_range(
            ChatChannel::Say,
            origin,
            Some([20.0, 0.0, 0.0])
        ));
        assert!(!within_chat_range(
            ChatChannel::Say,
            origin,
            Some([20.1, 0.0, 0.0])
        ));

        assert!(within_chat_range(
            ChatChannel::Shout,
            origin,
            Some([100.0, 0.0, 0.0])
        ));
        assert!(!within_chat_range(
            ChatChannel::Shout,
            origin,
            Some([100.1, 0.0, 0.0])
        ));

        assert!(!within_chat_range(
            ChatChannel::DirectMessage,
            origin,
            origin
        ));
    }

    #[test]
    fn rate_limiter_allows_burst_8_and_refills_5_per_5s() {
        let t0 = Instant::now();
        let mut limiter = ChatRateLimiter::new(t0);
        for _ in 0..8 {
            assert!(limiter.try_acquire(t0));
        }
        assert!(!limiter.try_acquire(t0));

        // After 500ms, only 0.5 tokens refilled -> still rejected.
        assert!(!limiter.try_acquire(t0 + Duration::from_millis(500)));

        // After 5 seconds, 5 tokens refilled -> 5 messages allowed, 6th rejected.
        let t5 = t0 + Duration::from_secs(5);
        for _ in 0..5 {
            assert!(limiter.try_acquire(t5));
        }
        assert!(!limiter.try_acquire(t5));
    }
}
