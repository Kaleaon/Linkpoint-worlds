//! Wire protocol constants and 32-byte ephemeral AvatarPacket codec.
//!
//! Persistent world state (`WorldCrdt` / `LoroDoc`) travels exclusively over
//! reliable bidirectional QUIC streams as length-prefixed (`u32` big-endian)
//! snapshots and incremental diffs.
//!
//! Ephemeral avatar movement (20-30 Hz) travels exclusively over unreliable
//! QUIC datagrams and is NEVER written into `LoroDoc`.

use std::time::Instant;

/// Application-Layer Protocol Negotiation identifier for the vertical slice.
pub const ALPN: &[u8] = b"linkpoint-worlds/mvp/1";

/// Maximum total peers in a serverless host-star P2P session (host + up to 7 guests).
pub const MAX_PEERS: usize = 8;

/// Exact byte size of an ephemeral `AvatarPacket`.
pub const AVATAR_PACKET_BYTES: usize = 32;

/// Exact byte size of a length-tagged ephemeral `EmotePacket`.
pub const EMOTE_PACKET_BYTES: usize = 8;

/// Magic tag byte identifying an [`EmotePacket`] datagram payload.
pub const EMOTE_PACKET_TAG: u8 = 0xE1;

/// 4-byte magic prefix identifying an ephemeral [`VoiceDatagram`] carrying an Opus audio frame.
pub const VOICE_DATAGRAM_MAGIC: [u8; 4] = [b'L', b'P', b'V', 0x01];

/// Fixed header byte size of a [`VoiceDatagram`] (`4B magic + 1B mode + 1B slot + 4B seq + 2B len`).
pub const VOICE_DATAGRAM_HEADER_BYTES: usize = 12;

/// Maximum Opus frame payload bytes carried in a single unreliable voice datagram.
pub const MAX_VOICE_OPUS_BYTES: usize = 512;

const VOICE_MODE_DIRECT: u8 = 0x00;
const VOICE_MODE_RELAYED: u8 = 0x01;

/// Flag bit inside [`EmotePacket::flags`] indicating active voice transmission (`VOICE_ACTIVE`).
pub const EMOTE_FLAG_VOICE_ACTIVE: u8 = 1 << 0;

/// Flag bit inside [`EmotePacket::flags`] indicating the peer is typing in chat.
pub const EMOTE_FLAG_TYPING: u8 = 1 << 1;

/// Core non-verbal emote gestures exchanged over unreliable QUIC datagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum EmoteKind {
    #[default]
    None = 0,
    Wave = 1,
    Nod = 2,
    Cheer = 3,
    Clap = 4,
    Sit = 5,
    Shrug = 6,
}

impl EmoteKind {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(raw: u8) -> Self {
        match raw & 0x0F {
            1 => Self::Wave,
            2 => Self::Nod,
            3 => Self::Cheer,
            4 => Self::Clap,
            5 => Self::Sit,
            6 => Self::Shrug,
            _ => Self::None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Wave => "Wave",
            Self::Nod => "Nod",
            Self::Cheer => "Cheer",
            Self::Clap => "Clap",
            Self::Sit => "Sit",
            Self::Shrug => "Shrug",
        }
    }
}

/// Framed chat tag matching `worlds-core::chat::TAG_CHAT` (`0x08`).
pub const TAG_CHAT: u8 = 0x08;

/// 5-byte magic prefix distinguishing chat frames from Loro CRDT updates on the reliable stream.
pub const CHAT_FRAME_MAGIC: [u8; 5] = [b'L', b'P', b'C', b'H', TAG_CHAT];

/// Binary wire version for chat frames.
pub const CHAT_PAYLOAD_VERSION: u8 = 1;

/// Maximum UTF-8 chat body length in bytes.
pub const MAX_CHAT_BODY_BYTES: usize = 2048;

/// Maximum buffered chat messages in the UI/session inbox (drop-oldest).
pub const CHAT_INBOX_CAPACITY: usize = 256;

