use std::collections::BTreeMap;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::AssetError;

pub const GLB_MAGIC: [u8; 4] = *b"glTF";
pub const GLB_VERSION: u32 = 2;
const CHUNK_TYPE_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_TYPE_BIN: u32 = 0x004E_4942; // "BIN\0"

const GLTF_COMPONENT_UNSIGNED_BYTE: u32 = 5121;
const GLTF_COMPONENT_UNSIGNED_SHORT: u32 = 5123;
const GLTF_COMPONENT_FLOAT: u32 = 5126;
const GLTF_TARGET_ARRAY_BUFFER: u32 = 34962;

/// Legacy custom manifest format retained solely as a read compatibility fallback
/// for older test fixtures.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct LegacyGlbManifest {
    asset: GltfAssetHeader,
    vertex_count: usize,
    uv_count: usize,
    texture_len: usize,
    position_byte_offset: usize,
    uv_byte_offset: usize,
    texture_byte_offset: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GltfAssetHeader {
    version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generator: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfDocument {
    asset: GltfAssetHeader,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    buffers: Vec<GltfBuffer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    buffer_views: Vec<GltfBufferView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    accessors: Vec<GltfAccessor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    meshes: Vec<GltfMesh>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<GltfImage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfBuffer {
    byte_length: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfBufferView {
    buffer: usize,
    #[serde(default)]
    byte_offset: usize,
    byte_length: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    byte_stride: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfAccessor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    buffer_view: Option<usize>,
    #[serde(default)]
    byte_offset: usize,
    component_type: u32,
    count: usize,
    #[serde(rename = "type")]
    accessor_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    normalized: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min: Option<Vec<f32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max: Option<Vec<f32>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GltfMesh {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    primitives: Vec<GltfPrimitive>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GltfPrimitive {
    attributes: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfImage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    buffer_view: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uri: Option<String>,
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
        // Reserve ~768 bytes for GLB header + standard glTF 2.0 JSON chunk overhead.
        let overhead = 768usize;
        let payload_budget = target_bytes.saturating_sub(overhead);
        // Allocate ~80% to vertex geometry + UVs, ~20% to texture payload.
        let geom_budget = (payload_budget * 4) / 5;
        let vertex_count = (geom_budget / 20).max(256);
        let used_geom = vertex_count * 20;
        let texture_len = payload_budget.saturating_sub(used_geom);
        Self::generate_sphere_mesh(vertex_count, texture_len)
    }

    /// Encodes this mesh into a valid standard glTF 2.0 binary (`.glb`) byte vector.
    pub fn to_glb_bytes(&self) -> Result<Vec<u8>, AssetError> {
        let pos_bytes_len = self.positions.len() * 12;
        let uv_bytes_len = self.uvs.len() * 8;
        let tex_bytes_len = self.texture_bytes.len();
        let bin_raw_len = pos_bytes_len + uv_bytes_len + tex_bytes_len;
        let bin_padded_len = align4(bin_raw_len);

        let mut buffer_views = Vec::new();
        let mut accessors = Vec::new();
        let mut attributes = BTreeMap::new();

        // BufferView 0 + Accessor 0: POSITION (VEC3 FLOAT)
        let pos_view_idx = buffer_views.len();
        buffer_views.push(GltfBufferView {
            buffer: 0,
            byte_offset: 0,
            byte_length: pos_bytes_len,
            byte_stride: None,
            target: Some(GLTF_TARGET_ARRAY_BUFFER),
        });
        let (pos_min, pos_max) = compute_position_bounds(&self.positions);
        let pos_accessor_idx = accessors.len();
        accessors.push(GltfAccessor {
            buffer_view: Some(pos_view_idx),
            byte_offset: 0,
            component_type: GLTF_COMPONENT_FLOAT,
            count: self.positions.len(),
            accessor_type: "VEC3".to_string(),
            normalized: None,
            min: pos_min,
            max: pos_max,
        });
        attributes.insert("POSITION".to_string(), pos_accessor_idx);

        // Optional TEXCOORD_0 (VEC2 FLOAT)
        if !self.uvs.is_empty() {
            let uv_view_idx = buffer_views.len();
            buffer_views.push(GltfBufferView {
                buffer: 0,
                byte_offset: pos_bytes_len,
                byte_length: uv_bytes_len,
                byte_stride: None,
                target: Some(GLTF_TARGET_ARRAY_BUFFER),
            });
            let uv_accessor_idx = accessors.len();
            accessors.push(GltfAccessor {
                buffer_view: Some(uv_view_idx),
                byte_offset: 0,
                component_type: GLTF_COMPONENT_FLOAT,
                count: self.uvs.len(),
                accessor_type: "VEC2".to_string(),
                normalized: None,
                min: None,
                max: None,
            });
            attributes.insert("TEXCOORD_0".to_string(), uv_accessor_idx);
        }

        // Optional embedded image bufferView
        let mut images = Vec::new();
        if !self.texture_bytes.is_empty() {
            let tex_view_idx = buffer_views.len();
            buffer_views.push(GltfBufferView {
                buffer: 0,
                byte_offset: pos_bytes_len + uv_bytes_len,
                byte_length: tex_bytes_len,
                byte_stride: None,
                target: None,
            });
            images.push(GltfImage {
                buffer_view: Some(tex_view_idx),
                mime_type: Some(detect_image_mime_type(&self.texture_bytes).to_string()),
                uri: None,
            });
        }

        let document = GltfDocument {
            asset: GltfAssetHeader {
                version: "2.0".to_string(),
                generator: Some("linkpoint-worlds-core".to_string()),
            },
            buffers: vec![GltfBuffer {
                byte_length: bin_raw_len,
            }],
            buffer_views,
            accessors,
            meshes: vec![GltfMesh {
                name: None,
                primitives: vec![GltfPrimitive { attributes }],
            }],
            images,
        };

        let mut json_bytes =
            serde_json::to_vec(&document).map_err(|e| AssetError::Serialization(e.to_string()))?;
        while !json_bytes.len().is_multiple_of(4) {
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

    /// Parses a standard glTF 2.0 `.glb` byte slice directly in volatile RAM into a
    /// `VolatileMesh`, preserving deterministic vertex ordering across meshes and primitives.
    ///
    /// Also retains a compatibility fallback for legacy `GlbManifest` test fixtures.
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
        let json_end = 20usize
            .checked_add(json_len)
            .ok_or_else(|| AssetError::InvalidFormat("GLB JSON length overflow".into()))?;
        if json_type != CHUNK_TYPE_JSON || json_end > bytes.len() {
            return Err(AssetError::InvalidFormat("invalid GLB JSON chunk".into()));
        }
        let json_slice = &bytes[20..json_end];

        // Parse optional BIN chunk if present after the JSON chunk.
        let bin: &[u8] = if json_end == bytes.len() {
            &[]
        } else {
            let bin_header_end = json_end
                .checked_add(8)
                .ok_or_else(|| AssetError::InvalidFormat("GLB BIN header overflow".into()))?;
            if bin_header_end > bytes.len() {
                return Err(AssetError::InvalidFormat(
                    "truncated GLB BIN chunk header".into(),
                ));
            }
            let bin_len =
                u32::from_le_bytes(bytes[json_end..json_end + 4].try_into().unwrap()) as usize;
            let bin_type =
                u32::from_le_bytes(bytes[json_end + 4..json_end + 8].try_into().unwrap());
            let bin_end = bin_header_end
                .checked_add(bin_len)
                .ok_or_else(|| AssetError::InvalidFormat("GLB BIN length overflow".into()))?;
            if bin_type != CHUNK_TYPE_BIN || bin_end > bytes.len() {
                return Err(AssetError::InvalidFormat("invalid GLB BIN chunk".into()));
            }
            &bytes[bin_header_end..bin_end]
        };

        let raw_json: serde_json::Value = serde_json::from_slice(json_slice)
            .map_err(|e| AssetError::InvalidFormat(format!("invalid GLB JSON: {e}")))?;

        // Standard glTF 2.0 path when `meshes` is present.
        if raw_json.get("meshes").is_some() {
            let doc: GltfDocument = serde_json::from_value(raw_json)
                .map_err(|e| AssetError::InvalidFormat(format!("invalid glTF 2.0 JSON: {e}")))?;
            return Self::from_gltf_document(&doc, bin);
        }

        // Compatibility fallback for legacy `GlbManifest` test fixtures.
        if raw_json.get("vertex_count").is_some() {
            let manifest: LegacyGlbManifest = serde_json::from_value(raw_json)
                .map_err(|e| AssetError::InvalidFormat(format!("invalid legacy GLB JSON: {e}")))?;
            return Self::from_legacy_manifest(&manifest, bin);
        }

        Err(AssetError::InvalidFormat(
            "GLB JSON missing standard glTF 2.0 'meshes' definition".into(),
        ))
    }

    fn from_gltf_document(doc: &GltfDocument, bin: &[u8]) -> Result<Self, AssetError> {
        if !doc.asset.version.starts_with("2.") {
            return Err(AssetError::InvalidFormat(format!(
                "unsupported glTF asset version '{}'",
                doc.asset.version
            )));
        }
        if doc.meshes.is_empty() {
            return Err(AssetError::InvalidFormat(
                "glTF 2.0 document contains no meshes".into(),
            ));
        }

        let mut positions = Vec::new();
        let mut uvs = Vec::new();

        // Deterministic mesh -> primitive traversal order preserves vertex indexing for
        // forensic watermark embedding and extraction.
        for mesh in &doc.meshes {
            for primitive in &mesh.primitives {
                let pos_acc_idx = *primitive.attributes.get("POSITION").ok_or_else(|| {
                    AssetError::InvalidFormat("glTF primitive missing POSITION attribute".into())
                })?;
                read_vec3_f32_accessor(doc, bin, pos_acc_idx, &mut positions)?;

                if let Some(&uv_acc_idx) = primitive.attributes.get("TEXCOORD_0") {
                    read_vec2_uv_accessor(doc, bin, uv_acc_idx, &mut uvs)?;
                }
            }
        }

        let texture_bytes = extract_embedded_image(doc, bin)?;

        Ok(Self {
            positions,
            uvs,
            texture_bytes,
        })
    }

    fn from_legacy_manifest(manifest: &LegacyGlbManifest, bin: &[u8]) -> Result<Self, AssetError> {
        let pos_len = manifest
            .vertex_count
            .checked_mul(12)
            .ok_or_else(|| AssetError::InvalidFormat("legacy GLB vertex count overflow".into()))?;
        let uv_len = manifest
            .uv_count
            .checked_mul(8)
            .ok_or_else(|| AssetError::InvalidFormat("legacy GLB UV count overflow".into()))?;
        let pos_end = manifest
            .position_byte_offset
            .checked_add(pos_len)
            .ok_or_else(|| {
                AssetError::InvalidFormat("legacy GLB position offset overflow".into())
            })?;
        let uv_end = manifest
            .uv_byte_offset
            .checked_add(uv_len)
            .ok_or_else(|| AssetError::InvalidFormat("legacy GLB UV offset overflow".into()))?;
        let tex_end = manifest
            .texture_byte_offset
            .checked_add(manifest.texture_len)
            .ok_or_else(|| {
                AssetError::InvalidFormat("legacy GLB texture offset overflow".into())
            })?;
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

fn resolve_accessor_slice<'a>(
    doc: &'a GltfDocument,
    bin: &'a [u8],
    accessor_idx: usize,
    element_size: usize,
) -> Result<(&'a GltfAccessor, &'a [u8], usize), AssetError> {
    let accessor = doc.accessors.get(accessor_idx).ok_or_else(|| {
        AssetError::InvalidFormat(format!("glTF accessor index {accessor_idx} out of bounds"))
    })?;
    let bv_idx = accessor.buffer_view.ok_or_else(|| {
        AssetError::InvalidFormat(format!("glTF accessor {accessor_idx} missing bufferView"))
    })?;
    let view = doc.buffer_views.get(bv_idx).ok_or_else(|| {
        AssetError::InvalidFormat(format!("glTF bufferView index {bv_idx} out of bounds"))
    })?;
    if view.buffer != 0 {
        return Err(AssetError::InvalidFormat(format!(
            "unsupported external glTF buffer index {}",
            view.buffer
        )));
    }
    let view_end = view
        .byte_offset
        .checked_add(view.byte_length)
        .ok_or_else(|| AssetError::InvalidFormat("glTF bufferView offset overflow".into()))?;
    if view_end > bin.len() {
        return Err(AssetError::InvalidFormat(
            "glTF bufferView exceeds BIN chunk length".into(),
        ));
    }

    let stride = view.byte_stride.unwrap_or(element_size);
    if stride < element_size {
        return Err(AssetError::InvalidFormat(format!(
            "glTF bufferView byteStride {stride} smaller than element size {element_size}"
        )));
    }

    let view_slice = &bin[view.byte_offset..view_end];
    if accessor.count > 0 {
        let last_elem_offset = (accessor.count - 1)
            .checked_mul(stride)
            .and_then(|v| v.checked_add(accessor.byte_offset))
            .and_then(|v| v.checked_add(element_size))
            .ok_or_else(|| AssetError::InvalidFormat("glTF accessor bounds overflow".into()))?;
        if last_elem_offset > view_slice.len() {
            return Err(AssetError::InvalidFormat(
                "glTF accessor exceeds bufferView length".into(),
            ));
        }
    } else if accessor.byte_offset > view_slice.len() {
        return Err(AssetError::InvalidFormat(
            "glTF accessor byteOffset exceeds bufferView length".into(),
        ));
    }

    Ok((accessor, &view_slice[accessor.byte_offset..], stride))
}

fn read_vec3_f32_accessor(
    doc: &GltfDocument,
    bin: &[u8],
    accessor_idx: usize,
    out: &mut Vec<[f32; 3]>,
) -> Result<(), AssetError> {
    let accessor = doc.accessors.get(accessor_idx).ok_or_else(|| {
        AssetError::InvalidFormat(format!("glTF accessor index {accessor_idx} out of bounds"))
    })?;
    if accessor.accessor_type != "VEC3" || accessor.component_type != GLTF_COMPONENT_FLOAT {
        return Err(AssetError::InvalidFormat(format!(
            "glTF POSITION accessor must be VEC3 FLOAT (5126), got {} ({})",
            accessor.accessor_type, accessor.component_type
        )));
    }
    let (acc, data, stride) = resolve_accessor_slice(doc, bin, accessor_idx, 12)?;
    out.reserve(acc.count);
    for i in 0..acc.count {
        let off = i * stride;
        out.push([
            f32::from_le_bytes(data[off..off + 4].try_into().unwrap()),
            f32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()),
            f32::from_le_bytes(data[off + 8..off + 12].try_into().unwrap()),
        ]);
    }
    Ok(())
}

fn read_vec2_uv_accessor(
    doc: &GltfDocument,
    bin: &[u8],
    accessor_idx: usize,
    out: &mut Vec<[f32; 2]>,
) -> Result<(), AssetError> {
    let accessor = doc.accessors.get(accessor_idx).ok_or_else(|| {
        AssetError::InvalidFormat(format!("glTF accessor index {accessor_idx} out of bounds"))
    })?;
    if accessor.accessor_type != "VEC2" {
        return Err(AssetError::InvalidFormat(format!(
            "glTF TEXCOORD_0 accessor must be VEC2, got {}",
            accessor.accessor_type
        )));
    }
    match accessor.component_type {
        GLTF_COMPONENT_FLOAT => {
            let (acc, data, stride) = resolve_accessor_slice(doc, bin, accessor_idx, 8)?;
            out.reserve(acc.count);
            for i in 0..acc.count {
                let off = i * stride;
                out.push([
                    f32::from_le_bytes(data[off..off + 4].try_into().unwrap()),
                    f32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()),
                ]);
            }
            Ok(())
        }
        GLTF_COMPONENT_UNSIGNED_BYTE => {
            let (acc, data, stride) = resolve_accessor_slice(doc, bin, accessor_idx, 2)?;
            out.reserve(acc.count);
            for i in 0..acc.count {
                let off = i * stride;
                out.push([data[off] as f32 / 255.0, data[off + 1] as f32 / 255.0]);
            }
            Ok(())
        }
        GLTF_COMPONENT_UNSIGNED_SHORT => {
            let (acc, data, stride) = resolve_accessor_slice(doc, bin, accessor_idx, 4)?;
            out.reserve(acc.count);
            for i in 0..acc.count {
                let off = i * stride;
                let u = u16::from_le_bytes(data[off..off + 2].try_into().unwrap());
                let v = u16::from_le_bytes(data[off + 2..off + 4].try_into().unwrap());
                out.push([u as f32 / 65535.0, v as f32 / 65535.0]);
            }
            Ok(())
        }
        other => Err(AssetError::InvalidFormat(format!(
            "unsupported glTF TEXCOORD_0 componentType {other}"
        ))),
    }
}

fn extract_embedded_image(doc: &GltfDocument, bin: &[u8]) -> Result<Vec<u8>, AssetError> {
    for image in &doc.images {
        if let Some(bv_idx) = image.buffer_view {
            let view = doc.buffer_views.get(bv_idx).ok_or_else(|| {
                AssetError::InvalidFormat(format!(
                    "glTF image bufferView index {bv_idx} out of bounds"
                ))
            })?;
            if view.buffer != 0 {
                return Err(AssetError::InvalidFormat(format!(
                    "unsupported external glTF image buffer index {}",
                    view.buffer
                )));
            }
            let end = view
                .byte_offset
                .checked_add(view.byte_length)
                .ok_or_else(|| AssetError::InvalidFormat("glTF image offset overflow".into()))?;
            if end > bin.len() {
                return Err(AssetError::InvalidFormat(
                    "glTF image bufferView exceeds BIN chunk length".into(),
                ));
            }
            return Ok(bin[view.byte_offset..end].to_vec());
        }
        if let Some(uri) = &image.uri {
            if let Some((_, b64)) = uri.split_once(";base64,") {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| {
                        AssetError::InvalidFormat(format!("invalid glTF image data URI: {e}"))
                    })?;
                return Ok(decoded);
            }
        }
    }
    Ok(Vec::new())
}

fn compute_position_bounds(positions: &[[f32; 3]]) -> (Option<Vec<f32>>, Option<Vec<f32>>) {
    let Some(&first) = positions.first() else {
        return (None, None);
    };
    let mut min = first;
    let mut max = first;
    for p in positions.iter().skip(1) {
        for axis in 0..3 {
            if p[axis] < min[axis] {
                min[axis] = p[axis];
            }
            if p[axis] > max[axis] {
                max[axis] = p[axis];
            }
        }
    }
    (Some(min.to_vec()), Some(max.to_vec()))
}

fn detect_image_mime_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else {
        "application/octet-stream"
    }
}

fn align4(len: usize) -> usize {
    (len + 3) & !3
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_glb(json_str: &str, bin_bytes: &[u8]) -> Vec<u8> {
        let mut json_bytes = json_str.as_bytes().to_vec();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(0x20);
        }
        let bin_padded_len = align4(bin_bytes.len());
        let total_len = 12 + 8 + json_bytes.len() + 8 + bin_padded_len;
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&GLB_MAGIC);
        out.extend_from_slice(&GLB_VERSION.to_le_bytes());
        out.extend_from_slice(&(total_len as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_TYPE_JSON.to_le_bytes());
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin_padded_len as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_TYPE_BIN.to_le_bytes());
        out.extend_from_slice(bin_bytes);
        while out.len() < total_len {
            out.push(0x00);
        }
        out
    }

    #[test]
    fn to_glb_bytes_emits_valid_standard_gltf_2_0_json_and_roundtrips() {
        let mesh = VolatileMesh::generate_sphere_mesh(64, 128);
        let glb = mesh.to_glb_bytes().unwrap();

        // Inspect JSON chunk directly to verify standard glTF 2.0 structure.
        let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let json_val: serde_json::Value = serde_json::from_slice(&glb[20..20 + json_len]).unwrap();
        assert_eq!(json_val["asset"]["version"], "2.0");
        assert!(json_val["meshes"].is_array());
        assert!(json_val["accessors"].is_array());
        assert!(json_val["bufferViews"].is_array());
        assert!(json_val["images"].is_array());
        assert!(json_val.get("vertex_count").is_none());

        let parsed = VolatileMesh::from_glb_bytes(&glb).unwrap();
        assert_eq!(parsed.positions, mesh.positions);
        assert_eq!(parsed.uvs, mesh.uvs);
        assert_eq!(parsed.texture_bytes, mesh.texture_bytes);
    }

    #[test]
    fn parses_external_standard_gltf_2_0_with_interleaved_stride_and_embedded_png() {
        // Interleaved vertex buffer: 3 floats POSITION (12B) + 2 floats TEXCOORD_0 (8B) = 20B stride.
        let expected_positions = [[0.0_f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let expected_uvs = [[0.0_f32, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let fake_png = b"\x89PNG\r\n\x1a\nfake-png-payload";

        let mut bin = Vec::new();
        for (p, uv) in expected_positions.iter().zip(expected_uvs.iter()) {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
            for c in uv {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let img_offset = bin.len();
        bin.extend_from_slice(fake_png);

        let json = serde_json::json!({
            "asset": { "version": "2.0", "generator": "Blender 4.2 glTF I/O" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": 60, "byteStride": 20, "target": 34962 },
                { "buffer": 0, "byteOffset": img_offset, "byteLength": fake_png.len() }
            ],
            "accessors": [
                { "bufferView": 0, "byteOffset": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 0, "byteOffset": 12, "componentType": 5126, "count": 3, "type": "VEC2" }
            ],
            "meshes": [{
                "name": "Prop",
                "primitives": [{
                    "attributes": { "POSITION": 0, "TEXCOORD_0": 1 }
                }]
            }],
            "images": [{
                "bufferView": 1,
                "mimeType": "image/png"
            }]
        });

        let glb = build_glb(&json.to_string(), &bin);
        let parsed = VolatileMesh::from_glb_bytes(&glb).unwrap();
        assert_eq!(parsed.positions, expected_positions);
        assert_eq!(parsed.uvs, expected_uvs);
        assert_eq!(parsed.texture_bytes, fake_png);
    }

    #[test]
    fn parses_legacy_glb_manifest_fixture_for_compatibility() {
        let pos = [1.5_f32, -2.0, 3.25];
        let uv = [0.25_f32, 0.75];
        let tex = [0xDEu8, 0xAD, 0xBE, 0xEF];
        let mut bin = Vec::new();
        for c in pos {
            bin.extend_from_slice(&c.to_le_bytes());
        }
        for c in uv {
            bin.extend_from_slice(&c.to_le_bytes());
        }
        bin.extend_from_slice(&tex);

        let legacy = serde_json::json!({
            "asset": { "version": "2.0", "generator": "legacy-fixture" },
            "vertex_count": 1,
            "uv_count": 1,
            "texture_len": 4,
            "position_byte_offset": 0,
            "uv_byte_offset": 12,
            "texture_byte_offset": 20
        });
        let glb = build_glb(&legacy.to_string(), &bin);
        let parsed = VolatileMesh::from_glb_bytes(&glb).unwrap();
        assert_eq!(parsed.positions, vec![pos]);
        assert_eq!(parsed.uvs, vec![uv]);
        assert_eq!(parsed.texture_bytes, tex);
    }
}
