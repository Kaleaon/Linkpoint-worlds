use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use loro::{ExportMode, IdSpan, LoroDoc, Subscription, VersionVector};
use tokio::sync::mpsc;

/// Default bounded capacity for outbound local CRDT update notifications.
pub const DEFAULT_DIFF_CHANNEL_CAPACITY: usize = 64;

/// Default flush interval for coalescing bursty local CRDT commits.
pub const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(16);

/// Default maximum payload size (excluding the 1-byte `MSG_CRDT_DIFF` tag)
/// for `iroh-gossip` broadcasts, derived from `iroh_gossip::DEFAULT_MAX_MESSAGE_SIZE`.
pub const DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES: usize = iroh_gossip::DEFAULT_MAX_MESSAGE_SIZE - 1;

/// Configuration for [`OutboundDiffCoalescer`].
#[derive(Debug, Clone, Copy)]
pub struct CoalescerConfig {
    /// Maximum number of local update buffers retained in the bounded channel
    /// before backpressure collapses them via `VersionVector` catch-up.
    pub channel_capacity: usize,
    /// Interval between flush ticks that drain and coalesce queued commits.
    pub flush_interval: Duration,
    /// Optional per-frame payload byte cap (e.g. `DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES`
    /// for `iroh-gossip`). When `None`, coalesced payloads are not split.
    pub max_payload_bytes: Option<usize>,
}

impl CoalescerConfig {
    /// Preset for reliable 1-to-1 QUIC streams (bounded queue, no small-packet split cap).
    pub fn quic_stream() -> Self {
        Self {
            channel_capacity: DEFAULT_DIFF_CHANNEL_CAPACITY,
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            max_payload_bytes: None,
        }
    }

    /// Preset for `iroh-gossip` swarms (bounded queue + message-size splitting).
    pub fn gossip() -> Self {
        Self {
            channel_capacity: DEFAULT_DIFF_CHANNEL_CAPACITY,
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            max_payload_bytes: Some(DEFAULT_GOSSIP_MAX_PAYLOAD_BYTES),
        }
    }
}

/// Bounded outbound CRDT diff coalescer.
///
/// Subscribes to `LoroDoc::subscribe_local_update` using a bounded `mpsc::channel`
/// instead of an unbounded queue. On each flush tick, all pending updates are drained:
/// - If a single commit arrived without backpressure overflow and fits within
///   `max_payload_bytes`, its bytes are forwarded directly.
/// - If multiple commits arrived together (or backpressure caused an overflow),
///   one merged `ExportMode::Updates` payload is exported from the last flushed
///   `VersionVector`.
/// - If `max_payload_bytes` is configured and a payload exceeds the limit, it is
///   split along Loro `IdSpan` boundaries using `ExportMode::UpdatesInRange` so
///   every emitted chunk is a standalone valid Loro update.
pub struct OutboundDiffCoalescer {
    doc: Arc<LoroDoc>,
    rx: mpsc::Receiver<Vec<u8>>,
    overflowed: Arc<AtomicBool>,
    last_sent_vv: Arc<Mutex<VersionVector>>,
    config: CoalescerConfig,
    _subscription: Subscription,
}

