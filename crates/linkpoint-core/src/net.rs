//! P2P networking delegating to canonical [`worlds_core::net`] (`ALPN = b"linkpoint-worlds/1"`,
//! tagged handshake with version-vector delta negotiation, D5 host-side CRDT admission, and
//! validated 48-byte `AvatarPacket` QUIC datagrams).

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use thiserror::Error;
use worlds_core::iroh::endpoint::{presets, Connection, RecvStream, SendStream};
use worlds_core::iroh::Endpoint;
use worlds_core::iroh_tickets::endpoint::EndpointTicket;
use worlds_core::net::{
    bind_host, read_frame, write_frame, TAG_DELTA, TAG_DIFF, TAG_HELLO, TAG_SNAPSHOT, TAG_STATUS,
    TAG_VV,
};

use crate::crdt::WorldCrdt;
use crate::packet::{AvatarPacket, EmotePacket, WorldDatagram};

/// Canonical ALPN protocol identifier re-exported from `worlds-core`.
pub use worlds_core::net::ALPN;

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
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("crdt frame exceeds max size ({size} > {MAX_CRDT_FRAME_BYTES})")]
    FrameTooLarge { size: usize },
    #[error("endpoint closed before accepting a peer")]
    EndpointClosed,
}

/// Wrapper around an `iroh::Endpoint` configured with canonical `worlds-core` ALPN.
pub struct WorldEndpoint {
    endpoint: Endpoint,
}

impl WorldEndpoint {
    /// Binds an endpoint for WAN/internet P2P using `iroh` N0 relays & NAT traversal.
    pub async fn bind_wan() -> Result<Self, NetError> {
        let endpoint = bind_host()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        Ok(Self { endpoint })
    }

    /// Binds a direct local endpoint on an ephemeral port (ideal for LAN and deterministic offline tests).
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

    /// Accepts a single incoming peer connection and runs the canonical `worlds-core`
    /// tagged handshake (`TAG_HELLO` -> `TAG_VV` -> `TAG_DELTA` | `TAG_SNAPSHOT`).
    pub async fn accept_peer(&self, world: Arc<WorldCrdt>) -> Result<WorldPeerSession, NetError> {
        let incoming = self
            .endpoint
            .accept()
            .await
            .ok_or(NetError::EndpointClosed)?;
        let conn = incoming.await.map_err(|e| NetError::Iroh(e.to_string()))?;
        let (mut send, mut recv) = conn
            .open_bi()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;

        write_frame(&mut send, TAG_HELLO, &[])
            .await
            .map_err(|e| NetError::Protocol(e.to_string()))?;

        let peer_vv =
            match tokio::time::timeout(Duration::from_secs(5), read_frame(&mut recv)).await {
                Ok(Ok((TAG_VV, bytes))) => Some(bytes),
                _ => None,
            };

        let (tag, payload) = match peer_vv
            .as_deref()
            .and_then(|vv| world.export_updates_since(vv))
        {
            Some(delta) => (TAG_DELTA, delta),
            None => (TAG_SNAPSHOT, world.export_snapshot()?),
        };
        write_frame(&mut send, tag, &payload)
            .await
            .map_err(|e| NetError::Protocol(e.to_string()))?;

        Ok(WorldPeerSession {
            conn,
            world,
            send,
            recv,
            is_host: true,
        })
    }

    /// Connects to a host peer using its `EndpointTicket` string and runs the canonical
    /// `worlds-core` tagged handshake (`TAG_HELLO` -> `TAG_VV` -> `TAG_DELTA` | `TAG_SNAPSHOT`).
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
        let (mut send, mut recv) = conn
            .accept_bi()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;

        let (tag, _) = read_frame(&mut recv)
            .await
            .map_err(|e| NetError::Protocol(e.to_string()))?;
        if tag != TAG_HELLO {
            return Err(NetError::Protocol(format!(
                "expected TAG_HELLO, got tag {tag}"
            )));
        }

        write_frame(&mut send, TAG_VV, &world.version_vector())
            .await
            .map_err(|e| NetError::Protocol(e.to_string()))?;

        let (tag, initial) = read_frame(&mut recv)
            .await
            .map_err(|e| NetError::Protocol(e.to_string()))?;
        if tag != TAG_SNAPSHOT && tag != TAG_DELTA {
            return Err(NetError::Protocol(format!(
                "expected TAG_SNAPSHOT or TAG_DELTA, got tag {tag}"
            )));
        }
        world.import_bytes(&initial)?;

        Ok(WorldPeerSession {
            conn,
            world,
            send,
            recv,
            is_host: false,
        })
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}

