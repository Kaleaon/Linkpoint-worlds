use std::fmt;

use iroh::EndpointId;
use loro::LoroDoc;

use crate::acl::{AclState, Role, TokenError};
use crate::crdt::{peer_id_for_endpoint, AuthorizedWorldCrdt};
use crate::envelope::{DiffKind, SignedDiffEnvelope, MAX_DIFF_BYTES};

/// Categorized reason an incoming CRDT diff was dropped before `LoroDoc::import`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModerationReason {
    PayloadTooLarge {
        size: usize,
        max: usize,
    },
    InvalidEnvelopeSignature,
    StaleAclEpoch {
        envelope_epoch: u64,
        current_epoch: u64,
    },
    HostOnlyOperation {
        kind: DiffKind,
    },
    MissingCapabilityToken,
    InvalidCapabilityToken(String),
    EpochMismatchWithToken {
        envelope_epoch: u64,
        token_epoch: u64,
    },
    RevokedPeer,
    MalformedLoroBlob(String),
    UnauthorizedSnapshotFromNonHost,
    ForgedPeerId {
        expected_peer_id: u64,
        found_peer_id: u64,
    },
    UnauthorizedAclMutation,
    ImportFailed(String),
}

/// Structured moderation event emitted whenever an invalid or unauthorized diff is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModerationEvent {
    pub author_id: EndpointId,
    pub acl_epoch: u64,
    pub kind: DiffKind,
    pub reason: ModerationReason,
}

impl fmt::Display for ModerationEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[MODERATION] dropped {:?} from {} (epoch {}): {:?}",
            self.kind, self.author_id, self.acl_epoch, self.reason
        )
    }
}

/// Outcome of verifying and importing an incoming `SignedDiffEnvelope`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportOutcome {
    Imported {
        kind: DiffKind,
        author_id: EndpointId,
        acl_epoch: u64,
        bytes_len: usize,
    },
    RestoredCheckpoint {
        author_id: EndpointId,
        acl_epoch: u64,
        bytes_len: usize,
    },
}

/// Verify an incoming `SignedDiffEnvelope` against a `LoroDoc`, host identity, and `AclState`
/// **before** calling `LoroDoc::import`.
///
/// Enforces payload size cap, Ed25519 signature, revocation epoch, host-only operation rules,
/// capability token verification, non-host snapshot rejection, Loro `PeerID` binding, and
/// `acl` container immutability.
pub fn verify_envelope_for_doc(
    doc: &LoroDoc,
    host_id: EndpointId,
    acl: &AclState,
    envelope: &SignedDiffEnvelope,
    now_unix_secs: u64,
) -> Result<(), ModerationEvent> {
    let make_event = |reason: ModerationReason| ModerationEvent {
        author_id: envelope.author_id,
        acl_epoch: envelope.acl_epoch,
        kind: envelope.kind,
        reason,
    };

    // 1. Enforce payload size cap before any expensive parsing or import.
    if envelope.diff_bytes.len() > MAX_DIFF_BYTES {
        return Err(make_event(ModerationReason::PayloadTooLarge {
            size: envelope.diff_bytes.len(),
            max: MAX_DIFF_BYTES,
        }));
    }

    // 2. Verify author's Ed25519 signature over the entire envelope.
    if envelope.verify_signature().is_err() {
        return Err(make_event(ModerationReason::InvalidEnvelopeSignature));
    }

    let current_epoch = acl.acl_epoch;

    // 3. Reject replayed / stale epochs.
    if envelope.acl_epoch < current_epoch {
        return Err(make_event(ModerationReason::StaleAclEpoch {
            envelope_epoch: envelope.acl_epoch,
            current_epoch,
        }));
    }

    // 4. Host-signed updates are authoritative for all DiffKinds.
    if envelope.author_id == host_id {
        return Ok(());
    }

    // 5. Non-host peers may ONLY submit IncrementalDiff envelopes.
    if envelope.kind.requires_host() {
        return Err(make_event(ModerationReason::HostOnlyOperation {
            kind: envelope.kind,
        }));
    }

    // 6. Verify host-signed CapabilityToken.
    let Some(token) = &envelope.capability else {
        return Err(make_event(ModerationReason::MissingCapabilityToken));
    };

    if let Err(err) = token.verify(&host_id, &envelope.author_id, current_epoch, now_unix_secs) {
        let reason = match err {
            TokenError::RevokedEpoch { .. } => ModerationReason::RevokedPeer,
            other => ModerationReason::InvalidCapabilityToken(other.to_string()),
        };
        return Err(make_event(reason));
    }

    if envelope.acl_epoch != token.acl_epoch {
        return Err(make_event(ModerationReason::EpochMismatchWithToken {
            envelope_epoch: envelope.acl_epoch,
            token_epoch: token.acl_epoch,
        }));
    }

    // If the host's ACL map already records this peer as Visitor at or above token.acl_epoch,
    // reject as revoked.
    if let Some(&Role::Visitor) = acl.roles.get(&envelope.author_id) {
        if current_epoch >= token.acl_epoch {
            return Err(make_event(ModerationReason::RevokedPeer));
        }
    }

    // 7. Inspect Loro blob metadata BEFORE import:
    //    - Reject snapshots from non-host peers.
    //    - Verify every contributing LoroDoc PeerID matches peer_id_for_endpoint(&author_id).
    let meta = LoroDoc::decode_import_blob_meta(&envelope.diff_bytes, true)
        .map_err(|e| make_event(ModerationReason::MalformedLoroBlob(e.to_string())))?;

    if meta.mode.is_snapshot() {
        return Err(make_event(
            ModerationReason::UnauthorizedSnapshotFromNonHost,
        ));
    }

    let expected_peer_id = peer_id_for_endpoint(&envelope.author_id);
    for (&peer_id, &end_cnt) in meta.partial_end_vv.iter() {
        let start_cnt = meta.partial_start_vv.get(&peer_id).copied().unwrap_or(0);
        if end_cnt > start_cnt && peer_id != expected_peer_id {
            return Err(make_event(ModerationReason::ForgedPeerId {
                expected_peer_id,
                found_peer_id: peer_id,
            }));
        }
    }

    // 8. Stage import on a forked LoroDoc to guarantee non-host diffs NEVER mutate `acl`.
    let acl_before = doc.get_map("acl").get_deep_value();
    let staged = doc.fork();
    staged
        .import(&envelope.diff_bytes)
        .map_err(|e| make_event(ModerationReason::ImportFailed(e.to_string())))?;
    let acl_after = staged.get_map("acl").get_deep_value();
    if acl_before != acl_after {
        return Err(make_event(ModerationReason::UnauthorizedAclMutation));
    }

    Ok(())
}

