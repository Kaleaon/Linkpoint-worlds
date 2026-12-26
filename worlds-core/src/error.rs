use thiserror::Error;

#[derive(Debug, Error)]
pub enum AssetError {
    #[error("invalid DID format: {0}")]
    InvalidDid(String),

    #[error("DID does not match embedded public key")]
    DidKeyMismatch,

    #[error("invalid creator DID signature over encrypted base blob")]
    InvalidCreatorSignature,

    #[error("invalid license authority signature over key envelope")]
    InvalidAuthoritySignature,

    #[error("invalid buyer receipt signature or binding")]
    InvalidBuyerReceipt,

    #[error("BLAKE3 content hash mismatch: expected {expected}, actual {actual}")]
    HashMismatch { expected: String, actual: String },

    #[error("encrypted blob not found in P2P swarm or origin: {0}")]
    BlobNotFound(String),

    #[error("envelope expired at {expires_at_unix}, current time {now_unix}")]
    EnvelopeExpired { expires_at_unix: u64, now_unix: u64 },

    #[error("envelope viewer DID mismatch: expected {expected}, got {actual}")]
    EnvelopeViewerMismatch { expected: String, actual: String },

    #[error("envelope asset hash mismatch: expected {expected}, got {actual}")]
    EnvelopeAssetMismatch { expected: String, actual: String },

    #[error("envelope exceeds 4 KB limit: {actual_bytes} bytes > {max_bytes} bytes")]
    EnvelopeTooLarge {
        actual_bytes: usize,
        max_bytes: usize,
    },

    #[error("failed to unwrap content encryption key under viewer session key")]
    KeyUnwrapFailed,

    #[error("AEAD decryption of encrypted base blob failed")]
    BlobDecryptionFailed,

    #[error("AEAD encryption failed")]
    EncryptionFailed,

    #[error("invalid binary format: {0}")]
    InvalidFormat(String),

    #[error("unsupported required glTF extension '{extension}': {export_hint}")]
    UnsupportedGltfExtension {
        extension: String,
        export_hint: String,
    },

    #[error("mesh has too few vertices ({vertex_count}) to embed {required_bits}-bit watermark")]
    MeshTooSmallForWatermark {
        vertex_count: usize,
        required_bits: usize,
    },

    #[error("watermark extraction failed CRC verification (expected {expected_crc:#06x}, got {actual_crc:#06x})")]
    WatermarkCorrupted { expected_crc: u16, actual_crc: u16 },

    #[error(
        "vertex count mismatch between base mesh ({base_count}) and ripped mesh ({ripped_count})"
    )]
    VertexCountMismatch {
        base_count: usize,
        ripped_count: usize,
    },

    #[error("scene object {0} not found in LoroTree")]
    SceneObjectNotFound(String),

    #[error("serialization error: {0}")]
    Serialization(String),

    #[error("refused to write plaintext .glb/.fbx mesh to encrypted disk cache")]
    PlaintextMeshRejected,

    #[error("encrypted blob ({entry_bytes} bytes) exceeds disk cache cap ({max_bytes} bytes)")]
    EntryExceedsCacheCap {
        entry_bytes: usize,
        max_bytes: usize,
    },

    #[error("loader was not initialized with viewer DID and session credentials")]
    MissingViewerCredentials,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
