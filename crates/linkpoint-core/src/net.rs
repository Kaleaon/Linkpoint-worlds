use std::str::FromStr;
use std::sync::Arc;

use bytes::Bytes;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointId, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use worlds_core::acl::{current_unix_secs, AclState, CapabilityToken, Role};
use worlds_core::{
    peer_id_for_endpoint, verify_envelope_for_doc, DiffKind, ModerationEvent, ModerationReason,
    SignedDiffEnvelope, MAX_CRDT_ENVELOPE_FRAME_BYTES,
};

use crate::crdt::WorldCrdt;
use crate::packet::{AvatarPacket, EmotePacket, WorldDatagram};

/// ALPN protocol identifier for Linkpoint Worlds P2P sessions.
pub const ALPN: &[u8] = b"linkpoint-worlds/1";

/// Maximum accepted CRDT envelope frame size (`MAX_DIFF_BYTES` + envelope overhead)
/// to protect peers from unbounded allocations.
pub const MAX_CRDT_FRAME_BYTES: usize = MAX_CRDT_ENVELOPE_FRAME_BYTES;

#[derive(Debug, Error)]
pub enum NetError {
    #[error("iroh error: {0}")]
    Iroh(String),
    #[error("ticket error: {0}")]
    Ticket(String),
    #[error("crdt error: {0}")]
    Crdt(#[from] crate::crdt::CrdtError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("crdt frame exceeds max size ({size} > {MAX_CRDT_FRAME_BYTES})")]
    FrameTooLarge { size: usize },
    #[error("envelope codec error: {0}")]
    EnvelopeCodec(String),
    #[error("unauthorized CRDT operation: {0}")]
    Unauthorized(String),
    #[error("moderation rejected CRDT frame: {0}")]
    Moderation(Box<ModerationEvent>),
    #[error("endpoint closed before accepting a peer")]
    EndpointClosed,
}

/// Wrapper around an `iroh::Endpoint` configured for Linkpoint Worlds.
pub struct WorldEndpoint {
    endpoint: Endpoint,
    secret_key: SecretKey,
}

impl WorldEndpoint {
    /// Binds an endpoint for WAN/internet P2P using `iroh` N0 relays & NAT traversal.
    pub async fn bind_wan() -> Result<Self, NetError> {
        let secret_key = SecretKey::generate();
        let endpoint = Endpoint::builder(presets::N0)
            .secret_key(secret_key.clone())
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        endpoint.online().await;
        Ok(Self {
            endpoint,
            secret_key,
        })
    }

    /// Binds a direct local endpoint (ideal for LAN and deterministic offline tests).
    pub async fn bind_local() -> Result<Self, NetError> {
        Self::bind_local_with_key(SecretKey::generate()).await
    }