/// Avatar datagram bitflags matching `worlds_core::packet::flags`.
pub mod flags {
    pub const GROUNDED: u32 = 1 << 0;
    pub const FLYING: u32 = 1 << 1;
    pub const TYPING: u32 = 1 << 2;
    pub const VOICE_ACTIVE: u32 = 1 << 3;
}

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

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn range_meters(self) -> Option<f32> {
        match self {
            Self::Whisper => Some(10.0),
            Self::Say => Some(20.0),
            Self::Shout => Some(100.0),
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

/// Ephemeral 8-byte length-tagged emote & presence-flag datagram.
///
/// Distinct in length from 32-byte [`AvatarPacket`] so v1 clients safely ignore it,
/// and never written into `LoroDoc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmotePacket {
    pub emote_id: u8,
    pub expression_id: u8,
    pub flags: u8,
    pub tick: u32,
}

impl EmotePacket {
    pub fn new(emote: EmoteKind, expression_id: u8, flags: u8, tick: u32) -> Self {
        Self {
            emote_id: emote.as_u8(),
            expression_id: expression_id & 0x0F,
            flags,
            tick,
        }
    }

    pub fn emote(&self) -> EmoteKind {
        EmoteKind::from_u8(self.emote_id)
    }

    pub fn is_voice_active(&self) -> bool {
        (self.flags & EMOTE_FLAG_VOICE_ACTIVE) != 0
    }

    pub fn to_bytes(&self) -> [u8; EMOTE_PACKET_BYTES] {
        let mut buf = [0u8; EMOTE_PACKET_BYTES];
        buf[0] = EMOTE_PACKET_TAG;
        buf[1] = self.emote_id & 0x0F;
        buf[2] = self.expression_id & 0x0F;
        buf[3] = self.flags;
        buf[4..8].copy_from_slice(&self.tick.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() != EMOTE_PACKET_BYTES || buf[0] != EMOTE_PACKET_TAG {
            return None;
        }
        if buf[1] > 0x0F || buf[2] > 0x0F {
            return None;
        }
        let tick = u32::from_le_bytes(buf[4..8].try_into().unwrap());
        Some(Self {
            emote_id: buf[1],
            expression_id: buf[2],
            flags: buf[3],
            tick,
        })
    }
}

/// Authenticated, host-stamped chat message delivered to Bevy clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub channel: ChatChannel,
    pub sender_slot: u8,
    pub sender_id: String,
    pub recipient_slot: Option<u8>,
    pub timestamp_ms: u64,
    pub body: String,
}

/// Client -> Host chat request payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatRequest {
    pub channel: ChatChannel,
    pub recipient_slot: Option<u8>,
    pub body: String,
}

/// Strips control characters except `\n` and enforces `1..=2048` bytes.
pub fn sanitize_chat_body(raw: &str) -> Option<String> {
    if raw.len() > MAX_CHAT_BODY_BYTES {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() || c == '\n')
        .collect();
    if cleaned.trim().is_empty() || cleaned.len() > MAX_CHAT_BODY_BYTES {
        return None;
    }
    Some(cleaned)
}

/// Returns `true` if a reliable stream frame carries a `TAG_CHAT` payload.
pub fn is_chat_frame(bytes: &[u8]) -> bool {
    bytes.len() >= CHAT_FRAME_MAGIC.len() && bytes[..CHAT_FRAME_MAGIC.len()] == CHAT_FRAME_MAGIC
}

/// Encodes a client -> host `TAG_CHAT` request frame for the Bevy reliable stream.
pub fn encode_chat_request_frame(
    channel: ChatChannel,
    recipient_slot: Option<u8>,
    body: &str,
) -> Option<Vec<u8>> {
    if (channel == ChatChannel::DirectMessage) != recipient_slot.is_some() {
        return None;
    }
    let sanitized = sanitize_chat_body(body)?;
    let body_bytes = sanitized.as_bytes();
    let body_len = u16::try_from(body_bytes.len()).ok()?;
    let mut out = Vec::with_capacity(CHAT_FRAME_MAGIC.len() + 6 + body_bytes.len());
    out.extend_from_slice(&CHAT_FRAME_MAGIC);
    out.push(CHAT_PAYLOAD_VERSION);
    out.push(channel.as_u8());
    match recipient_slot {
        Some(slot) => {
            out.push(1);
            out.push(slot);
        }
        None => {
            out.push(0);
            out.push(0);
        }
    }
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(body_bytes);
    Some(out)
}