impl OutboundDiffCoalescer {
    /// Attach a bounded coalescer to `doc`, initialized at `doc.oplog_vv()`.
    pub fn attach(doc: Arc<LoroDoc>, config: CoalescerConfig) -> Self {
        let capacity = config.channel_capacity.max(1);
        let (tx, rx) = mpsc::channel::<Vec<u8>>(capacity);
        let overflowed = Arc::new(AtomicBool::new(false));
        let overflow_flag = Arc::clone(&overflowed);
        let initial_vv = doc.oplog_vv();

        let subscription = doc.subscribe_local_update(Box::new(move |diff_bytes| {
            match tx.try_send(diff_bytes.to_vec()) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    overflow_flag.store(true, Ordering::Release);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    return false;
                }
            }
            true
        }));

        Self {
            doc,
            rx,
            overflowed,
            last_sent_vv: Arc::new(Mutex::new(initial_vv)),
            config,
            _subscription: subscription,
        }
    }

    /// Record remote operations already present in `doc` (e.g. after `doc.import`)
    /// so subsequent coalesced exports do not redundantly re-send remote ops.
    pub fn advance_remote_vv(&self, vv: &VersionVector) {
        let mut guard = self.last_sent_vv.lock().unwrap();
        guard.merge(vv);
    }

    /// Returns a clone of the shared `last_sent_vv` handle for reader tasks that
    /// call `doc.import` concurrently.
    pub fn shared_last_sent_vv(&self) -> Arc<Mutex<VersionVector>> {
        Arc::clone(&self.last_sent_vv)
    }

    /// Configured flush interval.
    pub fn flush_interval(&self) -> Duration {
        self.config.flush_interval
    }

    /// Wait for the next flush tick or at least one queued update, then drain
    /// all currently queued updates and produce 0..N outbound CRDT payloads.
    ///
    /// Returns `Ok(None)` when the channel is closed and no pending overflow remains.
    pub async fn next_batch(&mut self) -> Result<Option<Vec<Vec<u8>>>> {
        // Wait for either the first queued update or a periodic flush check when
        // backpressure overflowed the channel.
        let first = if self.overflowed.load(Ordering::Acquire) {
            self.rx.try_recv().ok()
        } else {
            match self.rx.recv().await {
                Some(first) => Some(first),
                None => {
                    if !self.overflowed.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    None
                }
            }
        };

        // Allow bursty commits within the same flush window to accumulate before
        // draining, if a non-zero flush interval is configured.
        if !self.config.flush_interval.is_zero() {
            tokio::time::sleep(self.config.flush_interval).await;
        }

        self.drain_and_coalesce(first)
    }

    /// Synchronously drain all currently queued updates and produce coalesced payloads.
    pub fn flush_now(&mut self) -> Result<Vec<Vec<u8>>> {
        let first = self.rx.try_recv().ok();
        Ok(self.drain_and_coalesce(first)?.unwrap_or_default())
    }

    fn drain_and_coalesce(&mut self, first: Option<Vec<u8>>) -> Result<Option<Vec<Vec<u8>>>> {
        let mut drained_count = 0usize;
        let mut single_diff = None;

        if let Some(buf) = first {
            drained_count = 1;
            single_diff = Some(buf);
        }

        while let Ok(buf) = self.rx.try_recv() {
            drained_count += 1;
            // Once we have >1 update we will export one merged `ExportMode::Updates`.
            single_diff = None;
            let _ = buf;
        }

        let did_overflow = self.overflowed.swap(false, Ordering::AcqRel);
        if drained_count == 0 && !did_overflow {
            return Ok(Some(Vec::new()));
        }

        let from_vv = self.last_sent_vv.lock().unwrap().clone();
        let current_vv = self.doc.oplog_vv();

        let payloads = if drained_count == 1 && !did_overflow {
            let diff = single_diff.expect("single_diff set when drained_count == 1");
            match self.config.max_payload_bytes {
                Some(limit) if diff.len() > limit => {
                    export_coalesced_updates(&self.doc, &from_vv, &current_vv, Some(limit))?
                }
                _ => vec![diff],
            }
        } else {
            export_coalesced_updates(
                &self.doc,
                &from_vv,
                &current_vv,
                self.config.max_payload_bytes,
            )?
        };

        let mut guard = self.last_sent_vv.lock().unwrap();
        guard.merge(&current_vv);

        Ok(Some(payloads))
    }
}

/// Export all operations between `from_vv` and `to_vv` as a single merged
/// `ExportMode::Updates` payload, splitting via `ExportMode::UpdatesInRange`
/// if `max_payload_bytes` is exceeded.
pub fn export_coalesced_updates(
    doc: &LoroDoc,
    from_vv: &VersionVector,
    to_vv: &VersionVector,
    max_payload_bytes: Option<usize>,
) -> Result<Vec<Vec<u8>>> {
    let spans = delta_spans(from_vv, to_vv);
    if spans.is_empty() {
        return Ok(Vec::new());
    }

    let merged = doc.export(ExportMode::updates(from_vv))?;
    match max_payload_bytes {
        None => Ok(vec![merged]),
        Some(limit) if merged.len() <= limit => Ok(vec![merged]),
        Some(limit) => {
            let mut out = Vec::new();
            for span in spans {
                split_span_into_chunks(doc, span, limit, &mut out)?;
            }
            Ok(out)
        }
    }
}

