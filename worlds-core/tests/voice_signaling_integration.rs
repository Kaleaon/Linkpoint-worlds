use std::str::FromStr;
use std::time::Duration;

use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId};
use iroh_tickets::endpoint::EndpointTicket;
use worlds_core::{
    send_voice_signal, send_voice_signals, AdmittedPeers, AvatarDatagram, AvatarFlags,
    ListenerPose, VoiceConfig, VoiceConnectionStatus, VoiceSession, VoiceSignalPayload,
    AVATAR_DATAGRAM_BYTES, VOICE_SIGNAL_ALPN,
};

struct VoiceTestPeer {
    endpoint: Endpoint,
    router: Router,
    voice: VoiceSession,
}

impl VoiceTestPeer {
    async fn spawn(lookup: &MemoryLookup, config: VoiceConfig) -> Self {
        let endpoint = Endpoint::builder(presets::Minimal)
            .address_lookup(lookup.clone())
            .bind()
            .await
            .expect("bind minimal iroh endpoint");

        lookup.add_endpoint_info(endpoint.addr());

        let admitted = AdmittedPeers::new();
        let (voice, handler) = VoiceSession::new(endpoint.clone(), admitted, config);

        let router = Router::builder(endpoint.clone())
            .accept(VOICE_SIGNAL_ALPN, handler)
            .spawn();

        Self {
            endpoint,
            router,
            voice,
        }
    }

    fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    async fn shutdown(self) {
        let _ = self.router.shutdown().await;
    }
}

/// Acceptance Criterion:
/// Two viewers negotiate a WebRTC audio session (SDP offer, SDP answer, ICE candidates)
/// over authenticated `iroh` control streams after joining by `EndpointTicket`, with no
/// central signaling server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_two_peers_negotiate_webrtc_over_authenticated_iroh_ticket() {
    let lookup = MemoryLookup::new();
    let mut host = VoiceTestPeer::spawn(&lookup, VoiceConfig::default()).await;
    let mut guest = VoiceTestPeer::spawn(&lookup, VoiceConfig::default()).await;

    // Guest joins using host's EndpointTicket string (no external signaling server).
    let ticket_str = EndpointTicket::new(host.endpoint.addr()).to_string();
    let parsed_ticket = EndpointTicket::from_str(&ticket_str).expect("parse ticket");
    let host_id = parsed_ticket.endpoint_addr().id;
    assert_eq!(host_id, host.id());

    // Mutual admission bound to Ed25519 peer keys.
    host.voice.admit_peer(guest.id());
    guest.voice.admit_peer(host_id);

    // 1. Guest sends SDP Offer + ICE candidate over authenticated bi-stream.
    let offer = VoiceSignalPayload::SdpOffer {
        sdp: "v=0\r\no=- 1001 2 IN IP4 127.0.0.1\r\ns=linkpoint-voice\r\n".to_owned(),
    };
    let ice_guest = VoiceSignalPayload::IceCandidate {
        candidate: "candidate:1 1 UDP 2122252543 192.0.2.10 51234 typ host".to_owned(),
        sdp_mid: Some("audio".to_owned()),
        sdp_mline_index: Some(0),
    };
    send_voice_signals(
        &guest.endpoint,
        host_id,
        &[offer.clone(), ice_guest.clone()],
        &VoiceConfig::default(),
    )
    .await
    .expect("guest sends offer and ice");

    let recv1 = tokio::time::timeout(Duration::from_secs(3), host.voice.recv_signal())
        .await
        .expect("host receives offer")
        .expect("signal channel open");
    assert_eq!(recv1.from, guest.id());
    assert_eq!(recv1.payload, offer);

    let recv2 = tokio::time::timeout(Duration::from_secs(3), host.voice.recv_signal())
        .await
        .expect("host receives ice")
        .expect("signal channel open");
    assert_eq!(recv2.from, guest.id());
    assert_eq!(recv2.payload, ice_guest);

    // 2. Host replies with SDP Answer + ICE candidate back to guest.
    let answer = VoiceSignalPayload::SdpAnswer {
        sdp: "v=0\r\no=- 2002 2 IN IP4 127.0.0.1\r\ns=linkpoint-voice\r\n".to_owned(),
    };
    let ice_host = VoiceSignalPayload::IceCandidate {
        candidate: "candidate:2 1 UDP 2122252543 198.51.100.20 52345 typ host".to_owned(),
        sdp_mid: Some("audio".to_owned()),
        sdp_mline_index: Some(0),
    };
    host.voice
        .send_signal(guest.id(), &answer)
        .await
        .expect("host sends answer");
    host.voice
        .send_signal(guest.id(), &ice_host)
        .await
        .expect("host sends ice");

    let guest_recv1 = tokio::time::timeout(Duration::from_secs(3), guest.voice.recv_signal())
        .await
        .expect("guest receives answer")
        .expect("signal channel open");
    assert_eq!(guest_recv1.from, host.id());
    assert_eq!(guest_recv1.payload, answer);

    let guest_recv2 = tokio::time::timeout(Duration::from_secs(3), guest.voice.recv_signal())
        .await
        .expect("guest receives ice")
        .expect("signal channel open");
    assert_eq!(guest_recv2.from, host.id());
    assert_eq!(guest_recv2.payload, ice_host);

    assert_eq!(host.voice.metrics().signals_received(), 2);
    assert_eq!(host.voice.metrics().signals_sent(), 2);
    assert_eq!(guest.voice.metrics().signals_received(), 2);

    guest.shutdown().await;
    host.shutdown().await;
}

