//! Area-of-Interest (AoI) distance tiering, deterministic hysteresis, K-peer
//! connection capping, and grace-period teardown for direct avatar datagram links.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

/// Distance-based Area-of-Interest tier for a remote avatar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AoiTier {
    /// 0–15 m: direct QUIC datagrams at full rate (20–30 Hz).
    Close,
    /// 15–50 m: direct QUIC datagrams at reduced rate (10 Hz).
    Mid,
    /// 50 m+: coarse 1–2 Hz presence over `iroh-gossip` only; no direct datagram link.
    Far,
}

/// Configuration for AoI tier boundaries, hysteresis, send rates, and connection lifecycle.
#[derive(Debug, Clone)]
pub struct AoiConfig {
    /// Enter `Close` tier when distance <= `close_enter_m` (default 14.0 m).
    pub close_enter_m: f32,
    /// Exit `Close` tier to `Mid` when distance >= `close_exit_m` (default 16.0 m).
    pub close_exit_m: f32,
    /// Enter `Mid` (direct link eligible) when distance <= `mid_enter_m` (default 48.0 m).
    pub mid_enter_m: f32,
    /// Exit `Mid` to `Far` when distance >= `mid_exit_m` (default 52.0 m).
    pub mid_exit_m: f32,
    /// Maximum concurrent direct QUIC datagram peer links (default K = 6).
    pub max_direct_peers: usize,
    /// Direct datagram send rate for `Close` peers in Hz (20–30 Hz, default 20.0 Hz).
    pub close_rate_hz: f32,
    /// Direct datagram send rate for `Mid` peers in Hz (default 10.0 Hz).
    pub mid_rate_hz: f32,
    /// Coarse presence heartbeat rate over `iroh-gossip` in Hz (1–2 Hz, default 1.0 Hz).
    pub presence_rate_hz: f32,
    /// Grace period before closing an idle/out-of-range direct connection.
    pub disconnect_grace: Duration,
    /// Presence timeout after which a silent peer is treated as disconnected.
    pub presence_timeout: Duration,
    /// Distance hysteresis bonus (meters) given to currently connected peers when
    /// competing at the `K`-th rank boundary so peers don't flap connections.
    pub rank_hysteresis_m: f32,
}

impl Default for AoiConfig {
    fn default() -> Self {
        Self {
            close_enter_m: 14.0,
            close_exit_m: 16.0,
            mid_enter_m: 48.0,
            mid_exit_m: 52.0,
            max_direct_peers: 6,
            close_rate_hz: 20.0,
            mid_rate_hz: 10.0,
            presence_rate_hz: 1.0,
            disconnect_grace: Duration::from_secs(3),
            presence_timeout: Duration::from_secs(6),
            rank_hysteresis_m: 1.5,
        }
    }
}

impl AoiConfig {
    /// Returns the send interval for a direct datagram peer in the given tier,
    /// or `None` for `AoiTier::Far`.
    pub fn send_interval(&self, tier: AoiTier) -> Option<Duration> {
        match tier {
            AoiTier::Close => Some(Duration::from_secs_f32(1.0 / self.close_rate_hz.max(1.0))),
            AoiTier::Mid => Some(Duration::from_secs_f32(1.0 / self.mid_rate_hz.max(1.0))),
            AoiTier::Far => None,
        }
    }

    /// Returns the gossip presence heartbeat interval.
    pub fn presence_interval(&self) -> Duration {
        Duration::from_secs_f32(1.0 / self.presence_rate_hz.clamp(1.0, 2.0))
    }
}

/// Lifecycle action emitted by `AoiManager::reconcile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AoiAction<P> {
    /// Open a direct QUIC datagram connection to `peer` at the given tier.
    Connect { peer: P, tier: AoiTier },
    /// Update the send-rate tier of an already-connected direct peer.
    UpdateTier { peer: P, tier: AoiTier },
    /// Close the direct QUIC datagram connection to `peer`.
    Disconnect { peer: P },
}