fn delta_spans(from_vv: &VersionVector, to_vv: &VersionVector) -> Vec<IdSpan> {
    let mut spans = Vec::new();
    for (&peer, &to_counter) in to_vv.iter() {
        let from_counter = from_vv.get(&peer).copied().unwrap_or(0);
        if to_counter > from_counter {
            spans.push(IdSpan::new(peer, from_counter, to_counter));
        }
    }
    spans
}

fn split_span_into_chunks(
    doc: &LoroDoc,
    span: IdSpan,
    max_payload_bytes: usize,
    out: &mut Vec<Vec<u8>>,
) -> Result<()> {
    let bytes = doc.export(ExportMode::UpdatesInRange {
        spans: Cow::Borrowed(&[span]),
    })?;

    let len = span.counter.end - span.counter.start;
    if bytes.len() <= max_payload_bytes || len <= 1 {
        out.push(bytes);
        return Ok(());
    }

    let mid = span.counter.start + len / 2;
    let left = IdSpan::new(span.peer, span.counter.start, mid);
    let right = IdSpan::new(span.peer, mid, span.counter.end);
    split_span_into_chunks(doc, left, max_payload_bytes, out)?;
    split_span_into_chunks(doc, right, max_payload_bytes, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::{VoxelEdit, WorldCrdt};

    #[test]
    fn coalesces_multiple_commits_into_single_payload() {
        let world = WorldCrdt::new(1, 64.0);
        let doc = Arc::new(world.doc);
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&doc),
            CoalescerConfig {
                channel_capacity: 16,
                flush_interval: Duration::ZERO,
                max_payload_bytes: None,
            },
        );

        let remote = LoroDoc::new();
        remote.import(&doc.export(ExportMode::Snapshot).unwrap()).unwrap();

        let props = doc.get_map("props");
        for i in 0..10 {
            props.insert(&format!("k{i}"), i as i64).unwrap();
            doc.commit();
        }

        let payloads = coalescer.flush_now().unwrap();
        assert_eq!(payloads.len(), 1, "10 queued commits should coalesce into 1 frame");

        remote.import(&payloads[0]).unwrap();
        assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    }

    #[test]
    fn bounded_channel_overflow_recovers_all_commits() {
        let world = WorldCrdt::new(2, 64.0);
        let doc = Arc::new(world.doc);
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&doc),
            CoalescerConfig {
                channel_capacity: 2,
                flush_interval: Duration::ZERO,
                max_payload_bytes: None,
            },
        );

        let remote = LoroDoc::new();
        remote.import(&doc.export(ExportMode::Snapshot).unwrap()).unwrap();

        let props = doc.get_map("props");
        for i in 0..25 {
            props.insert(&format!("item_{i}"), i as i64).unwrap();
            doc.commit();
        }

        let payloads = coalescer.flush_now().unwrap();
        assert_eq!(payloads.len(), 1, "overflowed bounded queue must coalesce into 1 catch-up frame");

        remote.import(&payloads[0]).unwrap();
        assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    }

    #[test]
    fn splits_large_coalesced_payload_for_gossip_limit() {
        let world = WorldCrdt::new(3, 64.0);
        let doc = Arc::new(world.doc);
        let remote = LoroDoc::new();
        remote.import(&doc.export(ExportMode::Snapshot).unwrap()).unwrap();

        let limit = 1024;
        let mut coalescer = OutboundDiffCoalescer::attach(
            Arc::clone(&doc),
            CoalescerConfig {
                channel_capacity: 16,
                flush_interval: Duration::ZERO,
                max_payload_bytes: Some(limit),
            },
        );

        // Write enough voxels in one batch so the diff exceeds 1024 bytes.
        let mut edits = Vec::new();
        for x in 0..16u8 {
            for y in 0..16u8 {
                edits.push(VoxelEdit::new([0, 0, 0], [x, y, 0], (x as u16) + 1, 500));
            }
        }
        WorldCrdt::set_voxels_batch_on_doc(&doc, &edits);

        let payloads = coalescer.flush_now().unwrap();
        assert!(payloads.len() > 1, "large payload should be split into multiple gossip frames");
        for chunk in &payloads {
            assert!(
                chunk.len() <= limit,
                "split chunk {} bytes exceeded limit {} bytes",
                chunk.len(),
                limit
            );
            remote.import(chunk).unwrap();
        }

        assert_eq!(doc.get_deep_value(), remote.get_deep_value());
    }
}
