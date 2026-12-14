//! Bounded actor that owns a [`LoroDoc`] on a dedicated blocking thread.
//!
//! All CRDT imports, snapshot exports, and local commits execute sequentially
//! on a [`tokio::task::spawn_blocking`] thread so Tokio async worker threads
//! never stall on synchronous `LoroDoc` work.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use loro::{ExportMode, LoroDoc, LoroValue};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
use tracing::warn;

/// Default capacity of the bounded command channel feeding [`CrdtWorker`].
pub const DEFAULT_COMMAND_CAPACITY: usize = 64;

/// Default capacity of the bounded outgoing local-diff channel emitted by
/// `doc.subscribe_local_update`.
pub const DEFAULT_OUTGOING_DIFF_CAPACITY: usize = 256;

/// Configuration for spawning a [`CrdtWorker`].
#[derive(Debug, Clone, Copy)]
pub struct CrdtWorkerConfig {
    /// Maximum number of queued CRDT commands before backpressure or dropping.
    pub command_capacity: usize,
    /// Maximum number of queued outgoing local diffs emitted by the document.
    pub outgoing_diff_capacity: usize,
}

impl Default for CrdtWorkerConfig {
    fn default() -> Self {
        Self {
            command_capacity: DEFAULT_COMMAND_CAPACITY,
            outgoing_diff_capacity: DEFAULT_OUTGOING_DIFF_CAPACITY,
        }
    }
}

/// Error returned by [`CrdtHandle::try_import`] when an import cannot be queued
/// immediately without blocking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryImportError {
    /// The bounded command channel is full; caller should drop the excess
    /// gossip update rather than stalling the async loop.
    Full,
    /// The worker actor has shut down.
    Closed,
}

impl fmt::Display for TryImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => write!(f, "CRDT worker command channel is full"),
            Self::Closed => write!(f, "CRDT worker actor is closed"),
        }
    }
}

impl std::error::Error for TryImportError {}

type EditFn = Box<dyn FnOnce(&LoroDoc) -> Result<()> + Send>;

enum CrdtCommand {
    Import {
        payload: Vec<u8>,
        reply: Option<oneshot::Sender<Result<()>>>,
    },
    ExportSnapshot {
        reply: oneshot::Sender<Result<Vec<u8>>>,
    },
    InsertMapValue {
        map: String,
        key: String,
        value: LoroValue,
        reply: oneshot::Sender<Result<()>>,
    },
    GetMapDeepValue {
        map: String,
        reply: oneshot::Sender<LoroValue>,
    },
    ApplyEdit {
        edit: EditFn,
        reply: oneshot::Sender<Result<()>>,
    },
}

/// Cloneable async handle to a running [`CrdtWorker`].
///
/// Dropping all clones of `CrdtHandle` closes the bounded command channel and
/// causes the blocking worker thread to exit cleanly.
#[derive(Clone, Debug)]
pub struct CrdtHandle {
    tx: mpsc::Sender<CrdtCommand>,
}

impl CrdtHandle {
    /// Imports a CRDT diff or snapshot asynchronously, awaiting bounded channel
    /// capacity so callers (such as QUIC stream readers) experience natural
    /// backpressure.
    pub async fn import(&self, payload: Vec<u8>) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(CrdtCommand::Import {
                payload,
                reply: Some(reply_tx),
            })
            .await
            .map_err(|_| anyhow!("CRDT worker shut down before accepting import"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("CRDT worker dropped reply channel during import"))?
    }

    /// Attempts to enqueue a CRDT diff import without blocking.
    ///
    /// Intended for gossip receiver loops where stalling on a full channel
    /// would delay avatar position frames. Returns [`TryImportError::Full`]
    /// immediately if the bounded channel is saturated.
    pub fn try_import(&self, payload: Vec<u8>) -> Result<(), TryImportError> {
        self.tx
            .try_send(CrdtCommand::Import {
                payload,
                reply: None,
            })
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => TryImportError::Full,
                mpsc::error::TrySendError::Closed(_) => TryImportError::Closed,
            })
    }

    /// Exports a full [`ExportMode::Snapshot`] on the worker thread.
    pub async fn export_snapshot(&self) -> Result<Vec<u8>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(CrdtCommand::ExportSnapshot { reply: reply_tx })
            .await
            .map_err(|_| anyhow!("CRDT worker shut down before accepting export_snapshot"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("CRDT worker dropped reply channel during export_snapshot"))?
    }

    /// Inserts a key/value entry into a root `LoroMap` and commits on the
    /// worker thread.
    pub async fn insert_map_value(
        &self,
        map: impl Into<String>,
        key: impl Into<String>,
        value: impl Into<LoroValue>,
    ) -> Result<()> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(CrdtCommand::InsertMapValue {
                map: map.into(),
                key: key.into(),
                value: value.into(),
                reply: reply_tx,
            })
            .await
            .map_err(|_| anyhow!("CRDT worker shut down before accepting insert_map_value"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("CRDT worker dropped reply channel during insert_map_value"))?
    }

    /// Convenience helper to insert an `i64` into a root `LoroMap` and commit.
    pub async fn insert_map_i64(
        &self,
        map: impl Into<String>,
        key: impl Into<String>,
        value: i64,
    ) -> Result<()> {
        self.insert_map_value(map, key, LoroValue::I64(value)).await
    }

    /// Convenience helper to insert an `f64` into a root `LoroMap` and commit.
    pub async fn insert_map_f64(
        &self,
        map: impl Into<String>,
        key: impl Into<String>,
        value: f64,
    ) -> Result<()> {
        self.insert_map_value(map, key, LoroValue::Double(value))
            .await
    }

    /// Reads the deep value of a root `LoroMap` on the worker thread.
    pub async fn get_map_deep_value(&self, map: impl Into<String>) -> Result<LoroValue> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(CrdtCommand::GetMapDeepValue {
                map: map.into(),
                reply: reply_tx,
            })
            .await
            .map_err(|_| anyhow!("CRDT worker shut down before accepting get_map_deep_value"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("CRDT worker dropped reply channel during get_map_deep_value"))
    }

    /// Executes an arbitrary mutation closure against the owned [`LoroDoc`] on
    /// the worker thread and commits if the closure returns `Ok(())`.
    pub async fn apply_edit<F>(&self, edit: F) -> Result<()>
    where
        F: FnOnce(&LoroDoc) -> Result<()> + Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(CrdtCommand::ApplyEdit {
                edit: Box::new(edit),
                reply: reply_tx,
            })
            .await
            .map_err(|_| anyhow!("CRDT worker shut down before accepting apply_edit"))?;
        reply_rx
            .await
            .map_err(|_| anyhow!("CRDT worker dropped reply channel during apply_edit"))?
    }
}