/// Tracked state for a single remote peer in the presence table.
#[derive(Debug, Clone)]
pub struct PeerEntry {
    pub pos: [f32; 3],
    pub last_seq: u32,
    pub last_seen: Instant,
    pub tier: AoiTier,
    pub direct_connected: bool,
    pub active_tier: Option<AoiTier>,
    /// True when the peer has been marked disconnected from the gossip topic.
    pub disconnected: bool,
    /// If `Some(deadline)`, this peer is no longer eligible for a direct link
    /// and will be disconnected once `now >= deadline`.
    pub grace_until: Option<Instant>,
}

/// Euclidean distance between two 3D positions.
pub fn distance_m(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Computes the next `AoiTier` from the current tier and distance using
/// deterministic hysteresis margins so peers near 15 m or 50 m do not flap.
pub fn classify_tier_with_hysteresis(current: AoiTier, dist_m: f32, cfg: &AoiConfig) -> AoiTier {
    match current {
        AoiTier::Close => {
            if dist_m >= cfg.mid_exit_m {
                AoiTier::Far
            } else if dist_m >= cfg.close_exit_m {
                AoiTier::Mid
            } else {
                AoiTier::Close
            }
        }
        AoiTier::Mid => {
            if dist_m <= cfg.close_enter_m {
                AoiTier::Close
            } else if dist_m >= cfg.mid_exit_m {
                AoiTier::Far
            } else {
                AoiTier::Mid
            }
        }
        AoiTier::Far => {
            if dist_m <= cfg.close_enter_m {
                AoiTier::Close
            } else if dist_m <= cfg.mid_enter_m {
                AoiTier::Mid
            } else {
                AoiTier::Far
            }
        }
    }
}

/// Manages the remote peer presence table, pairwise distances, AoI tiers,
/// K-peer direct connection cap, and grace-period teardown.
#[derive(Debug)]
pub struct AoiManager<P: Eq + Hash + Ord + Clone> {
    config: AoiConfig,
    local_pos: [f32; 3],
    peers: HashMap<P, PeerEntry>,
}

impl<P: Eq + Hash + Ord + Clone> AoiManager<P> {
    pub fn new(config: AoiConfig, initial_local_pos: [f32; 3]) -> Self {
        Self {
            config,
            local_pos: initial_local_pos,
            peers: HashMap::new(),
        }
    }

    pub fn config(&self) -> &AoiConfig {
        &self.config
    }

    pub fn set_local_pos(&mut self, pos: [f32; 3]) {
        self.local_pos = pos;
    }

    pub fn local_pos(&self) -> [f32; 3] {
        self.local_pos
    }

    /// Updates or inserts a remote peer from a coarse gossip presence heartbeat.
    /// Ignores stale heartbeats (`seq <= last_seq` for an existing peer).
    pub fn update_presence(&mut self, peer: P, pos: [f32; 3], seq: u32, now: Instant) -> bool {
        if let Some(entry) = self.peers.get_mut(&peer) {
            if seq <= entry.last_seq {
                return false;
            }
            entry.pos = pos;
            entry.last_seq = seq;
            entry.last_seen = now;
            entry.disconnected = false;
            true
        } else {
            let dist = distance_m(self.local_pos, pos);
            let initial_tier = classify_tier_with_hysteresis(AoiTier::Far, dist, &self.config);
            self.peers.insert(
                peer,
                PeerEntry {
                    pos,
                    last_seq: seq,
                    last_seen: now,
                    tier: initial_tier,
                    direct_connected: false,
                    active_tier: None,
                    disconnected: false,
                    grace_until: None,
                },
            );
            true
        }
    }

    /// Updates a peer's position directly from an accepted `AvatarPacket` datagram.
    pub fn update_direct_pos(&mut self, peer: &P, pos: [f32; 3], now: Instant) {
        if let Some(entry) = self.peers.get_mut(peer) {
            entry.pos = pos;
            entry.last_seen = now;
        }
    }

    /// Marks a peer as having disconnected from the gossip topic so its direct
    /// link is torn down on the next reconciliation (after grace period or immediately
    /// if `immediate == true`).
    pub fn mark_gossip_disconnected(&mut self, peer: &P, now: Instant, immediate: bool) {
        if let Some(entry) = self.peers.get_mut(peer) {
            entry.disconnected = true;
            entry.tier = AoiTier::Far;
            if immediate {
                entry.grace_until = Some(now);
            } else if entry.grace_until.is_none() {
                entry.grace_until = Some(now + self.config.disconnect_grace);
            }
        }
    }

    /// Removes a peer completely (e.g. after disconnect completed).
    pub fn remove_peer(&mut self, peer: &P) {
        self.peers.remove(peer);
    }

    /// Returns a snapshot of the current peer table.
    pub fn peers(&self) -> &HashMap<P, PeerEntry> {
        &self.peers
    }

    /// Returns the number of currently connected direct datagram peers.
    pub fn direct_peer_count(&self) -> usize {
        self.peers.values().filter(|e| e.direct_connected).count()
    }

    /// Recomputes pairwise distances, applies hysteresis, enforces the `K`-peer
    /// cap, and emits deterministic connect / tier-update / disconnect actions.
    pub fn reconcile(&mut self, now: Instant) -> Vec<AoiAction<P>> {
        let mut actions = Vec::new();
        let mut expired_peers = Vec::new();

        // 1. Update tiers with hysteresis and detect timed-out/disconnected presence entries.
        for (peer, entry) in &mut self.peers {
            if entry.disconnected
                || now.duration_since(entry.last_seen) >= self.config.presence_timeout
            {
                entry.tier = AoiTier::Far;
                if entry.direct_connected {
                    if entry.grace_until.is_none() {
                        entry.grace_until = Some(now + self.config.disconnect_grace);
                    }
                } else {
                    expired_peers.push(peer.clone());
                }
                continue;
            }

            let dist = distance_m(self.local_pos, entry.pos);
            entry.tier = classify_tier_with_hysteresis(entry.tier, dist, &self.config);
        }

        // 2. Rank peers eligible for direct links (Close or Mid).
        // Already-connected peers receive a small rank-hysteresis distance bonus
        // so peers hovering near the K-th rank do not flap.
        let mut candidates: Vec<(P, f32, AoiTier)> = self
            .peers
            .iter()
            .filter(|(_, e)| e.tier != AoiTier::Far)
            .map(|(p, e)| {
                let raw_dist = distance_m(self.local_pos, e.pos);
                let effective_dist = if e.direct_connected {
                    (raw_dist - self.config.rank_hysteresis_m).max(0.0)
                } else {
                    raw_dist
                };
                (p.clone(), effective_dist, e.tier)
            })
            .collect();

        candidates.sort_by(|a, b| {
            a.1.partial_cmp(&b.1)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        let desired_set: HashMap<P, AoiTier> = candidates
            .into_iter()
            .take(self.config.max_direct_peers)
            .map(|(p, _, tier)| (p, tier))
            .collect();

        // 3. Process disconnections (grace period expired) and grace-period scheduling.
        for (peer, entry) in &mut self.peers {
            if let Some(&desired_tier) = desired_set.get(peer) {
                // Eligible and within top K: cancel any pending grace period.
                entry.grace_until = None;
                if entry.direct_connected && entry.active_tier != Some(desired_tier) {
                    entry.active_tier = Some(desired_tier);
                    actions.push(AoiAction::UpdateTier {
                        peer: peer.clone(),
                        tier: desired_tier,
                    });
                }
            } else if entry.direct_connected {
                let deadline = *entry
                    .grace_until
                    .get_or_insert(now + self.config.disconnect_grace);
                if now >= deadline {
                    entry.direct_connected = false;
                    entry.active_tier = None;
                    entry.grace_until = None;
                    actions.push(AoiAction::Disconnect { peer: peer.clone() });
                    if now.duration_since(entry.last_seen) >= self.config.presence_timeout {
                        expired_peers.push(peer.clone());
                    }
                }
            }
        }

        // 4. Open new connections up to max_direct_peers (respecting peers still in grace).
        let mut current_connected = self.peers.values().filter(|e| e.direct_connected).count();
        let mut to_connect: Vec<(P, f32, AoiTier)> = desired_set
            .iter()
            .filter_map(|(p, &tier)| {
                let entry = self.peers.get(p)?;
                if !entry.direct_connected {
                    Some((p.clone(), distance_m(self.local_pos, entry.pos), tier))
                } else {
                    None
                }
            })
            .collect();

        to_connect.sort_by(|a, b| {
            a.1.partial_cmp(&b.1)
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        for (peer, _, tier) in to_connect {
            if current_connected >= self.config.max_direct_peers {
                break;
            }
            if let Some(entry) = self.peers.get_mut(&peer) {
                entry.direct_connected = true;
                entry.active_tier = Some(tier);
                entry.grace_until = None;
                current_connected += 1;
                actions.push(AoiAction::Connect { peer, tier });
            }
        }

        for p in expired_peers {
            if let Some(entry) = self.peers.get(&p) {
                if !entry.direct_connected {
                    self.peers.remove(&p);
                }
            }
        }

        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hysteresis_prevents_boundary_flapping() {
        let cfg = AoiConfig::default();

        // Starting Far: does not enter Mid until <= 48m
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Far, 51.0, &cfg),
            AoiTier::Far
        );
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Far, 49.0, &cfg),
            AoiTier::Far
        );
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Far, 48.0, &cfg),
            AoiTier::Mid
        );

        // Once Mid: stays Mid across 48..52m deadband
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Mid, 49.5, &cfg),
            AoiTier::Mid
        );
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Mid, 51.9, &cfg),
            AoiTier::Mid
        );
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Mid, 52.0, &cfg),
            AoiTier::Far
        );

        // Mid -> Close requires <= 14m; Close -> Mid requires >= 16m
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Mid, 15.0, &cfg),
            AoiTier::Mid
        );
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Mid, 14.0, &cfg),
            AoiTier::Close
        );
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Close, 15.0, &cfg),
            AoiTier::Close
        );
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Close, 15.9, &cfg),
            AoiTier::Close
        );
        assert_eq!(
            classify_tier_with_hysteresis(AoiTier::Close, 16.0, &cfg),
            AoiTier::Mid
        );
    }

    #[test]
    fn k_peer_cap_and_grace_period_teardown() {
        let cfg = AoiConfig {
            max_direct_peers: 6,
            disconnect_grace: Duration::from_secs(3),
            presence_timeout: Duration::from_secs(10),
            ..Default::default()
        };
        let t0 = Instant::now();
        let mut mgr = AoiManager::new(cfg, [0.0, 0.0, 0.0]);

        // Add 10 peers at distances 5m, 10m, 15m, ..., 45m, 60m
        for i in 1..=10_u32 {
            let dist = if i <= 9 { i as f32 * 5.0 } else { 60.0 };
            mgr.update_presence(i, [dist, 0.0, 0.0], 1, t0);
        }

        let actions = mgr.reconcile(t0);
        assert_eq!(mgr.direct_peer_count(), 6);
        let connected: Vec<u32> = actions
            .iter()
            .filter_map(|a| match a {
                AoiAction::Connect { peer, .. } => Some(*peer),
                _ => None,
            })
            .collect();
        assert_eq!(connected, vec![1, 2, 3, 4, 5, 6]);

        // Move peer 1 beyond 52m (exit Mid hysteresis)
        let t1 = t0 + Duration::from_secs(1);
        mgr.update_presence(1, [60.0, 0.0, 0.0], 2, t1);
        let actions_grace = mgr.reconcile(t1);
        // Still within 3s grace period -> not disconnected yet
        assert!(actions_grace.is_empty());
        assert_eq!(mgr.direct_peer_count(), 6);

        // After 3s grace period -> peer 1 disconnects and peer 7 connects
        let t2 = t1 + Duration::from_secs(3);
        // Keep presence fresh for other peers
        for i in 2..=10_u32 {
            let dist = if i <= 9 { i as f32 * 5.0 } else { 60.0 };
            mgr.update_presence(i, [dist, 0.0, 0.0], 2, t2);
        }
        let actions_after = mgr.reconcile(t2);
        assert!(actions_after.contains(&AoiAction::Disconnect { peer: 1 }));
        assert!(actions_after.contains(&AoiAction::Connect {
            peer: 7,
            tier: AoiTier::Mid
        }));
        assert_eq!(mgr.direct_peer_count(), 6);
    }
}
