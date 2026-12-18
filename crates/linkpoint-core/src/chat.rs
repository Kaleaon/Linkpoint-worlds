//! Ephemeral in-world text chat (`TAG_CHAT = 0x08`) wire codec, bounded 256-entry inbox,
//! and typing-indicator state shared by `linkpoint-uniffi` (Android/Kotlin) and
//! `linkpoint-gdext` (Godot 4).
//!
//! Uses the exact same binary wire layout as `worlds-core::chat` (`ALPN = b"linkpoint-worlds/1"`).

use std::collections::{HashSet, VecDeque};
use std::str::FromStr;

use thiserror::Error;
use worlds_core::iroh::EndpointId;

/// Framed QUIC stream tag for ephemeral in-world chat (`docs/SUBSYSTEM-SPECS.md` §1.4).
pub const TAG_CHAT: u8 = 0x08;

/// Binary wire format version for `TAG_CHAT` payloads.
pub const CHAT_PAYLOAD_VERSION: u8 = 1;

/// Maximum UTF-8 chat body length in bytes (inclusive).
pub const MAX_CHAT_BODY_BYTES: usize = 2048;

/// Maximum number of buffered chat messages (drop-oldest backpressure).
pub const CHAT_INBOX_CAPACITY: usize = 256;

/// Avatar datagram flag bit matching `worlds_core::datagram::AvatarFlags::TYPING`.
pub const AVATAR_FLAG_TYPING: u32 = 1 << 2;

/// In-world chat channel / routing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ChatChannel {
    Say = 0,
    Whisper = 1,
    Shout = 2,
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

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "say" => Some(Self::Say),
            "whisper" => Some(Self::Whisper),
            "shout" => Some(Self::Shout),
            "dm" | "direct" | "direct_message" | "directmessage" => Some(Self::DirectMessage),
            _ => None,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Say => "say",
            Self::Whisper => "whisper",
            Self::Shout => "shout",
            Self::DirectMessage => "dm",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ChatError {
    #[error("unsupported chat payload version {0}")]
    UnsupportedVersion(u8),
    #[error("invalid chat channel {0}")]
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

/// Host-delivered `TAG_CHAT` message with host-stamped sender `EndpointId` and UTC timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub channel: ChatChannel,
    pub sender: EndpointId,
    pub recipient: Option<EndpointId>,
    pub timestamp_ms: u64,
    pub text: String,
}

/// Strips Unicode control characters except `\n` and enforces `1..=2048` bytes.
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

fn validate_channel_recipient(
    channel: ChatChannel,
    recipient: Option<EndpointId>,
) -> Result<(), ChatError> {
    match (channel, recipient) {
        (ChatChannel::DirectMessage, Some(_)) | (_, None)
            if channel != ChatChannel::DirectMessage || recipient.is_some() =>
        {
            Ok(())
        }
        _ => Err(ChatError::InvalidRecipient),
    }
}

/// Encodes a client -> host `TAG_CHAT` request payload matching `worlds-core::chat`.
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

/// Encodes a host -> peer `TAG_CHAT` delivery payload matching `worlds-core::chat`.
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

/// Decodes a host -> peer `TAG_CHAT` delivery payload matching `worlds-core::chat`.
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

/// Non-blocking client-side chat inbox, outbox, mute filter, and typing state
/// designed for render-thread FFI polling (UniFFI / GDExtension).
#[derive(Debug, Default)]
pub struct ChatSessionState {
    inbox: VecDeque<ChatMessage>,
    outbox: VecDeque<Vec<u8>>,
    muted_peers: HashSet<String>,
    local_typing: bool,
    typing_peers: HashSet<String>,
}

impl ChatSessionState {
    pub fn new() -> Self {
        Self {
            inbox: VecDeque::with_capacity(CHAT_INBOX_CAPACITY),
            outbox: VecDeque::with_capacity(CHAT_INBOX_CAPACITY),
            muted_peers: HashSet::new(),
            local_typing: false,
            typing_peers: HashSet::new(),
        }
    }