/// Bounded worker actor that exclusively owns a [`LoroDoc`] off the Tokio
/// async executor.
pub struct CrdtWorker;

impl CrdtWorker {
    /// Spawns a [`CrdtWorker`] with default bounded channel capacities.
    ///
    /// Returns:
    /// - a cloneable [`CrdtHandle`] for sending commands,
    /// - an async receiver yielding encoded local CRDT diffs from
    ///   `doc.subscribe_local_update`, and
    /// - the [`JoinHandle`] of the blocking worker thread.
    pub fn spawn(doc: LoroDoc) -> (CrdtHandle, mpsc::Receiver<Vec<u8>>, JoinHandle<()>) {
        Self::spawn_with_config(doc, CrdtWorkerConfig::default())
    }

    /// Spawns a [`CrdtWorker`] with explicit bounded channel capacities.
    pub fn spawn_with_config(
        doc: LoroDoc,
        config: CrdtWorkerConfig,
    ) -> (CrdtHandle, mpsc::Receiver<Vec<u8>>, JoinHandle<()>) {
        let command_capacity = config.command_capacity.max(1);
        let outgoing_diff_capacity = config.outgoing_diff_capacity.max(1);

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<CrdtCommand>(command_capacity);
        let (diff_tx, diff_rx) = mpsc::channel::<Vec<u8>>(outgoing_diff_capacity);

        let join_handle = tokio::task::spawn_blocking(move || {
            let _sub = doc.subscribe_local_update(Box::new(move |diff_bytes| {
                match diff_tx.try_send(diff_bytes.to_vec()) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        warn!(
                            bytes = diff_bytes.len(),
                            "outgoing CRDT diff channel full; dropping local update broadcast"
                        );
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        // Outgoing receiver has been dropped during shutdown.
                    }
                }
                true
            }));

            while let Some(cmd) = cmd_rx.blocking_recv() {
                match cmd {
                    CrdtCommand::Import { payload, reply } => {
                        let res = doc
                            .import(&payload)
                            .map(|_| ())
                            .map_err(anyhow::Error::from);
                        match reply {
                            Some(reply_tx) => {
                                let _ = reply_tx.send(res);
                            }
                            None => {
                                if let Err(err) = res {
                                    warn!(error = %err, bytes = payload.len(), "CRDT worker failed to import gossip diff");
                                }
                            }
                        }
                    }
                    CrdtCommand::ExportSnapshot { reply } => {
                        let res = doc
                            .export(ExportMode::Snapshot)
                            .map_err(anyhow::Error::from);
                        let _ = reply.send(res);
                    }
                    CrdtCommand::InsertMapValue {
                        map,
                        key,
                        value,
                        reply,
                    } => {
                        let container = doc.get_map(map.as_str());
                        let res = container.insert(&key, value).map_err(anyhow::Error::from);
                        if res.is_ok() {
                            doc.commit();
                        }
                        let _ = reply.send(res);
                    }
                    CrdtCommand::GetMapDeepValue { map, reply } => {
                        let value = doc.get_map(map.as_str()).get_deep_value();
                        let _ = reply.send(value);
                    }
                    CrdtCommand::ApplyEdit { edit, reply } => {
                        let res = edit(&doc);
                        if res.is_ok() {
                            doc.commit();
                        }
                        let _ = reply.send(res);
                    }
                }
            }
        });

        (CrdtHandle { tx: cmd_tx }, diff_rx, join_handle)
    }
}

/// Coalesces overlapping snapshot sync request bursts so at most one snapshot
/// export and broadcast is in flight at any time, preventing snapshot floods
/// from saturating the bounded [`CrdtWorker`] channel or worker thread.
#[derive(Clone, Default)]
pub struct SyncCoalescer {
    in_flight: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

/// RAII guard that releases [`SyncCoalescer`] when an in-flight snapshot
/// operation completes or is cancelled.
pub struct SyncGuard {
    in_flight: Arc<AtomicBool>,
}

impl Drop for SyncGuard {
    fn drop(&mut self) {
        self.in_flight.store(false, Ordering::Release);
    }
}

impl SyncCoalescer {
    /// Creates a new [`SyncCoalescer`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests a snapshot export. Returns `true` if a new export was scheduled
    /// or `false` if this request was coalesced into an already in-flight
    /// snapshot export.
    pub fn request(&self) -> bool {
        if !self.in_flight.swap(true, Ordering::AcqRel) {
            self.notify.notify_one();
            true
        } else {
            false
        }
    }

    /// Waits for the next coalesced sync request and returns an RAII
    /// [`SyncGuard`] that clears the in-flight flag when dropped.
    pub async fn wait_for_request(&self) -> SyncGuard {
        self.notify.notified().await;
        SyncGuard {
            in_flight: Arc::clone(&self.in_flight),
        }
    }
}