/// Guardrail test:
/// Unadmitted peers are rejected before any signaling payload is accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_unadmitted_peer_voice_signaling_rejected() {
    let lookup = MemoryLookup::new();
    let host = VoiceTestPeer::spawn(&lookup, VoiceConfig::default()).await;
    let intruder = VoiceTestPeer::spawn(&lookup, VoiceConfig::default()).await;

    let offer = VoiceSignalPayload::SdpOffer {
        sdp: "v=0\r\ns=intruder\r\n".to_owned(),
    };

    let err = send_voice_signal(
        &intruder.endpoint,
        host.id(),
        &offer,
        &VoiceConfig {
            stream_timeout: Duration::from_secs(2),
            ..VoiceConfig::default()
        },
    )
    .await
    .expect_err("unadmitted peer must be rejected");
    assert!(
        !err.to_string().is_empty(),
        "expected non-empty rejection error"
    );

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(host.voice.metrics().signals_received(), 0);
    assert_eq!(host.voice.metrics().rejected_unauthorized(), 1);

    intruder.shutdown().await;
    host.shutdown().await;
}

/// Acceptance Criterion:
/// Toggling local mute immediately stops audio transmission and clears the `voice-active`
/// flag in 48-byte avatar datagrams.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_local_mute_clears_voice_active_datagram_flag_immediately() {
    let lookup = MemoryLookup::new();
    let speaker = VoiceTestPeer::spawn(&lookup, VoiceConfig::default()).await;
    let listener = VoiceTestPeer::spawn(&lookup, VoiceConfig::default()).await;

    listener.voice.admit_peer(speaker.id());

    // Default state: joined muted, so even with VAD active, voice-active bit is cleared.
    speaker.voice.set_voice_activity(true);
    let dgram_initial = speaker.voice.build_local_avatar_datagram(
        [0.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0],
        1,
        AvatarFlags::GROUNDED,
    );
    assert!(!dgram_initial.is_voice_active());

    // Unmute -> voice-active bit is immediately set in the 48-byte datagram.
    speaker.voice.set_muted(false);
    let dgram_speaking = speaker.voice.build_local_avatar_datagram(
        [0.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0],
        2,
        AvatarFlags::GROUNDED,
    );
    let encoded = dgram_speaking.encode();
    assert_eq!(encoded.len(), AVATAR_DATAGRAM_BYTES);
    let decoded = AvatarDatagram::decode(&encoded).expect("decode speaking datagram");
    assert!(decoded.is_voice_active());
    listener
        .voice
        .ingest_peer_avatar_datagram(speaker.id(), &decoded);
    assert!(listener.voice.state().peers[&speaker.id()].speaking);

    // Toggle local mute -> immediately clears voice-active bit even while VAD is still true.
    let now_muted = speaker.voice.toggle_mute();
    assert!(now_muted);
    let dgram_muted = speaker.voice.build_local_avatar_datagram(
        [0.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0],
        3,
        AvatarFlags::GROUNDED,
    );
    assert!(!dgram_muted.is_voice_active());
    listener
        .voice
        .ingest_peer_avatar_datagram(speaker.id(), &dgram_muted);
    assert!(!listener.voice.state().peers[&speaker.id()].speaking);

    // Push-to-talk mode: only transmits while PTT is held.
    speaker.voice.set_muted(false);
    speaker.voice.set_push_to_talk(true);
    let dgram_ptt_off = speaker.voice.build_local_avatar_datagram(
        [0.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0],
        4,
        AvatarFlags::GROUNDED,
    );
    assert!(!dgram_ptt_off.is_voice_active());

    speaker.voice.set_ptt_active(true);
    let dgram_ptt_on = speaker.voice.build_local_avatar_datagram(
        [0.0, 64.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 0.0],
        5,
        AvatarFlags::GROUNDED,
    );
    assert!(dgram_ptt_on.is_voice_active());

    listener.shutdown().await;
    speaker.shutdown().await;
}