/// Decodes a client -> host `TAG_CHAT` request frame.
pub fn decode_chat_request_frame(bytes: &[u8]) -> Option<ChatRequest> {
    if !is_chat_frame(bytes) || bytes.len() < CHAT_FRAME_MAGIC.len() + 6 {
        return None;
    }
    let p = &bytes[CHAT_FRAME_MAGIC.len()..];
    if p[0] != CHAT_PAYLOAD_VERSION {
        return None;
    }
    let channel = ChatChannel::from_u8(p[1])?;
    let recipient_slot = match p[2] {
        0 => None,
        1 => Some(p[3]),
        _ => return None,
    };
    if (channel == ChatChannel::DirectMessage) != recipient_slot.is_some() {
        return None;
    }
    let body_len = u16::from_le_bytes([p[4], p[5]]) as usize;
    if body_len > MAX_CHAT_BODY_BYTES || p.len() != 6 + body_len {
        return None;
    }
    let raw = std::str::from_utf8(&p[6..]).ok()?;
    let body = sanitize_chat_body(raw)?;
    Some(ChatRequest {
        channel,
        recipient_slot,
        body,
    })
}

/// Encodes a host -> peer `TAG_CHAT` delivery frame.
pub fn encode_chat_delivery_frame(msg: &ChatMessage) -> Option<Vec<u8>> {
    let sanitized = sanitize_chat_body(&msg.body)?;
    let sender_bytes = msg.sender_id.as_bytes();
    let sender_len = u16::try_from(sender_bytes.len()).ok()?;
    let body_bytes = sanitized.as_bytes();
    let body_len = u16::try_from(body_bytes.len()).ok()?;

    let mut out =
        Vec::with_capacity(CHAT_FRAME_MAGIC.len() + 16 + sender_bytes.len() + body_bytes.len());
    out.extend_from_slice(&CHAT_FRAME_MAGIC);
    out.push(CHAT_PAYLOAD_VERSION);
    out.push(msg.channel.as_u8());
    out.push(msg.sender_slot);
    match msg.recipient_slot {
        Some(slot) => {
            out.push(1);
            out.push(slot);
        }
        None => {
            out.push(0);
            out.push(0);
        }
    }
    out.extend_from_slice(&msg.timestamp_ms.to_le_bytes());
    out.extend_from_slice(&sender_len.to_le_bytes());
    out.extend_from_slice(sender_bytes);
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(body_bytes);
    Some(out)
}

/// Decodes a host -> peer `TAG_CHAT` delivery frame.
pub fn decode_chat_delivery_frame(bytes: &[u8]) -> Option<ChatMessage> {
    if !is_chat_frame(bytes) || bytes.len() < CHAT_FRAME_MAGIC.len() + 17 {
        return None;
    }
    let p = &bytes[CHAT_FRAME_MAGIC.len()..];
    if p[0] != CHAT_PAYLOAD_VERSION {
        return None;
    }
    let channel = ChatChannel::from_u8(p[1])?;
    let sender_slot = p[2];
    let recipient_slot = match p[3] {
        0 => None,
        1 => Some(p[4]),
        _ => return None,
    };
    let timestamp_ms = u64::from_le_bytes(p[5..13].try_into().ok()?);
    let sender_len = u16::from_le_bytes([p[13], p[14]]) as usize;
    let mut offset = 15usize;
    if p.len() < offset + sender_len + 2 {
        return None;
    }
    let sender_id = std::str::from_utf8(&p[offset..offset + sender_len])
        .ok()?
        .to_string();
    offset += sender_len;
    let body_len = u16::from_le_bytes([p[offset], p[offset + 1]]) as usize;
    offset += 2;
    if body_len > MAX_CHAT_BODY_BYTES || p.len() != offset + body_len {
        return None;
    }
    let raw = std::str::from_utf8(&p[offset..]).ok()?;
    let body = sanitize_chat_body(raw)?;
    Some(ChatMessage {
        channel,
        sender_slot,
        sender_id,
        recipient_slot,
        timestamp_ms,
        body,
    })
}