    /// Validates, sanitizes, and encodes an outbound `TAG_CHAT` request payload.
    /// Queues the encoded payload in the bounded outbox and returns it for immediate transmission.
    pub fn send_chat(
        &mut self,
        channel: ChatChannel,
        recipient_id: Option<&str>,
        body: &str,
    ) -> Result<Vec<u8>, ChatError> {
        let recipient = match recipient_id {
            Some(s) if !s.trim().is_empty() => {
                Some(EndpointId::from_str(s.trim()).map_err(|_| ChatError::InvalidRecipient)?)
            }
            _ => None,
        };
        let payload = encode_chat_request(channel, recipient, body)?;
        if self.outbox.len() >= CHAT_INBOX_CAPACITY {
            self.outbox.pop_front();
        }
        self.outbox.push_back(payload.clone());
        Ok(payload)
    }

    /// Decodes a host-stamped `TAG_CHAT` delivery payload and inserts it into the
    /// 256-entry drop-oldest inbox unless the sender is muted/blocked.
    pub fn ingest_chat_frame(&mut self, bytes: &[u8]) -> Result<bool, ChatError> {
        let msg = decode_chat_delivery(bytes)?;
        if self.muted_peers.contains(&msg.sender.to_string()) {
            return Ok(false);
        }
        if self.inbox.len() >= CHAT_INBOX_CAPACITY {
            self.inbox.pop_front();
        }
        self.inbox.push_back(msg);
        Ok(true)
    }

    /// Non-blocking drain of all buffered inbound chat messages.
    pub fn drain_chat(&mut self) -> Vec<ChatMessage> {
        self.inbox.drain(..).collect()
    }

    /// Non-blocking drain of queued outbound `TAG_CHAT` payloads.
    pub fn drain_outbox(&mut self) -> Vec<Vec<u8>> {
        self.outbox.drain(..).collect()
    }

    pub fn set_peer_muted(&mut self, peer_id: &str, muted: bool) {
        if muted {
            self.muted_peers.insert(peer_id.to_string());
        } else {
            self.muted_peers.remove(peer_id);
        }
    }

    pub fn set_typing(&mut self, typing: bool) {
        self.local_typing = typing;
    }

    pub fn is_typing(&self) -> bool {
        self.local_typing
    }

    /// Returns the avatar flag bitmask reflecting local typing state (`AVATAR_FLAG_TYPING`).
    pub fn avatar_flags(&self) -> u32 {
        if self.local_typing {
            AVATAR_FLAG_TYPING
        } else {
            0
        }
    }

    pub fn set_peer_typing(&mut self, peer_id: &str, typing: bool) {
        if typing {
            self.typing_peers.insert(peer_id.to_string());
        } else {
            self.typing_peers.remove(peer_id);
        }
    }

    pub fn typing_peers(&self) -> Vec<String> {
        let mut peers: Vec<String> = self.typing_peers.iter().cloned().collect();
        peers.sort();
        peers
    }
}

#[cfg(test)]
mod tests {
    use worlds_core::iroh::SecretKey;

    use super::*;

    #[test]
    fn chat_session_state_send_ingest_mute_and_typing() {
        let sender = SecretKey::from_bytes(&[7u8; 32]).public();
        let recipient = SecretKey::from_bytes(&[8u8; 32]).public();

        let mut state = ChatSessionState::new();
        assert!(!state.is_typing());
        assert_eq!(state.avatar_flags(), 0);
        state.set_typing(true);
        assert!(state.is_typing());
        assert_eq!(state.avatar_flags(), AVATAR_FLAG_TYPING);

        let dm_req = state
            .send_chat(
                ChatChannel::DirectMessage,
                Some(&recipient.to_string()),
                "hello\x07\nworld",
            )
            .expect("encode dm");
        assert_eq!(dm_req[0], CHAT_PAYLOAD_VERSION);
        assert_eq!(dm_req[1], ChatChannel::DirectMessage.as_u8());
        assert_eq!(state.drain_outbox().len(), 1);

        let delivery = encode_chat_delivery(&ChatMessage {
            channel: ChatChannel::Whisper,
            sender,
            recipient: None,
            timestamp_ms: 12345,
            text: "nearby".into(),
        })
        .unwrap();
        assert!(state.ingest_chat_frame(&delivery).unwrap());
        let drained = state.drain_chat();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].text, "nearby");
        assert_eq!(drained[0].channel, ChatChannel::Whisper);

        state.set_peer_muted(&sender.to_string(), true);
        assert!(!state.ingest_chat_frame(&delivery).unwrap());
        assert!(state.drain_chat().is_empty());

        state.set_peer_typing("peer-a", true);
        assert_eq!(state.typing_peers(), vec!["peer-a".to_string()]);
        state.set_peer_typing("peer-a", false);
        assert!(state.typing_peers().is_empty());
    }
}