/// Acceptance Criteria:
/// - Moving away from a speaking peer on a sphere planet smoothly attenuates and pans their voice
///   in the listener's local tangent frame.
/// - Swarm worlds in B3 cap active full-mesh WebRTC peer connections (nearest 12 peers) and
///   support per-peer mute/volume + deafen controls.
/// - Denying microphone permission or losing WebRTC connectivity degrades gracefully to text chat
///   without disconnecting the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_swarm_mesh_cap_spatial_attenuation_and_graceful_degradation() {
    let lookup = MemoryLookup::new();
    let cfg = VoiceConfig {
        max_voice_peers: 12,
        ..VoiceConfig::default()
    };
    let listener = VoiceTestPeer::spawn(&lookup, cfg.clone()).await;

    // Spawn 16 peers positioned at increasing distances along the sphere tangent plane.
    let mut peers = Vec::with_capacity(16);
    let mut positions = Vec::with_capacity(16);
    for i in 0..16usize {
        let p = VoiceTestPeer::spawn(&lookup, cfg.clone()).await;
        listener.voice.admit_peer(p.id());
        // Alternate right (+X) and left (-X) at increasing distances from north pole (0, 64, 0).
        let dist = (i as f32 + 1.0) * 2.5;
        let x = if i % 2 == 0 { dist } else { -dist };
        positions.push((p.id(), [x, 64.0, 0.0]));
        peers.push(p);
    }

    let listener_pose = ListenerPose {
        position: [0.0, 64.0, 0.0],
        orientation: [0.0, 0.0, 0.0, 1.0],
        up: [0.0, 1.0, 0.0],
    };

    let evicted = listener
        .voice
        .update_spatial_and_mesh_cap(listener_pose, &positions);
    assert!(
        evicted.is_empty(),
        "first frame should not evict prior peers"
    );

    let state = listener.voice.state();
    assert_eq!(state.active_peer_count, 12);
    assert_eq!(state.max_voice_peers, 12);

    // Nearest 12 peers are within the cap and have decreasing spatial gain; farthest 4 are capped.
    let mut prev_gain = f32::INFINITY;
    for (idx, p) in peers.iter().enumerate() {
        let pstate = &state.peers[&p.id()];
        let spatial = pstate.spatial.expect("spatial computed");
        if idx < 12 {
            assert!(pstate.within_mesh_cap, "peer {idx} should be within cap");
            assert!(
                spatial.gain <= prev_gain && spatial.gain > 0.0,
                "peer {idx} gain {} should smoothly attenuate from {prev_gain}",
                spatial.gain
            );
            prev_gain = spatial.gain;
            if idx % 2 == 0 {
                assert!(spatial.pan > 0.9, "peer {idx} should pan right");
            } else {
                assert!(spatial.pan < -0.9, "peer {idx} should pan left");
            }
        } else {
            assert!(!pstate.within_mesh_cap, "peer {idx} should be outside cap");
            assert_eq!(spatial.gain, 0.0, "capped peer {idx} must be silenced");
        }
    }

    // Per-peer mute silences only peer 0 while leaving peer 1 audible.
    listener.voice.set_peer_muted(peers[0].id(), true);
    listener
        .voice
        .update_spatial_and_mesh_cap(listener_pose, &positions);
    let state_after_peer_mute = listener.voice.state();
    assert_eq!(
        state_after_peer_mute.peers[&peers[0].id()]
            .spatial
            .unwrap()
            .gain,
        0.0
    );
    assert!(
        state_after_peer_mute.peers[&peers[1].id()]
            .spatial
            .unwrap()
            .gain
            > 0.0
    );

    // Deafen silences all remote peers and stops local transmission.
    listener.voice.set_muted(false);
    listener.voice.set_voice_activity(true);
    assert!(listener.voice.state().local_mic.transmitting);
    listener.voice.set_deafened(true);
    assert!(!listener.voice.state().local_mic.transmitting);
    let deaf_state = listener.voice.state();
    for p in &peers {
        assert_eq!(deaf_state.peers[&p.id()].spatial.unwrap().gain, 0.0);
    }
    listener.voice.set_deafened(false);

    // Graceful degradation on microphone permission denial & retry without dropping endpoint.
    listener.voice.report_mic_permission_denied();
    assert_eq!(
        listener.voice.state().status,
        VoiceConnectionStatus::PermissionDenied
    );
    assert!(!listener.voice.state().local_mic.transmitting);

    listener
        .voice
        .report_voice_error("ICE failed behind symmetric NAT");
    assert!(matches!(
        listener.voice.state().status,
        VoiceConnectionStatus::Degraded { .. }
    ));

    // Retry recovers cleanly without leaving the world.
    listener.voice.retry_voice();
    assert_eq!(
        listener.voice.state().status,
        VoiceConnectionStatus::Connected
    );

    for p in peers {
        p.shutdown().await;
    }
    listener.shutdown().await;
}