/// Returns `true` if `sender_pos` and `target_pos` are within the proximity channel's range.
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
    let r = range as f64;
    dist_sq.is_finite() && dist_sq <= r * r
}

/// Returns `true` if `sender_pos` and `target_pos` are within the spatial voice culling radius.
///
/// If either peer has not yet published a 3D avatar position, returns `true` so initial audio
/// frames are not silently dropped while avatar transforms converge.
pub fn within_voice_range(
    sender_pos: Option<[f32; 3]>,
    target_pos: Option<[f32; 3]>,
    max_distance: f32,
) -> bool {
    if !max_distance.is_finite() || max_distance <= 0.0 {
        return false;
    }
    let (Some(a), Some(b)) = (sender_pos, target_pos) else {
        return true;
    };
    let dx = (a[0] as f64) - (b[0] as f64);
    let dy = (a[1] as f64) - (b[1] as f64);
    let dz = (a[2] as f64) - (b[2] as f64);
    let dist_sq = dx * dx + dy * dy + dz * dz;
    let r = max_distance as f64;
    dist_sq.is_finite() && dist_sq <= r * r
}

/// Tagged unreliable QUIC datagram carrying an ephemeral 20 ms Opus voice frame.
///
/// Layout (12-byte header + Opus payload):
/// - bytes `0..4`:   [`VOICE_DATAGRAM_MAGIC`] (`[b'L', b'P', b'V', 0x01]`)
/// - byte `4`:       mode (`0x00` = direct, `0x01` = host-relayed with origin `peer_slot`)
/// - byte `5`:       `peer_slot` (`0` for direct / host origin, `1..MAX_PEERS` for relayed peers)
/// - bytes `6..10`:  monotonic `sequence: u32` (little-endian)
/// - bytes `10..12`: `payload_len: u16` (little-endian, `1..=MAX_VOICE_OPUS_BYTES`)
/// - bytes `12..`:   Opus-encoded frame bytes
///
/// Voice datagrams are strictly ephemeral and NEVER written into `LoroDoc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceDatagram {
    Direct {
        sequence: u32,
        opus_frame: Vec<u8>,
    },
    Relayed {
        peer_slot: u8,
        sequence: u32,
        opus_frame: Vec<u8>,
    },
}

impl VoiceDatagram {
    /// Returns `true` if `buf` begins with [`VOICE_DATAGRAM_MAGIC`].
    pub fn is_voice_datagram(buf: &[u8]) -> bool {
        buf.len() >= VOICE_DATAGRAM_HEADER_BYTES
            && buf[..VOICE_DATAGRAM_MAGIC.len()] == VOICE_DATAGRAM_MAGIC
    }

    /// Encodes a direct voice datagram carrying a single Opus frame.
    pub fn encode_direct(sequence: u32, opus_frame: &[u8]) -> Option<Vec<u8>> {
        Self::encode_inner(VOICE_MODE_DIRECT, 0, sequence, opus_frame)
    }

    /// Encodes a host-relayed, origin-stamped voice datagram for `peer_slot`.
    pub fn encode_relayed(peer_slot: u8, sequence: u32, opus_frame: &[u8]) -> Option<Vec<u8>> {
        Self::encode_inner(VOICE_MODE_RELAYED, peer_slot, sequence, opus_frame)
    }