    /// Binds a direct local endpoint using an explicit Ed25519 `SecretKey`.
    pub async fn bind_local_with_key(secret_key: SecretKey) -> Result<Self, NetError> {
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(secret_key.clone())
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        Ok(Self {
            endpoint,
            secret_key,
        })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    pub fn ticket(&self) -> EndpointTicket {
        EndpointTicket::new(self.endpoint.addr())
    }

    /// Mints a host-signed `Role::Builder` capability token for `grantee` valid for `ttl_secs`.
    pub fn issue_builder_token(&self, grantee: EndpointId, ttl_secs: u64) -> CapabilityToken {
        let now = current_unix_secs();
        CapabilityToken::issue(
            &self.secret_key,
            grantee,
            Role::Builder,
            1,
            now.saturating_add(ttl_secs),
        )
    }

    /// Accepts a single incoming peer connection and bidirectional CRDT stream as the session Host.
    pub async fn accept_peer(&self, world: Arc<WorldCrdt>) -> Result<WorldPeerSession, NetError> {
        let incoming = self
            .endpoint
            .accept()
            .await
            .ok_or(NetError::EndpointClosed)?;
        let conn = incoming.await.map_err(|e| NetError::Iroh(e.to_string()))?;
        let (send, recv) = conn
            .accept_bi()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        let host_id = self.endpoint.id();
        Ok(WorldPeerSession {
            conn,
            world,
            send,
            recv,
            local_secret: self.secret_key.clone(),
            host_id,
            acl: AclState::new(host_id),
            local_capability: None,
        })
    }

    /// Connects to a host peer using its `EndpointTicket` string and opens the CRDT stream.
    /// Binds `world.doc`'s Loro `PeerID` to this endpoint's cryptographic `EndpointId`.
    pub async fn connect_ticket(
        &self,
        ticket_str: &str,
        world: Arc<WorldCrdt>,
    ) -> Result<WorldPeerSession, NetError> {
        let ticket =
            EndpointTicket::from_str(ticket_str).map_err(|e| NetError::Ticket(e.to_string()))?;
        let host_id = ticket.endpoint_addr().id;
        world
            .doc
            .set_peer_id(peer_id_for_endpoint(&self.endpoint.id()))
            .map_err(|e| NetError::Crdt(crate::crdt::CrdtError::Loro(e.to_string())))?;
        let conn = self
            .endpoint
            .connect(ticket.endpoint_addr().clone(), ALPN)
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        let (send, recv) = conn
            .open_bi()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        Ok(WorldPeerSession {
            conn,
            world,
            send,
            recv,
            local_secret: self.secret_key.clone(),
            host_id,
            acl: AclState::new(host_id),
            local_capability: None,
        })
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}

/// Active P2P session splitting persistent `LoroDoc` sync (reliable QUIC stream with
/// `SignedDiffEnvelope` verification) from ephemeral 32-byte `AvatarPacket` movement
/// (unreliable QUIC datagrams).
pub struct WorldPeerSession {
    conn: Connection,
    world: Arc<WorldCrdt>,
    send: SendStream,
    recv: RecvStream,
    local_secret: SecretKey,
    host_id: EndpointId,
    acl: AclState,
    local_capability: Option<CapabilityToken>,
}

impl WorldPeerSession {
    pub fn remote_id(&self) -> String {
        self.conn.remote_id().to_string()
    }

    pub fn remote_endpoint_id(&self) -> EndpointId {
        self.conn.remote_id()
    }

    pub fn local_id(&self) -> EndpointId {
        self.local_secret.public()
    }

    pub fn host_id(&self) -> EndpointId {
        self.host_id
    }

    pub fn is_host(&self) -> bool {
        self.local_id() == self.host_id
    }

    pub fn acl_epoch(&self) -> u64 {
        self.acl.acl_epoch
    }

    pub fn world(&self) -> &Arc<WorldCrdt> {
        &self.world
    }

    /// Host-only: promote the connected remote peer to `Role::Builder` and issue a
    /// host-signed `CapabilityToken` valid for `ttl_secs`.
    pub fn promote_remote_builder(&mut self, ttl_secs: u64) -> Result<CapabilityToken, NetError> {
        if !self.is_host() {
            return Err(NetError::Unauthorized(
                "only the session host can issue builder capability tokens".into(),
            ));
        }
        let remote_id = self.conn.remote_id();
        self.acl.roles.insert(remote_id, Role::Builder);
        let token = CapabilityToken::issue(
            &self.local_secret,
            remote_id,
            Role::Builder,
            self.acl.acl_epoch,
            current_unix_secs().saturating_add(ttl_secs),
        );
        Ok(token)
    }

    /// Host-only: revoke the connected remote peer's `Builder` role and increment `acl_epoch`.
    pub fn revoke_remote_builder(&mut self) -> Result<(), NetError> {
        if !self.is_host() {
            return Err(NetError::Unauthorized(
                "only the session host can revoke builder capability tokens".into(),
            ));
        }
        self.acl.acl_epoch = self.acl.acl_epoch.saturating_add(1);
        self.acl.roles.insert(self.conn.remote_id(), Role::Visitor);
        Ok(())
    }

    /// Joiner-side: verify and install a host-signed `CapabilityToken` for signing outbound diffs.
    pub fn install_capability_token(&mut self, token: CapabilityToken) -> Result<(), NetError> {
        token
            .verify(
                &self.host_id,
                &self.local_id(),
                self.acl.acl_epoch,
                current_unix_secs(),
            )
            .map_err(|e| NetError::Unauthorized(e.to_string()))?;
        self.local_capability = Some(token);
        Ok(())
    }

    /// Host-only: wraps a full `LoroDoc` snapshot in a host-signed `SignedDiffEnvelope`
    /// (`DiffKind::AuthoritativeSnapshot`) and sends it over the reliable bidirectional stream.
    pub async fn send_crdt_snapshot(&mut self) -> Result<usize, NetError> {
        if !self.is_host() {
            return Err(NetError::Unauthorized(
                "only the session host can send authoritative snapshots".into(),
            ));
        }
        let snapshot = self.world.export_snapshot()?;
        let snapshot_len = snapshot.len();
        let envelope = SignedDiffEnvelope::sign(
            &self.local_secret,
            DiffKind::AuthoritativeSnapshot,
            self.acl.acl_epoch,
            None,
            snapshot,
        );
        self.write_signed_envelope(&envelope).await?;
        Ok(snapshot_len)
    }

    /// Wraps an incremental `LoroDoc` diff in a `SignedDiffEnvelope` authorized by the host key
    /// or installed `CapabilityToken` and sends it length-prefixed over the reliable stream.
    pub async fn send_crdt_frame(&mut self, bytes: &[u8]) -> Result<(), NetError> {
        let now = current_unix_secs();
        let (acl_epoch, capability) = if self.is_host() {
            (self.acl.acl_epoch, None)
        } else {
            let tok = self.local_capability.clone().ok_or_else(|| {
                NetError::Unauthorized("missing host-signed CapabilityToken".into())
            })?;
            tok.verify(&self.host_id, &self.local_id(), self.acl.acl_epoch, now)
                .map_err(|e| NetError::Unauthorized(e.to_string()))?;
            (tok.acl_epoch, Some(tok))
        };

        let envelope = SignedDiffEnvelope::sign(
            &self.local_secret,
            DiffKind::IncrementalDiff,
            acl_epoch,
            capability,
            bytes.to_vec(),
        );
        self.write_signed_envelope(&envelope).await
    }

    async fn write_signed_envelope(
        &mut self,
        envelope: &SignedDiffEnvelope,
    ) -> Result<(), NetError> {
        let encoded = envelope
            .encode()
            .map_err(|e| NetError::EnvelopeCodec(e.to_string()))?;
        if encoded.len() > MAX_CRDT_FRAME_BYTES {
            return Err(NetError::FrameTooLarge {
                size: encoded.len(),
            });
        }
        self.send.write_u32(encoded.len() as u32).await?;
        self.send
            .write_all(&encoded)
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        Ok(())
    }

    /// Reads one length-prefixed `SignedDiffEnvelope` frame from the reliable stream, verifies
    /// its Ed25519 signature, host identity / `CapabilityToken` ACL, revocation epoch, Loro
    /// `PeerID` binding, and `acl` immutability **before** calling `self.world.import_bytes`.
    pub async fn recv_and_import_crdt_frame(&mut self) -> Result<usize, NetError> {
        let len = self.recv.read_u32().await? as usize;
        if len == 0 || len > MAX_CRDT_FRAME_BYTES {
            return Err(NetError::FrameTooLarge { size: len });
        }
        let mut buf = vec![0u8; len];
        self.recv
            .read_exact(&mut buf)
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;

        let envelope = SignedDiffEnvelope::decode(&buf).map_err(|_| {
            NetError::Moderation(Box::new(ModerationEvent {
                author_id: self.conn.remote_id(),
                acl_epoch: 0,
                kind: DiffKind::IncrementalDiff,
                reason: ModerationReason::InvalidEnvelopeSignature,
            }))
        })?;

        verify_envelope_for_doc(
            &self.world.doc,
            self.host_id,
            &self.acl,
            &envelope,
            current_unix_secs(),
        )
        .map_err(|e| NetError::Moderation(Box::new(e)))?;

        self.world.import_bytes(&envelope.diff_bytes)?;
        if envelope.author_id == self.host_id && envelope.acl_epoch > self.acl.acl_epoch {
            self.acl.acl_epoch = envelope.acl_epoch;
        }
        Ok(envelope.diff_bytes.len())
    }

    /// Sends a 32-byte `AvatarPacket` over an unreliable QUIC datagram.
    pub fn send_avatar_packet(&self, packet: &AvatarPacket) -> Result<(), NetError> {
        self.conn
            .send_datagram(Bytes::copy_from_slice(&packet.to_bytes()))
            .map_err(|e| NetError::Iroh(e.to_string()))
    }

    /// Receives the next 32-byte `AvatarPacket` from unreliable QUIC datagrams.
    pub async fn recv_avatar_packet(&self) -> Result<Option<AvatarPacket>, NetError> {
        let bytes = self
            .conn
            .read_datagram()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        Ok(AvatarPacket::from_bytes(&bytes))
    }

    /// Sends an 8-byte length-tagged `EmotePacket` over an unreliable QUIC datagram
    /// without writing anything to `LoroDoc`.
    pub fn send_emote_packet(&self, packet: &EmotePacket) -> Result<(), NetError> {
        self.conn
            .send_datagram(Bytes::copy_from_slice(&packet.to_bytes()))
            .map_err(|e| NetError::Iroh(e.to_string()))
    }

    /// Receives the next unreliable QUIC datagram and dispatches by length into
    /// either a 32-byte `AvatarPacket` or an 8-byte `EmotePacket`.
    pub async fn recv_datagram(&self) -> Result<Option<WorldDatagram>, NetError> {
        let bytes = self
            .conn
            .read_datagram()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        Ok(WorldDatagram::decode(&bytes))
    }
}