/// Active P2P session splitting persistent `LoroDoc` sync (tagged reliable QUIC stream with
/// D5 host-side admission) from ephemeral 48-byte `AvatarPacket` movement (unreliable QUIC datagrams).
pub struct WorldPeerSession {
    conn: Connection,
    world: Arc<WorldCrdt>,
    send: SendStream,
    recv: RecvStream,
    is_host: bool,
}

impl WorldPeerSession {
    pub fn remote_id(&self) -> String {
        self.conn.remote_id().to_string()
    }

    pub fn world(&self) -> &Arc<WorldCrdt> {
        &self.world
    }

    /// Sends a `LoroDoc` snapshot as a tagged `TAG_DIFF` frame over the reliable stream.
    pub async fn send_crdt_snapshot(&mut self) -> Result<usize, NetError> {
        let snapshot = self.world.export_snapshot()?;
        self.send_crdt_frame(&snapshot).await?;
        Ok(snapshot.len())
    }

    /// Sends a `LoroDoc` diff or snapshot as a canonical `TAG_DIFF` frame over the reliable stream.
    pub async fn send_crdt_frame(&mut self, bytes: &[u8]) -> Result<(), NetError> {
        if bytes.len() > MAX_CRDT_FRAME_BYTES {
            return Err(NetError::FrameTooLarge { size: bytes.len() });
        }
        write_frame(&mut self.send, TAG_DIFF, bytes)
            .await
            .map_err(|e| NetError::Protocol(e.to_string()))
    }

    /// Sends a CRDT diff from a guest to the host and awaits the host's D5 admission verdict
    /// (`"accepted"` or rejection reason).
    pub async fn send_diff_and_await_verdict(&mut self, diff: &[u8]) -> Result<String, NetError> {
        self.send_crdt_frame(diff).await?;
        let (tag, payload) = read_frame(&mut self.recv)
            .await
            .map_err(|e| NetError::Protocol(e.to_string()))?;
        if tag != TAG_STATUS {
            return Err(NetError::Protocol(format!(
                "expected TAG_STATUS, got tag {tag}"
            )));
        }
        Ok(String::from_utf8_lossy(&payload).to_string())
    }

    /// Reads one tagged `TAG_DIFF` frame from the reliable stream.
    ///
    /// - On the host side (`is_host == true`), runs D5 admission control via
    ///   [`WorldCrdt::import_diff`] keyed to the authenticated remote `EndpointId`, sends a
    ///   `TAG_STATUS` verdict back, and returns an error if rejected.
    /// - On the guest side (`is_host == false`), applies the host-admitted diff directly.
    pub async fn recv_and_import_crdt_frame(&mut self) -> Result<usize, NetError> {
        let (tag, payload) = read_frame(&mut self.recv)
            .await
            .map_err(|e| NetError::Protocol(e.to_string()))?;
        if tag != TAG_DIFF {
            return Err(NetError::Protocol(format!(
                "expected TAG_DIFF, got tag {tag}"
            )));
        }
        let len = payload.len();
        if len > MAX_CRDT_FRAME_BYTES {
            return Err(NetError::FrameTooLarge { size: len });
        }
        if self.is_host {
            let sender = self.remote_id();
            match self.world.import_diff(&sender, &payload) {
                Ok(()) => {
                    write_frame(&mut self.send, TAG_STATUS, b"accepted")
                        .await
                        .map_err(|e| NetError::Protocol(e.to_string()))?;
                    Ok(len)
                }
                Err(e) => {
                    let msg = e.to_string();
                    let _ = write_frame(&mut self.send, TAG_STATUS, msg.as_bytes()).await;
                    Err(NetError::Crdt(e))
                }
            }
        } else {
            self.world.import_bytes(&payload)?;
            Ok(len)
        }
    }

    /// Sends a canonical 48-byte `AvatarPacket` over an unreliable QUIC datagram.
    pub fn send_avatar_packet(&self, packet: &AvatarPacket) -> Result<(), NetError> {
        self.conn
            .send_datagram(Bytes::copy_from_slice(&packet.encode()))
            .map_err(|e| NetError::Iroh(e.to_string()))
    }

    /// Receives and validates the next canonical 48-byte `AvatarPacket` from unreliable QUIC datagrams.
    pub async fn recv_avatar_packet(&self) -> Result<Option<AvatarPacket>, NetError> {
        let bytes = self
            .conn
            .read_datagram()
            .await
            .map_err(|e| NetError::Iroh(e.to_string()))?;
        Ok(AvatarPacket::decode(&bytes))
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