/// Success Metric 2:
/// Up to 8 peers in a B3 swarm world exchange authenticated WebRTC signaling over iroh,
/// observe active-speaker indicators via 48-byte avatar datagrams, and exercise mute controls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_8_peer_swarm_voice_signaling_and_active_speaker_indicators() {
    let lookup = MemoryLookup::new();
    let cfg = VoiceConfig::default();

    let mut peers = Vec::with_capacity(8);
    for _ in 0..8 {
        peers.push(VoiceTestPeer::spawn(&lookup, cfg.clone()).await);
    }

    // Mutually admit all 8 swarm peers.
    let ids: Vec<EndpointId> = peers.iter().map(|p| p.id()).collect();
    for (i, peer) in peers.iter().enumerate() {
        for (j, &other_id) in ids.iter().enumerate() {
            if i != j {
                peer.voice.admit_peer(other_id);
            }
        }
    }

    // Peer 0 negotiates WebRTC offers with all 7 other peers over authenticated iroh streams.
    for target in &ids[1..] {
        let offer = VoiceSignalPayload::SdpOffer {
            sdp: format!("v=0\r\ns=swarm-offer-to-{target}\r\n"),
        };
        peers[0]
            .voice
            .send_signal(*target, &offer)
            .await
            .expect("peer 0 sends offer to swarm peer");
    }

    // Every other peer receives peer 0's offer with authenticated sender ID and replies with an answer.
    for peer in &mut peers[1..] {
        let incoming = tokio::time::timeout(Duration::from_secs(3), peer.voice.recv_signal())
            .await
            .expect("swarm peer receives offer")
            .expect("signal channel open");
        assert_eq!(incoming.from, ids[0]);
        assert!(matches!(
            incoming.payload,
            VoiceSignalPayload::SdpOffer { .. }
        ));

        let answer = VoiceSignalPayload::SdpAnswer {
            sdp: format!("v=0\r\ns=swarm-answer-from-{}\r\n", peer.id()),
        };
        peer.voice
            .send_signal(ids[0], &answer)
            .await
            .expect("swarm peer sends answer");
    }

    // Peer 0 receives all 7 answers from distinct authenticated peers.
    let mut answered_peers = std::collections::HashSet::new();
    for _ in 0..7 {
        let incoming = tokio::time::timeout(Duration::from_secs(3), peers[0].voice.recv_signal())
            .await
            .expect("peer 0 receives answer")
            .expect("signal channel open");
        assert!(matches!(
            incoming.payload,
            VoiceSignalPayload::SdpAnswer { .. }
        ));
        answered_peers.insert(incoming.from);
    }
    assert_eq!(answered_peers.len(), 7);

    // Peers 1 and 2 speak (unmuted + VAD), peer 3 remains muted; peer 0 ingests 48B datagrams.
    peers[1].voice.set_muted(false);
    peers[1].voice.set_voice_activity(true);
    peers[2].voice.set_muted(false);
    peers[2].voice.set_voice_activity(true);
    peers[3].voice.set_voice_activity(true); // still muted

    for idx in 1..8 {
        let dgram = peers[idx].voice.build_local_avatar_datagram(
            [idx as f32 * 3.0, 64.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0],
            10,
            AvatarFlags::GROUNDED,
        );
        let wire = dgram.encode();
        let decoded = AvatarDatagram::decode(&wire).expect("decode 48B swarm datagram");
        peers[0]
            .voice
            .ingest_peer_avatar_datagram(ids[idx], &decoded);
    }

    let p0_state = peers[0].voice.state();
    assert!(p0_state.peers[&ids[1]].speaking);
    assert!(p0_state.peers[&ids[2]].speaking);
    assert!(!p0_state.peers[&ids[3]].speaking);

    for p in peers {
        p.shutdown().await;
    }
}
