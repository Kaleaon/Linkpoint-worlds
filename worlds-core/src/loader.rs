//! Compatibility re-exports for the unified [`crate::asset_loader::EncryptedAssetLoader`].
//!
//! `ClientAssetLoader` and `EncryptedAssetLoader` have been consolidated into a single
//! canonical loader in [`crate::asset_loader`].

pub use crate::asset_loader::{
    AssetFailureReason, AssetRenderState, EncryptedAssetLoader, LoadedAsset, PlaceholderKind,
    UnsupportedGltfExtensionKind,
};

/// Type alias retained for callers importing `ClientAssetLoader`.
pub type ClientAssetLoader = EncryptedAssetLoader;