/// Verify an incoming `SignedDiffEnvelope` (signature, capability token, issuer, revocation epoch,
/// Loro peer-ID binding, and `acl` container immutability) **before** calling `LoroDoc::import`.
pub fn verify_and_import_envelope(
    world: &mut AuthorizedWorldCrdt,
    envelope: &SignedDiffEnvelope,
    now_unix_secs: u64,
) -> Result<ImportOutcome, ModerationEvent> {
    let make_event = |reason: ModerationReason| ModerationEvent {
        author_id: envelope.author_id,
        acl_epoch: envelope.acl_epoch,
        kind: envelope.kind,
        reason,
    };

    verify_envelope_for_doc(
        &world.doc,
        world.host_id(),
        world.acl_state(),
        envelope,
        now_unix_secs,
    )?;

    if envelope.author_id == world.host_id() {
        if envelope.kind == DiffKind::CheckpointRestore {
            world
                .replace_doc_from_host_restore(&envelope.diff_bytes)
                .map_err(|e| make_event(ModerationReason::ImportFailed(e.to_string())))?;
            return Ok(ImportOutcome::RestoredCheckpoint {
                author_id: envelope.author_id,
                acl_epoch: world.acl_epoch(),
                bytes_len: envelope.diff_bytes.len(),
            });
        }

        world
            .doc
            .import(&envelope.diff_bytes)
            .map_err(|e| make_event(ModerationReason::ImportFailed(e.to_string())))?;
        world.sync_acl_from_doc();

        return Ok(ImportOutcome::Imported {
            kind: envelope.kind,
            author_id: envelope.author_id,
            acl_epoch: world.acl_epoch(),
            bytes_len: envelope.diff_bytes.len(),
        });
    }

    // All verification checks passed — import into live LoroDoc.
    world
        .doc
        .import(&envelope.diff_bytes)
        .map_err(|e| make_event(ModerationReason::ImportFailed(e.to_string())))?;

    Ok(ImportOutcome::Imported {
        kind: envelope.kind,
        author_id: envelope.author_id,
        acl_epoch: envelope.acl_epoch,
        bytes_len: envelope.diff_bytes.len(),
    })
}