    fn encode_inner(mode: u8, peer_slot: u8, sequence: u32, opus_frame: &[u8]) -> Option<Vec<u8>> {
        if opus_frame.is_empty() || opus_frame.len() > MAX_VOICE_OPUS_BYTES {
            return None;
        }
        let len = u16::try_from(opus_frame.len()).ok()?;
        let mut out = Vec::with_capacity(VOICE_DATAGRAM_HEADER_BYTES + opus_frame.len());
        out.extend_from_slice(&VOICE_DATAGRAM_MAGIC);
        out.push(mode);
        out.push(peer_slot);
        out.extend_from_slice(&sequence.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(opus_frame);
        Some(out)
    }

    /// Decodes a tagged voice datagram, rejecting malformed headers or invalid lengths.
    pub fn decode(buf: &[u8]) -> Option<Self> {
        if !Self::is_voice_datagram(buf) {
            return None;
        }
        let mode = buf[4];
        let peer_slot = buf[5];
        let sequence = u32::from_le_bytes(buf[6..10].try_into().ok()?);
        let payload_len = u16::from_le_bytes([buf[10], buf[11]]) as usize;
        if payload_len == 0
            || payload_len > MAX_VOICE_OPUS_BYTES
            || buf.len() != VOICE_DATAGRAM_HEADER_BYTES + payload_len
        {
            return None;
        }
        let opus_frame = buf[VOICE_DATAGRAM_HEADER_BYTES..].to_vec();
        match mode {
            VOICE_MODE_DIRECT => Some(Self::Direct {
                sequence,
                opus_frame,
            }),
            VOICE_MODE_RELAYED => Some(Self::Relayed {
                peer_slot,
                sequence,
                opus_frame,
            }),
            _ => None,
        }
    }
}

/// Per-peer token bucket rate limiter (`5 messages / 5 s`, burst `8`).
#[derive(Debug, Clone)]
pub struct ChatRateLimiter {
    tokens: f64,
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
            tokens: 8.0,
            last_refill: now,
        }
    }

    pub fn try_acquire(&mut self, now: Instant) -> bool {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed).min(8.0);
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

/// Ephemeral 32-byte avatar state packet streamed over unreliable QUIC datagrams.
///
/// Layout (little-endian):
/// - bytes `0..12`:  `pos: [f32; 3]`
/// - bytes `12..28`: `rot: [f32; 4]` (quaternion `[x, y, z, w]`)
/// - bytes `28..32`: `tick: u32`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvatarPacket {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub tick: u32,
}

