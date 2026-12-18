use std::str::FromStr;
use std::sync::Arc;

use bytes::Bytes;
use iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use iroh::Endpoint;
use iroh_tickets::endpoint::EndpointTicket;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::crdt::WorldCrdt;
use crate::packet::{AvatarPacket, EmotePacket, WorldDatagram};

/// ALPN protocol identifier for Linkpoint Worlds P2P sessions.
pub const ALPN: &[u8] = b"linkpoint-worlds/1";

/// Maximum accepted CRDT frame size (16 MiB) to protect peers from unbounded allocations.
pub const MAX_CRDT_FRAME_BYTES: usize = 16 * 1024 * 1024;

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
    #[error("endpoint closed before accepting a peer")]
    EndpointClosed,
}

/// Wrapper around an `iroh::Endpoint` configured for Linkpoint Worlds.
pub struct WorldEndpoint {
    endpoint: Endpoint,
}

impl WorldEndpoint {
    /// Binds an endpoint for WAN/internet P2P using `iroh` N0 relays & NAT traversal.
    pub async fn bind_wan() -> Result<Self, NetError> {
        let endpoint = Endpoint::builder(presets::N0)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        endpoint.online().await;
        Ok(Self { endpoint })
    }

    /// Binds a direct local endpoint (ideal for LAN and deterministic offline tests).
    pub async fn bind_local() -> Result<Self, NetError> {
        let endpoint = Endpoint::builder(presets::Minimal)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        Ok(Self { endpoint })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn ticket(&self) -> EndpointTicket {
        EndpointTicket::new(self.endpoint.addr())
    }

    /// Accepts a single incoming peer connection and bidirectional CRDT stream.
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
        Ok(WorldPeerSession {
            conn,
            world,
            send,
            recv,
        })
    }

    /// Connects to a host peer using its `EndpointTicket` string and opens the CRDT stream.
    pub async fn connect_ticket(
        &self,
        ticket_str: &str,
        world: Arc<WorldCrdt>,
    ) -> Result<WorldPeerSession, NetError> {
        let ticket =
            EndpointTicket::from_str(ticket_str).map_err(|e| NetError::Ticket(e.to_string()))?;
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
        })
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}

/// Active P2P session splitting persistent `LoroDoc` sync (reliable QUIC stream)
/// from ephemeral 32-byte `AvatarPacket` movement (unreliable QUIC datagrams).
pub struct WorldPeerSession {
    conn: Connection,
    world: Arc<WorldCrdt>,
    send: SendStream,
    recv: RecvStream,
}

impl WorldPeerSession {
    pub fn remote_id(&self) -> String {
        self.conn.remote_id().to_string()
    }

    pub fn world(&self) -> &Arc<WorldCrdt> {
        &self.world
    }

    /// Sends a length-prefixed `LoroDoc` snapshot over the reliable bidirectional stream.
    pub async fn send_crdt_snapshot(&mut self) -> Result<usize, NetError> {
        let snapshot = self.world.export_snapshot()?;
        self.send_crdt_frame(&snapshot).await?;
        Ok(snapshot.len())
    }

    /// Sends a length-prefixed `LoroDoc` update or snapshot frame over the reliable stream.
    pub async fn send_crdt_frame(&mut self, bytes: &[u8]) -> Result<(), NetError> {
        if bytes.len() > MAX_CRDT_FRAME_BYTES {
            return Err(NetError::FrameTooLarge { size: bytes.len() });
        }
        self.send.write_u32(bytes.len() as u32).await?;
        self.send
            .write_all(bytes)
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        Ok(())
    }

    /// Reads one length-prefixed `LoroDoc` frame from the reliable stream and merges it.
    pub async fn recv_and_import_crdt_frame(&mut self) -> Result<usize, NetError> {
        let len = self.recv.read_u32().await? as usize;
        if len > MAX_CRDT_FRAME_BYTES {
            return Err(NetError::FrameTooLarge { size: len });
        }
        let mut buf = vec![0u8; len];
        self.recv
            .read_exact(&mut buf)
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        self.world.import_bytes(&buf)?;
        Ok(len)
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
