use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::AssetError;

pub const GLB_MAGIC: [u8; 4] = *b"glTF";
pub const GLB_VERSION: u32 = 2;
const CHUNK_TYPE_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_TYPE_BIN: u32 = 0x004E_4942; // "BIN\0"

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GlbManifest {
    asset: GlbAssetHeader,
    vertex_count: usize,
    uv_count: usize,
    texture_len: usize,
    position_byte_offset: usize,
    uv_byte_offset: usize,
    texture_byte_offset: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GlbAssetHeader {
    version: String,
    generator: String,
}

/// Decoded in-memory mesh representation parsed from a GLB binary container.
#[derive(Debug, Clone, Zeroize, ZeroizeOnDrop)]
pub struct VolatileMesh {
    pub positions: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub texture_bytes: Vec<u8>,
}

/// GPU-ready vertex/UV/texture buffer produced exclusively in RAM after watermarking.
#[derive(Debug, Clone)]
pub struct GpuUploadBuffer {
    pub asset_hash: [u8; 32],
    pub vertex_positions: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub texture_bytes: Vec<u8>,
}

impl VolatileMesh {
    /// Generates a deterministic spherical UGC mesh with `vertex_count` vertices and optional UVs.
    pub fn generate_sphere_mesh(vertex_count: usize, texture_len: usize) -> Self {
        let mut positions = Vec::with_capacity(vertex_count);
        let mut uvs = Vec::with_capacity(vertex_count);
        let golden_angle = std::f32::consts::PI * (3.0 - 5.0_f32.sqrt());

        for i in 0..vertex_count {
            let t = if vertex_count > 1 {
                i as f32 / (vertex_count - 1) as f32
            } else {
                0.0
            };
            let y = 1.0 - 2.0 * t;
            let radius = (1.0 - y * y).max(0.0).sqrt();
            let theta = golden_angle * i as f32;
            let x = theta.cos() * radius;
            let z = theta.sin() * radius;
            positions.push([x * 2.0, y * 2.0, z * 2.0]);
            uvs.push([t, (theta / (2.0 * std::f32::consts::PI)).fract().abs()]);
        }

        let mut texture_bytes = vec![0u8; texture_len];
        for (idx, b) in texture_bytes.iter_mut().enumerate() {
            *b = ((idx * 31 + 17) & 0xff) as u8;
        }

        Self {
            positions,
            uvs,
            texture_bytes,
        }
    }

    /// Generates a valid `.glb` mesh whose serialized size is approximately `target_bytes`
    /// (e.g., 5,000,000 bytes for a 5.0 MB UGC prop benchmark).
    pub fn generate_for_target_glb_size(target_bytes: usize) -> Self {
        // Each vertex takes 12 bytes (positions) + 8 bytes (uvs) = 20 bytes.
        // Reserve ~512 bytes for GLB header + JSON chunk overhead.
        let overhead = 512usize;
        let payload_budget = target_bytes.saturating_sub(overhead);
        // Allocate ~80% to vertex geometry + UVs, ~20% to texture payload.
        let geom_budget = (payload_budget * 4) / 5;
        let vertex_count = (geom_budget / 20).max(256);
        let used_geom = vertex_count * 20;
        let texture_len = payload_budget.saturating_sub(used_geom);
        Self::generate_sphere_mesh(vertex_count, texture_len)
    }

    /// Encodes this mesh into a valid glTF 2.0 binary (`.glb`) byte vector.
    pub fn to_glb_bytes(&self) -> Result<Vec<u8>, AssetError> {
        let pos_bytes_len = self.positions.len() * 12;
        let uv_bytes_len = self.uvs.len() * 8;
        let tex_bytes_len = self.texture_bytes.len();
        let bin_raw_len = pos_bytes_len + uv_bytes_len + tex_bytes_len;
        let bin_padded_len = align4(bin_raw_len);

        let manifest = GlbManifest {
            asset: GlbAssetHeader {
                version: "2.0".to_string(),
                generator: "linkpoint-worlds-core".to_string(),
            },
            vertex_count: self.positions.len(),
            uv_count: self.uvs.len(),
            texture_len: tex_bytes_len,
            position_byte_offset: 0,
            uv_byte_offset: pos_bytes_len,
            texture_byte_offset: pos_bytes_len + uv_bytes_len,
        };

        let mut json_bytes =
            serde_json::to_vec(&manifest).map_err(|e| AssetError::Serialization(e.to_string()))?;
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(0x20); // GLB JSON chunks are space-padded to 4-byte alignment
        }

        let total_len = 12 + 8 + json_bytes.len() + 8 + bin_padded_len;
        let mut out = Vec::with_capacity(total_len);

        // GLB 12-byte header
        out.extend_from_slice(&GLB_MAGIC);
        out.extend_from_slice(&GLB_VERSION.to_le_bytes());
        out.extend_from_slice(&(total_len as u32).to_le_bytes());

        // JSON chunk
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_TYPE_JSON.to_le_bytes());
        out.extend_from_slice(&json_bytes);

        // BIN chunk
        out.extend_from_slice(&(bin_padded_len as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_TYPE_BIN.to_le_bytes());
        for p in &self.positions {
            out.extend_from_slice(&p[0].to_le_bytes());
            out.extend_from_slice(&p[1].to_le_bytes());
            out.extend_from_slice(&p[2].to_le_bytes());
        }
        for uv in &self.uvs {
            out.extend_from_slice(&uv[0].to_le_bytes());
            out.extend_from_slice(&uv[1].to_le_bytes());
        }
        out.extend_from_slice(&self.texture_bytes);
        while out.len() < total_len {
            out.push(0x00); // GLB BIN chunks are zero-padded to 4-byte alignment
        }

        Ok(out)
    }

    /// Parses a `.glb` byte slice directly in volatile RAM into a `VolatileMesh`.
    pub fn from_glb_bytes(bytes: &[u8]) -> Result<Self, AssetError> {
        if bytes.len() < 20 {
            return Err(AssetError::InvalidFormat("GLB shorter than header".into()));
        }
        if bytes[0..4] != GLB_MAGIC {
            return Err(AssetError::InvalidFormat("missing glTF magic".into()));
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if version != GLB_VERSION {
            return Err(AssetError::InvalidFormat(format!(
                "unsupported GLB version {version}"
            )));
        }
        let total_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if total_len != bytes.len() {
            return Err(AssetError::InvalidFormat(format!(
                "GLB length mismatch: header={total_len}, actual={}",
                bytes.len()
            )));
        }

        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let json_type = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        if json_type != CHUNK_TYPE_JSON || 20 + json_len + 8 > bytes.len() {
            return Err(AssetError::InvalidFormat("invalid GLB JSON chunk".into()));
        }
        let manifest: GlbManifest = serde_json::from_slice(&bytes[20..20 + json_len])
            .map_err(|e| AssetError::InvalidFormat(format!("invalid GLB JSON: {e}")))?;

        let bin_header_off = 20 + json_len;
        let bin_len = u32::from_le_bytes(
            bytes[bin_header_off..bin_header_off + 4]
                .try_into()
                .unwrap(),
        ) as usize;
        let bin_type = u32::from_le_bytes(
            bytes[bin_header_off + 4..bin_header_off + 8]
                .try_into()
                .unwrap(),
        );
        let bin_start = bin_header_off + 8;
        if bin_type != CHUNK_TYPE_BIN || bin_start + bin_len > bytes.len() {
            return Err(AssetError::InvalidFormat("invalid GLB BIN chunk".into()));
        }
        let bin = &bytes[bin_start..bin_start + bin_len];

        let pos_end = manifest.position_byte_offset + manifest.vertex_count * 12;
        let uv_end = manifest.uv_byte_offset + manifest.uv_count * 8;
        let tex_end = manifest.texture_byte_offset + manifest.texture_len;
        if pos_end > bin.len() || uv_end > bin.len() || tex_end > bin.len() {
            return Err(AssetError::InvalidFormat(
                "GLB BIN buffer shorter than manifest offsets".into(),
            ));
        }

        let mut positions = Vec::with_capacity(manifest.vertex_count);
        for chunk in bin[manifest.position_byte_offset..pos_end]
            .as_chunks::<12>()
            .0
        {
            positions.push([
                f32::from_le_bytes(chunk[0..4].try_into().unwrap()),
                f32::from_le_bytes(chunk[4..8].try_into().unwrap()),
                f32::from_le_bytes(chunk[8..12].try_into().unwrap()),
            ]);
        }

        let mut uvs = Vec::with_capacity(manifest.uv_count);
        for chunk in bin[manifest.uv_byte_offset..uv_end].as_chunks::<8>().0 {
            uvs.push([
                f32::from_le_bytes(chunk[0..4].try_into().unwrap()),
                f32::from_le_bytes(chunk[4..8].try_into().unwrap()),
            ]);
        }

        let texture_bytes = bin[manifest.texture_byte_offset..tex_end].to_vec();

        Ok(Self {
            positions,
            uvs,
            texture_bytes,
        })
    }

    /// Converts the watermarked volatile mesh into a GPU upload buffer by moving its buffers.
    pub fn into_gpu_upload_buffer(mut self, asset_hash: [u8; 32]) -> GpuUploadBuffer {
        GpuUploadBuffer {
            asset_hash,
            vertex_positions: std::mem::take(&mut self.positions),
            uvs: std::mem::take(&mut self.uvs),
            texture_bytes: std::mem::take(&mut self.texture_bytes),
        }
    }
}

fn align4(len: usize) -> usize {
    (len + 3) & !3
}