impl AvatarPacket {
    pub fn to_bytes(&self) -> [u8; AVATAR_PACKET_BYTES] {
        let mut buf = [0u8; AVATAR_PACKET_BYTES];
        for (i, v) in self.pos.iter().enumerate() {
            buf[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        for (i, v) in self.rot.iter().enumerate() {
            buf[12 + i * 4..12 + (i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        buf[28..32].copy_from_slice(&self.tick.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() != AVATAR_PACKET_BYTES {
            return None;
        }
        let read_f32 =
            |offset: usize| f32::from_le_bytes(buf[offset..offset + 4].try_into().unwrap());
        let tick = u32::from_le_bytes(buf[28..32].try_into().unwrap());
        Some(Self {
            pos: [read_f32(0), read_f32(4), read_f32(8)],
            rot: [read_f32(12), read_f32(16), read_f32(20), read_f32(24)],
            tick,
        })
    }
}

/// Decoded unreliable datagram payload.
///
/// - A 32-byte datagram is a direct `AvatarPacket` from the connection's remote peer
///   (host slot `0` when received by a guest, or the sending guest when received by the host).
/// - A 33-byte datagram (`[peer_slot: u8][32B AvatarPacket]`) is a host-relayed
///   avatar update for another peer in a 3-to-8 peer session.
/// - An 8-byte datagram (`[0xE1][emote][expr][flags][tick]`) is a direct `EmotePacket`.
/// - A 9-byte datagram (`[peer_slot: u8][8B EmotePacket]`) is a host-relayed emote update.
/// - A 36-byte datagram (`[32B AvatarPacket][flags: u32 LE]`) carries `flags` (such as
///   `flags::TYPING`).
/// - A 37-byte datagram (`[peer_slot: u8][32B AvatarPacket][flags: u32 LE]`) is a
///   host-relayed avatar update with `flags`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AvatarDatagram {
    Direct(AvatarPacket),
    Relayed {
        peer_slot: u8,
        packet: AvatarPacket,
    },
    DirectEmote(EmotePacket),
    RelayedEmote {
        peer_slot: u8,
        packet: EmotePacket,
    },
    DirectWithFlags {
        packet: AvatarPacket,
        flags: u32,
    },
    RelayedWithFlags {
        peer_slot: u8,
        packet: AvatarPacket,
        flags: u32,
    },
}

impl AvatarDatagram {
    pub fn encode_relayed(peer_slot: u8, packet: &AvatarPacket) -> [u8; AVATAR_PACKET_BYTES + 1] {
        let mut buf = [0u8; AVATAR_PACKET_BYTES + 1];
        buf[0] = peer_slot;
        buf[1..].copy_from_slice(&packet.to_bytes());
        buf
    }

    pub fn encode_relayed_emote(
        peer_slot: u8,
        packet: &EmotePacket,
    ) -> [u8; EMOTE_PACKET_BYTES + 1] {
        let mut buf = [0u8; EMOTE_PACKET_BYTES + 1];
        buf[0] = peer_slot;
        buf[1..].copy_from_slice(&packet.to_bytes());
        buf
    }

    pub fn encode_direct_with_flags(
        packet: &AvatarPacket,
        flags: u32,
    ) -> [u8; AVATAR_PACKET_BYTES + 4] {
        let mut buf = [0u8; AVATAR_PACKET_BYTES + 4];
        buf[..AVATAR_PACKET_BYTES].copy_from_slice(&packet.to_bytes());
        buf[AVATAR_PACKET_BYTES..].copy_from_slice(&flags.to_le_bytes());
        buf
    }

    pub fn encode_relayed_with_flags(
        peer_slot: u8,
        packet: &AvatarPacket,
        flags: u32,
    ) -> [u8; AVATAR_PACKET_BYTES + 5] {
        let mut buf = [0u8; AVATAR_PACKET_BYTES + 5];
        buf[0] = peer_slot;
        buf[1..1 + AVATAR_PACKET_BYTES].copy_from_slice(&packet.to_bytes());
        buf[1 + AVATAR_PACKET_BYTES..].copy_from_slice(&flags.to_le_bytes());
        buf
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        match buf.len() {
            AVATAR_PACKET_BYTES => AvatarPacket::from_bytes(buf).map(Self::Direct),
            len if len == AVATAR_PACKET_BYTES + 1 => {
                let peer_slot = buf[0];
                AvatarPacket::from_bytes(&buf[1..])
                    .map(|packet| Self::Relayed { peer_slot, packet })
            }
            EMOTE_PACKET_BYTES => EmotePacket::from_bytes(buf).map(Self::DirectEmote),
            len if len == EMOTE_PACKET_BYTES + 1 => {
                let peer_slot = buf[0];
                EmotePacket::from_bytes(&buf[1..])
                    .map(|packet| Self::RelayedEmote { peer_slot, packet })
            }
            len if len == AVATAR_PACKET_BYTES + 4 => {
                let packet = AvatarPacket::from_bytes(&buf[..AVATAR_PACKET_BYTES])?;
                let flags = u32::from_le_bytes(buf[AVATAR_PACKET_BYTES..].try_into().ok()?);
                Some(Self::DirectWithFlags { packet, flags })
            }
            len if len == AVATAR_PACKET_BYTES + 5 => {
                let peer_slot = buf[0];
                let packet = AvatarPacket::from_bytes(&buf[1..1 + AVATAR_PACKET_BYTES])?;
                let flags = u32::from_le_bytes(buf[1 + AVATAR_PACKET_BYTES..].try_into().ok()?);
                Some(Self::RelayedWithFlags {
                    peer_slot,
                    packet,
                    flags,
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_packet_round_trips_exact_32_bytes() {
        let pkt = AvatarPacket {
            pos: [1.5, -32.25, 4.75],
            rot: [0.0, 0.70710677, 0.0, 0.70710677],
            tick: 123456,
        };
        let bytes = pkt.to_bytes();
        assert_eq!(bytes.len(), 32);
        let decoded = AvatarPacket::from_bytes(&bytes).expect("valid 32-byte packet");
        assert_eq!(decoded, pkt);
    }

    #[test]
    fn avatar_packet_rejects_wrong_length() {
        assert!(AvatarPacket::from_bytes(&[0u8; 31]).is_none());
        assert!(AvatarPacket::from_bytes(&[0u8; 33]).is_none());
        assert!(AvatarPacket::from_bytes(&[]).is_none());
    }

    #[test]
    fn relayed_datagram_round_trips() {
        let pkt = AvatarPacket {
            pos: [10.0, 20.0, 30.0],
            rot: [0.0, 0.0, 0.0, 1.0],
            tick: 99,
        };
        let bytes = AvatarDatagram::encode_relayed(3, &pkt);
        assert_eq!(bytes.len(), 33);
        assert_eq!(
            AvatarDatagram::decode(&bytes),
            Some(AvatarDatagram::Relayed {
                peer_slot: 3,
                packet: pkt,
            })
        );
    }

    #[test]
    fn emote_datagram_direct_and_relayed_round_trip() {
        let emote = EmotePacket::new(EmoteKind::Cheer, 1, EMOTE_FLAG_VOICE_ACTIVE, 42);
        let direct_bytes = emote.to_bytes();
        assert_eq!(direct_bytes.len(), 8);
        assert!(AvatarPacket::from_bytes(&direct_bytes).is_none());
        assert_eq!(
            AvatarDatagram::decode(&direct_bytes),
            Some(AvatarDatagram::DirectEmote(emote))
        );

        let relayed_bytes = AvatarDatagram::encode_relayed_emote(2, &emote);
        assert_eq!(relayed_bytes.len(), 9);
        assert_eq!(
            AvatarDatagram::decode(&relayed_bytes),
            Some(AvatarDatagram::RelayedEmote {
                peer_slot: 2,
                packet: emote,
            })
        );
    }

    #[test]
    fn voice_datagram_direct_and_relayed_round_trip_and_reject_invalid() {
        let opus = vec![0xF8, 0x01, 0x02, 0x03, 0x04, 0x05, 0xAA, 0xBB];
        let direct = VoiceDatagram::encode_direct(77, &opus).expect("encode direct voice");
        assert!(VoiceDatagram::is_voice_datagram(&direct));
        assert_eq!(
            VoiceDatagram::decode(&direct),
            Some(VoiceDatagram::Direct {
                sequence: 77,
                opus_frame: opus.clone(),
            })
        );

        let relayed = VoiceDatagram::encode_relayed(4, 78, &opus).expect("encode relayed voice");
        assert_eq!(
            VoiceDatagram::decode(&relayed),
            Some(VoiceDatagram::Relayed {
                peer_slot: 4,
                sequence: 78,
                opus_frame: opus,
            })
        );

        // Reject empty and oversized Opus frames.
        assert!(VoiceDatagram::encode_direct(1, &[]).is_none());
        assert!(VoiceDatagram::encode_direct(1, &vec![0u8; MAX_VOICE_OPUS_BYTES + 1]).is_none());

        // Reject truncated or length-mismatched payloads.
        let mut bad = direct.clone();
        bad.pop();
        assert!(VoiceDatagram::decode(&bad).is_none());

        // A 20-byte Opus payload makes a 32-byte voice datagram; magic check distinguishes it.
        let opus_20 = vec![0x42; 20];
        let voice_32 = VoiceDatagram::encode_direct(9, &opus_20).expect("32-byte voice datagram");
        assert_eq!(voice_32.len(), AVATAR_PACKET_BYTES);
        assert!(VoiceDatagram::is_voice_datagram(&voice_32));
        assert_eq!(
            VoiceDatagram::decode(&voice_32),
            Some(VoiceDatagram::Direct {
                sequence: 9,
                opus_frame: opus_20,
            })
        );
    }

    #[test]
    fn voice_range_culling_respects_max_distance() {
        assert!(within_voice_range(
            Some([0.0, 0.0, 0.0]),
            Some([48.0, 0.0, 0.0]),
            48.0
        ));
        assert!(!within_voice_range(
            Some([0.0, 0.0, 0.0]),
            Some([48.1, 0.0, 0.0]),
            48.0
        ));
        // Unknown positions are not prematurely culled.
        assert!(within_voice_range(None, Some([100.0, 0.0, 0.0]), 48.0));
        assert!(within_voice_range(Some([0.0, 0.0, 0.0]), None, 48.0));
        assert!(!within_voice_range(
            Some([0.0, 0.0, 0.0]),
            Some([1.0, 0.0, 0.0]),
            0.0
        ));
    }
}
