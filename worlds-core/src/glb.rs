use std::collections::BTreeMap;

use base64::Engine as _;
use glam::{Mat3, Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::AssetError;

pub const GLB_MAGIC: [u8; 4] = *b"glTF";
pub const GLB_VERSION: u32 = 2;
const CHUNK_TYPE_JSON: u32 = 0x4E4F_534A; // "JSON"
const CHUNK_TYPE_BIN: u32 = 0x004E_4942; // "BIN\0"

const GLTF_COMPONENT_UNSIGNED_BYTE: u32 = 5121;
const GLTF_COMPONENT_UNSIGNED_SHORT: u32 = 5123;
const GLTF_COMPONENT_UNSIGNED_INT: u32 = 5125;
const GLTF_COMPONENT_FLOAT: u32 = 5126;
const GLTF_TARGET_ARRAY_BUFFER: u32 = 34962;
const GLTF_TARGET_ELEMENT_ARRAY_BUFFER: u32 = 34963;
const GLTF_WRAP_REPEAT: u32 = 10497;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scene: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scenes: Vec<GltfScene>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    nodes: Vec<GltfNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    buffers: Vec<GltfBuffer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    buffer_views: Vec<GltfBufferView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    accessors: Vec<GltfAccessor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    meshes: Vec<GltfMesh>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    materials: Vec<GltfMaterial>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    textures: Vec<GltfTexture>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    samplers: Vec<GltfSampler>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<GltfImage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extensions_used: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extensions_required: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfScene {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    nodes: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    children: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mesh: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    matrix: Option<[f32; 16]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    translation: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rotation: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scale: Option<[f32; 3]>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    indices: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    material: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfMaterial {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pbr_metallic_roughness: Option<GltfPbrMetallicRoughness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    normal_texture: Option<GltfNormalTextureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    occlusion_texture: Option<GltfOcclusionTextureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    emissive_texture: Option<GltfTextureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    emissive_factor: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alpha_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alpha_cutoff: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    double_sided: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfPbrMetallicRoughness {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_color_factor: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_color_texture: Option<GltfTextureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metallic_factor: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    roughness_factor: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metallic_roughness_texture: Option<GltfTextureInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfTextureInfo {
    index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tex_coord: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfNormalTextureInfo {
    index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tex_coord: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scale: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfOcclusionTextureInfo {
    index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tex_coord: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    strength: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfTexture {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sampler: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GltfSampler {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mag_filter: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    min_filter: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wrap_s: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wrap_t: Option<u32>,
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

/// glTF 2.0 primitive rendering topology mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrimitiveTopology {
    Points,
    Lines,
    LineLoop,
    LineStrip,
    #[default]
    Triangles,
    TriangleStrip,
    TriangleFan,
}

impl Zeroize for PrimitiveTopology {
    fn zeroize(&mut self) {
        *self = Self::Triangles;
    }
}

impl PrimitiveTopology {
    fn from_gltf_mode(mode: u32) -> Result<Self, AssetError> {
        match mode {
            0 => Ok(Self::Points),
            1 => Ok(Self::Lines),
            2 => Ok(Self::LineLoop),
            3 => Ok(Self::LineStrip),
            4 => Ok(Self::Triangles),
            5 => Ok(Self::TriangleStrip),
            6 => Ok(Self::TriangleFan),
            other => Err(AssetError::InvalidFormat(format!(
                "unsupported glTF primitive mode {other}"
            ))),
        }
    }

    fn to_gltf_mode(self) -> u32 {
        match self {
            Self::Points => 0,
            Self::Lines => 1,
            Self::LineLoop => 2,
            Self::LineStrip => 3,
            Self::Triangles => 4,
            Self::TriangleStrip => 5,
            Self::TriangleFan => 6,
        }
    }
}

/// Structured submesh range within a flattened [`VolatileMesh`] / [`GpuUploadBuffer`].
#[derive(Debug, Clone, PartialEq, Eq, Zeroize)]
pub struct MeshSubmesh {
    pub mesh_index: usize,
    pub primitive_index: usize,
    pub node_name: Option<String>,
    pub mesh_name: Option<String>,
    pub vertex_offset: usize,
    pub vertex_count: usize,
    pub index_offset: usize,
    pub index_count: usize,
    pub topology: PrimitiveTopology,
    pub material_index: Option<usize>,
}

/// glTF 2.0 material alpha rendering mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlphaMode {
    #[default]
    Opaque,
    Mask,
    Blend,
}

impl Zeroize for AlphaMode {
    fn zeroize(&mut self) {
        *self = Self::Opaque;
    }
}

impl AlphaMode {
    fn from_gltf_str(mode: &str) -> Result<Self, AssetError> {
        match mode {
            "OPAQUE" => Ok(Self::Opaque),
            "MASK" => Ok(Self::Mask),
            "BLEND" => Ok(Self::Blend),
            other => Err(AssetError::InvalidFormat(format!(
                "unsupported glTF material alphaMode '{other}'"
            ))),
        }
    }

    fn as_gltf_str(self) -> &'static str {
        match self {
            Self::Opaque => "OPAQUE",
            Self::Mask => "MASK",
            Self::Blend => "BLEND",
        }
    }
}

/// Reference from a PBR material channel to an entry in `textures`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Zeroize)]
pub struct PbrTextureRef {
    pub texture_index: usize,
    pub tex_coord: u32,
}

/// Metallic-roughness PBR material definition parsed from glTF 2.0.
#[derive(Debug, Clone, PartialEq, Zeroize)]
pub struct PbrMaterial {
    pub name: Option<String>,
    pub base_color_factor: [f32; 4],
    pub base_color_texture: Option<PbrTextureRef>,
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    pub metallic_roughness_texture: Option<PbrTextureRef>,
    pub normal_texture: Option<PbrTextureRef>,
    pub normal_scale: f32,
    pub occlusion_texture: Option<PbrTextureRef>,
    pub occlusion_strength: f32,
    pub emissive_texture: Option<PbrTextureRef>,
    pub emissive_factor: [f32; 3],
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
}

impl Default for PbrMaterial {
    fn default() -> Self {
        Self {
            name: None,
            base_color_factor: [1.0, 1.0, 1.0, 1.0],
            base_color_texture: None,
            metallic_factor: 1.0,
            roughness_factor: 1.0,
            metallic_roughness_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_texture: None,
            emissive_factor: [0.0, 0.0, 0.0],
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
        }
    }
}

/// Texture sampling parameters parsed from glTF 2.0 `samplers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Zeroize)]
pub struct TextureSampler {
    pub mag_filter: Option<u32>,
    pub min_filter: Option<u32>,
    pub wrap_s: u32,
    pub wrap_t: u32,
}

impl Default for TextureSampler {
    fn default() -> Self {
        Self {
            mag_filter: None,
            min_filter: None,
            wrap_s: GLTF_WRAP_REPEAT,
            wrap_t: GLTF_WRAP_REPEAT,
        }
    }
}

/// Embedded image texture extracted in volatile RAM.
#[derive(Debug, Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct EmbeddedTexture {
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub sampler: TextureSampler,
}

/// Decoded in-memory mesh representation parsed from a GLB binary container.
#[derive(Debug, Clone, Zeroize, ZeroizeOnDrop)]
pub struct VolatileMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub submeshes: Vec<MeshSubmesh>,
    pub materials: Vec<PbrMaterial>,
    pub textures: Vec<EmbeddedTexture>,
    pub texture_bytes: Vec<u8>,
}

/// GPU-ready vertex/UV/normal/tangent/index/PBR buffer produced exclusively in RAM after watermarking.
#[derive(Debug, Clone)]
pub struct GpuUploadBuffer {
    pub asset_hash: [u8; 32],
    pub vertex_positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub submeshes: Vec<MeshSubmesh>,
    pub materials: Vec<PbrMaterial>,
    pub textures: Vec<EmbeddedTexture>,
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
            normals: Vec::new(),
            tangents: Vec::new(),
            uvs,
            indices: Vec::new(),
            submeshes: Vec::new(),
            materials: Vec::new(),
            textures: Vec::new(),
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
        let mut bin = Vec::new();
        let mut buffer_views = Vec::new();
        let mut accessors = Vec::new();
        let mut attributes = BTreeMap::new();

        // BufferView + Accessor: POSITION (VEC3 FLOAT)
        let pos_offset = bin.len();
        for p in &self.positions {
            bin.extend_from_slice(&p[0].to_le_bytes());
            bin.extend_from_slice(&p[1].to_le_bytes());
            bin.extend_from_slice(&p[2].to_le_bytes());
        }
        let pos_view_idx = buffer_views.len();
        buffer_views.push(GltfBufferView {
            buffer: 0,
            byte_offset: pos_offset,
            byte_length: bin.len() - pos_offset,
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

        // Optional NORMAL (VEC3 FLOAT)
        if !self.normals.is_empty() && self.normals.len() == self.positions.len() {
            let norm_offset = bin.len();
            for n in &self.normals {
                bin.extend_from_slice(&n[0].to_le_bytes());
                bin.extend_from_slice(&n[1].to_le_bytes());
                bin.extend_from_slice(&n[2].to_le_bytes());
            }
            let norm_view_idx = buffer_views.len();
            buffer_views.push(GltfBufferView {
                buffer: 0,
                byte_offset: norm_offset,
                byte_length: bin.len() - norm_offset,
                byte_stride: None,
                target: Some(GLTF_TARGET_ARRAY_BUFFER),
            });
            let norm_accessor_idx = accessors.len();
            accessors.push(GltfAccessor {
                buffer_view: Some(norm_view_idx),
                byte_offset: 0,
                component_type: GLTF_COMPONENT_FLOAT,
                count: self.normals.len(),
                accessor_type: "VEC3".to_string(),
                normalized: None,
                min: None,
                max: None,
            });
            attributes.insert("NORMAL".to_string(), norm_accessor_idx);
        }

        // Optional TANGENT (VEC4 FLOAT)
        if !self.tangents.is_empty() && self.tangents.len() == self.positions.len() {
            let tan_offset = bin.len();
            for t in &self.tangents {
                bin.extend_from_slice(&t[0].to_le_bytes());
                bin.extend_from_slice(&t[1].to_le_bytes());
                bin.extend_from_slice(&t[2].to_le_bytes());
                bin.extend_from_slice(&t[3].to_le_bytes());
            }
            let tan_view_idx = buffer_views.len();
            buffer_views.push(GltfBufferView {
                buffer: 0,
                byte_offset: tan_offset,
                byte_length: bin.len() - tan_offset,
                byte_stride: None,
                target: Some(GLTF_TARGET_ARRAY_BUFFER),
            });
            let tan_accessor_idx = accessors.len();
            accessors.push(GltfAccessor {
                buffer_view: Some(tan_view_idx),
                byte_offset: 0,
                component_type: GLTF_COMPONENT_FLOAT,
                count: self.tangents.len(),
                accessor_type: "VEC4".to_string(),
                normalized: None,
                min: None,
                max: None,
            });
            attributes.insert("TANGENT".to_string(), tan_accessor_idx);
        }

        // Optional TEXCOORD_0 (VEC2 FLOAT)
        if !self.uvs.is_empty() {
            let uv_offset = bin.len();
            for uv in &self.uvs {
                bin.extend_from_slice(&uv[0].to_le_bytes());
                bin.extend_from_slice(&uv[1].to_le_bytes());
            }
            let uv_view_idx = buffer_views.len();
            buffer_views.push(GltfBufferView {
                buffer: 0,
                byte_offset: uv_offset,
                byte_length: bin.len() - uv_offset,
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

        // Optional indices (SCALAR UNSIGNED_INT)
        let indices_accessor_idx = if !self.indices.is_empty() {
            let idx_offset = bin.len();
            for &idx in &self.indices {
                bin.extend_from_slice(&idx.to_le_bytes());
            }
            let idx_view_idx = buffer_views.len();
            buffer_views.push(GltfBufferView {
                buffer: 0,
                byte_offset: idx_offset,
                byte_length: bin.len() - idx_offset,
                byte_stride: None,
                target: Some(GLTF_TARGET_ELEMENT_ARRAY_BUFFER),
            });
            let acc_idx = accessors.len();
            accessors.push(GltfAccessor {
                buffer_view: Some(idx_view_idx),
                byte_offset: 0,
                component_type: GLTF_COMPONENT_UNSIGNED_INT,
                count: self.indices.len(),
                accessor_type: "SCALAR".to_string(),
                normalized: None,
                min: None,
                max: None,
            });
            Some(acc_idx)
        } else {
            None
        };

        // Embedded textures / images / samplers / materials
        let mut images = Vec::new();
        let mut samplers = Vec::new();
        let mut textures = Vec::new();
        if !self.textures.is_empty() {
            for tex in &self.textures {
                while !bin.len().is_multiple_of(4) {
                    bin.push(0x00);
                }
                let img_offset = bin.len();
                bin.extend_from_slice(&tex.bytes);
                let img_view_idx = buffer_views.len();
                buffer_views.push(GltfBufferView {
                    buffer: 0,
                    byte_offset: img_offset,
                    byte_length: tex.bytes.len(),
                    byte_stride: None,
                    target: None,
                });
                let img_idx = images.len();
                images.push(GltfImage {
                    buffer_view: Some(img_view_idx),
                    mime_type: Some(tex.mime_type.clone()),
                    uri: None,
                });
                let sampler_idx = samplers.len();
                samplers.push(GltfSampler {
                    name: None,
                    mag_filter: tex.sampler.mag_filter,
                    min_filter: tex.sampler.min_filter,
                    wrap_s: Some(tex.sampler.wrap_s),
                    wrap_t: Some(tex.sampler.wrap_t),
                });
                textures.push(GltfTexture {
                    name: None,
                    sampler: Some(sampler_idx),
                    source: Some(img_idx),
                });
            }
        } else if !self.texture_bytes.is_empty() {
            let tex_offset = bin.len();
            bin.extend_from_slice(&self.texture_bytes);
            let tex_view_idx = buffer_views.len();
            buffer_views.push(GltfBufferView {
                buffer: 0,
                byte_offset: tex_offset,
                byte_length: self.texture_bytes.len(),
                byte_stride: None,
                target: None,
            });
            images.push(GltfImage {
                buffer_view: Some(tex_view_idx),
                mime_type: Some(detect_image_mime_type(&self.texture_bytes).to_string()),
                uri: None,
            });
        }

        let materials: Vec<GltfMaterial> =
            self.materials.iter().map(pbr_material_to_gltf).collect();

        let (mode, material) = self
            .submeshes
            .first()
            .map(|s| (Some(s.topology.to_gltf_mode()), s.material_index))
            .unwrap_or((None, None));

        let bin_raw_len = bin.len();
        let bin_padded_len = align4(bin_raw_len);

        let document = GltfDocument {
            asset: GltfAssetHeader {
                version: "2.0".to_string(),
                generator: Some("linkpoint-worlds-core".to_string()),
            },
            scene: None,
            scenes: Vec::new(),
            nodes: Vec::new(),
            buffers: vec![GltfBuffer {
                byte_length: bin_raw_len,
            }],
            buffer_views,
            accessors,
            meshes: vec![GltfMesh {
                name: None,
                primitives: vec![GltfPrimitive {
                    attributes,
                    indices: indices_accessor_idx,
                    mode,
                    material,
                }],
            }],
            materials,
            textures,
            samplers,
            images,
            extensions_used: Vec::new(),
            extensions_required: Vec::new(),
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
        out.extend_from_slice(&bin);
        bin.zeroize();
        while out.len() < total_len {
            out.push(0x00); // GLB BIN chunks are zero-padded to 4-byte alignment
        }

        Ok(out)
    }

    /// Parses a standard glTF 2.0 `.glb` byte slice directly in volatile RAM into a
    /// `VolatileMesh`, preserving deterministic vertex ordering across scenes, nodes, meshes,
    /// and primitives.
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

        // Standard glTF 2.0 path when `meshes` or `extensionsRequired` is present.
        if raw_json.get("meshes").is_some() || raw_json.get("extensionsRequired").is_some() {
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

        // Inspect required extensions before parsing any buffers or accessors so unsupported
        // extensions (such as Draco compression or mesh quantization) fail fast with guidance.
        check_required_extensions(doc)?;

        if doc.meshes.is_empty() {
            return Err(AssetError::InvalidFormat(
                "glTF 2.0 document contains no meshes".into(),
            ));
        }

        let ExtractedPbrAssets {
            materials,
            textures,
            primary_texture_bytes,
        } = extract_materials_and_textures(doc, bin)?;
        let mut builder = GltfMeshBuilder::new(doc, bin);
        builder.traverse_scene()?;

        Ok(builder.finish(materials, textures, primary_texture_bytes))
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
            normals: Vec::new(),
            tangents: Vec::new(),
            uvs,
            indices: Vec::new(),
            submeshes: Vec::new(),
            materials: Vec::new(),
            textures: Vec::new(),
            texture_bytes,
        })
    }

    /// Converts the watermarked volatile mesh into a GPU upload buffer by moving its buffers.
    pub fn into_gpu_upload_buffer(mut self, asset_hash: [u8; 32]) -> GpuUploadBuffer {
        GpuUploadBuffer {
            asset_hash,
            vertex_positions: std::mem::take(&mut self.positions),
            normals: std::mem::take(&mut self.normals),
            tangents: std::mem::take(&mut self.tangents),
            uvs: std::mem::take(&mut self.uvs),
            indices: std::mem::take(&mut self.indices),
            submeshes: std::mem::take(&mut self.submeshes),
            materials: std::mem::take(&mut self.materials),
            textures: std::mem::take(&mut self.textures),
            texture_bytes: std::mem::take(&mut self.texture_bytes),
        }
    }
}

fn check_required_extensions(doc: &GltfDocument) -> Result<(), AssetError> {
    if let Some(ext) = doc.extensions_required.first() {
        let export_hint = match ext.as_str() {
            "KHR_draco_mesh_compression" => {
                "Re-export the GLB with Draco mesh compression disabled.".to_string()
            }
            "KHR_mesh_quantization" => {
                "Re-export the GLB with mesh quantization disabled.".to_string()
            }
            other => {
                format!("Re-export the GLB as standard glTF 2.0 with '{other}' disabled.")
            }
        };
        return Err(AssetError::UnsupportedGltfExtension {
            extension: ext.clone(),
            export_hint,
        });
    }
    Ok(())
}

struct GltfMeshBuilder<'a> {
    doc: &'a GltfDocument,
    bin: &'a [u8],
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    tangents: Vec<[f32; 4]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    submeshes: Vec<MeshSubmesh>,
    has_any_tangents: bool,
    has_any_uvs: bool,
}

impl<'a> GltfMeshBuilder<'a> {
    fn new(doc: &'a GltfDocument, bin: &'a [u8]) -> Self {
        Self {
            doc,
            bin,
            positions: Vec::new(),
            normals: Vec::new(),
            tangents: Vec::new(),
            uvs: Vec::new(),
            indices: Vec::new(),
            submeshes: Vec::new(),
            has_any_tangents: false,
            has_any_uvs: false,
        }
    }

    fn traverse_scene(&mut self) -> Result<(), AssetError> {
        if !self.doc.scenes.is_empty() {
            let scene_idx = self.doc.scene.unwrap_or(0);
            let scene = self.doc.scenes.get(scene_idx).ok_or_else(|| {
                AssetError::InvalidFormat(format!("glTF scene index {scene_idx} out of bounds"))
            })?;
            let mut visiting = vec![false; self.doc.nodes.len()];
            for &root_idx in &scene.nodes {
                self.visit_node(root_idx, Mat4::IDENTITY, &mut visiting)?;
            }
            return Ok(());
        }

        if !self.doc.nodes.is_empty() {
            let mut is_child = vec![false; self.doc.nodes.len()];
            for node in &self.doc.nodes {
                for &child_idx in &node.children {
                    if child_idx >= self.doc.nodes.len() {
                        return Err(AssetError::InvalidFormat(format!(
                            "glTF node child index {child_idx} out of bounds"
                        )));
                    }
                    is_child[child_idx] = true;
                }
            }
            let mut visiting = vec![false; self.doc.nodes.len()];
            for (node_idx, &child) in is_child.iter().enumerate() {
                if !child {
                    self.visit_node(node_idx, Mat4::IDENTITY, &mut visiting)?;
                }
            }
            return Ok(());
        }

        for mesh_idx in 0..self.doc.meshes.len() {
            self.append_mesh(mesh_idx, None, Mat4::IDENTITY)?;
        }
        Ok(())
    }

    fn visit_node(
        &mut self,
        node_idx: usize,
        parent_world: Mat4,
        visiting: &mut [bool],
    ) -> Result<(), AssetError> {
        let node = self.doc.nodes.get(node_idx).ok_or_else(|| {
            AssetError::InvalidFormat(format!("glTF node index {node_idx} out of bounds"))
        })?;
        if visiting[node_idx] {
            return Err(AssetError::InvalidFormat(format!(
                "glTF node hierarchy contains a cycle at node {node_idx}"
            )));
        }
        visiting[node_idx] = true;

        let world = parent_world * node_local_matrix(node);
        if let Some(mesh_idx) = node.mesh {
            self.append_mesh(mesh_idx, node.name.as_deref(), world)?;
        }
        for &child_idx in &node.children {
            self.visit_node(child_idx, world, visiting)?;
        }

        visiting[node_idx] = false;
        Ok(())
    }

    fn append_mesh(
        &mut self,
        mesh_idx: usize,
        node_name: Option<&str>,
        world: Mat4,
    ) -> Result<(), AssetError> {
        let mesh = self.doc.meshes.get(mesh_idx).ok_or_else(|| {
            AssetError::InvalidFormat(format!("glTF mesh index {mesh_idx} out of bounds"))
        })?;
        for (prim_idx, primitive) in mesh.primitives.iter().enumerate() {
            self.append_primitive(
                mesh_idx,
                mesh.name.as_deref(),
                node_name,
                prim_idx,
                primitive,
                world,
            )?;
        }
        Ok(())
    }

    fn append_primitive(
        &mut self,
        mesh_idx: usize,
        mesh_name: Option<&str>,
        node_name: Option<&str>,
        prim_idx: usize,
        primitive: &GltfPrimitive,
        world: Mat4,
    ) -> Result<(), AssetError> {
        let topology = PrimitiveTopology::from_gltf_mode(primitive.mode.unwrap_or(4))?;
        if let Some(mat_idx) = primitive.material {
            if mat_idx >= self.doc.materials.len() {
                return Err(AssetError::InvalidFormat(format!(
                    "glTF material index {mat_idx} out of bounds"
                )));
            }
        }

        let pos_acc_idx = *primitive.attributes.get("POSITION").ok_or_else(|| {
            AssetError::InvalidFormat("glTF primitive missing POSITION attribute".into())
        })?;
        let vertex_offset = self.positions.len();
        read_vec3_f32_accessor(
            self.doc,
            self.bin,
            pos_acc_idx,
            "POSITION",
            &mut self.positions,
        )?;
        let vertex_count = self.positions.len() - vertex_offset;

        if world != Mat4::IDENTITY {
            for pos in &mut self.positions[vertex_offset..] {
                *pos = world.transform_point3(Vec3::from_array(*pos)).to_array();
            }
        }

        let index_offset = self.indices.len();
        if let Some(indices_acc_idx) = primitive.indices {
            read_indices_accessor(
                self.doc,
                self.bin,
                indices_acc_idx,
                vertex_offset,
                vertex_count,
                &mut self.indices,
            )?;
        }
        let index_count = self.indices.len() - index_offset;

        let linear = Mat3::from_mat4(world);
        let det = linear.determinant();
        let normal_mat = if det.abs() > 1e-12 {
            linear.inverse().transpose()
        } else {
            linear
        };

        if let Some(&norm_acc_idx) = primitive.attributes.get("NORMAL") {
            let norm_start = self.normals.len();
            read_vec3_f32_accessor(
                self.doc,
                self.bin,
                norm_acc_idx,
                "NORMAL",
                &mut self.normals,
            )?;
            let norm_count = self.normals.len() - norm_start;
            if norm_count != vertex_count {
                return Err(AssetError::InvalidFormat(format!(
                    "glTF NORMAL count ({norm_count}) does not match POSITION count ({vertex_count})"
                )));
            }
            for n in &mut self.normals[norm_start..] {
                let transformed = (normal_mat * Vec3::from_array(*n)).normalize_or_zero();
                *n = if transformed.length_squared() > 0.0 {
                    transformed.to_array()
                } else {
                    [0.0, 1.0, 0.0]
                };
            }
        } else {
            compute_flat_fallback_normals(
                &self.positions[vertex_offset..],
                &self.indices[index_offset..],
                vertex_offset as u32,
                topology,
                &mut self.normals,
            );
        }

        if let Some(&tan_acc_idx) = primitive.attributes.get("TANGENT") {
            if !self.has_any_tangents && vertex_offset > 0 {
                self.tangents.resize(vertex_offset, [0.0, 0.0, 0.0, 0.0]);
            }
            self.has_any_tangents = true;
            let tan_start = self.tangents.len();
            read_vec4_f32_accessor(
                self.doc,
                self.bin,
                tan_acc_idx,
                "TANGENT",
                &mut self.tangents,
            )?;
            let tan_count = self.tangents.len() - tan_start;
            if tan_count != vertex_count {
                return Err(AssetError::InvalidFormat(format!(
                    "glTF TANGENT count ({tan_count}) does not match POSITION count ({vertex_count})"
                )));
            }
            for t in &mut self.tangents[tan_start..] {
                let xyz = (linear * Vec3::new(t[0], t[1], t[2])).normalize_or_zero();
                let w = if det < 0.0 { -t[3] } else { t[3] };
                *t = [xyz.x, xyz.y, xyz.z, w];
            }
        } else if self.has_any_tangents {
            self.tangents
                .resize(self.positions.len(), [0.0, 0.0, 0.0, 0.0]);
        }

        if let Some(&uv_acc_idx) = primitive.attributes.get("TEXCOORD_0") {
            if !self.has_any_uvs && vertex_offset > 0 {
                self.uvs.resize(vertex_offset, [0.0, 0.0]);
            }
            self.has_any_uvs = true;
            let uv_start = self.uvs.len();
            read_vec2_uv_accessor(self.doc, self.bin, uv_acc_idx, &mut self.uvs)?;
            let uv_count = self.uvs.len() - uv_start;
            if uv_count != vertex_count {
                return Err(AssetError::InvalidFormat(format!(
                    "glTF TEXCOORD_0 count ({uv_count}) does not match POSITION count ({vertex_count})"
                )));
            }
        } else if self.has_any_uvs {
            self.uvs.resize(self.positions.len(), [0.0, 0.0]);
        }

        self.submeshes.push(MeshSubmesh {
            mesh_index: mesh_idx,
            primitive_index: prim_idx,
            node_name: node_name.map(str::to_owned),
            mesh_name: mesh_name.map(str::to_owned),
            vertex_offset,
            vertex_count,
            index_offset,
            index_count,
            topology,
            material_index: primitive.material,
        });
        Ok(())
    }

    fn finish(
        self,
        materials: Vec<PbrMaterial>,
        textures: Vec<EmbeddedTexture>,
        texture_bytes: Vec<u8>,
    ) -> VolatileMesh {
        VolatileMesh {
            positions: self.positions,
            normals: self.normals,
            tangents: self.tangents,
            uvs: self.uvs,
            indices: self.indices,
            submeshes: self.submeshes,
            materials,
            textures,
            texture_bytes,
        }
    }
}

fn node_local_matrix(node: &GltfNode) -> Mat4 {
    if let Some(m) = node.matrix {
        return Mat4::from_cols_array(&m);
    }
    let translation = Vec3::from_array(node.translation.unwrap_or([0.0, 0.0, 0.0]));
    let rot_arr = node.rotation.unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let raw_quat = Quat::from_xyzw(rot_arr[0], rot_arr[1], rot_arr[2], rot_arr[3]);
    let rotation = if raw_quat.length_squared() > 0.0 {
        raw_quat.normalize()
    } else {
        Quat::IDENTITY
    };
    let scale = Vec3::from_array(node.scale.unwrap_or([1.0, 1.0, 1.0]));
    Mat4::from_scale_rotation_translation(scale, rotation, translation)
}

fn compute_flat_fallback_normals(
    positions: &[[f32; 3]],
    global_indices: &[u32],
    vertex_offset: u32,
    topology: PrimitiveTopology,
    out: &mut Vec<[f32; 3]>,
) {
    let mut accum = vec![Vec3::ZERO; positions.len()];
    let mut add_tri = |i0: usize, i1: usize, i2: usize| {
        let p0 = Vec3::from_array(positions[i0]);
        let p1 = Vec3::from_array(positions[i1]);
        let p2 = Vec3::from_array(positions[i2]);
        let face_normal = (p1 - p0).cross(p2 - p0).normalize_or_zero();
        if face_normal.length_squared() > 0.0 {
            accum[i0] += face_normal;
            accum[i1] += face_normal;
            accum[i2] += face_normal;
        }
    };

    if !global_indices.is_empty() {
        let local = |idx: u32| (idx - vertex_offset) as usize;
        match topology {
            PrimitiveTopology::Triangles => {
                for tri in global_indices.as_chunks::<3>().0 {
                    add_tri(local(tri[0]), local(tri[1]), local(tri[2]));
                }
            }
            PrimitiveTopology::TriangleStrip => {
                for i in 0..global_indices.len().saturating_sub(2) {
                    let (a, b, c) = if i % 2 == 0 {
                        (
                            global_indices[i],
                            global_indices[i + 1],
                            global_indices[i + 2],
                        )
                    } else {
                        (
                            global_indices[i + 1],
                            global_indices[i],
                            global_indices[i + 2],
                        )
                    };
                    add_tri(local(a), local(b), local(c));
                }
            }
            PrimitiveTopology::TriangleFan => {
                for i in 1..global_indices.len().saturating_sub(1) {
                    add_tri(
                        local(global_indices[0]),
                        local(global_indices[i]),
                        local(global_indices[i + 1]),
                    );
                }
            }
            _ => {}
        }
    } else {
        match topology {
            PrimitiveTopology::Triangles => {
                for base in (0..positions.len().saturating_sub(2)).step_by(3) {
                    add_tri(base, base + 1, base + 2);
                }
            }
            PrimitiveTopology::TriangleStrip => {
                for i in 0..positions.len().saturating_sub(2) {
                    if i % 2 == 0 {
                        add_tri(i, i + 1, i + 2);
                    } else {
                        add_tri(i + 1, i, i + 2);
                    }
                }
            }
            PrimitiveTopology::TriangleFan => {
                for i in 1..positions.len().saturating_sub(1) {
                    add_tri(0, i, i + 1);
                }
            }
            _ => {}
        }
    }

    out.reserve(positions.len());
    for v in accum {
        let n = v.normalize_or_zero();
        if n.length_squared() > 0.0 {
            out.push(n.to_array());
        } else {
            out.push([0.0, 1.0, 0.0]);
        }
    }
}

fn pbr_material_to_gltf(mat: &PbrMaterial) -> GltfMaterial {
    let to_tex_info = |r: PbrTextureRef| GltfTextureInfo {
        index: r.texture_index,
        tex_coord: (r.tex_coord != 0).then_some(r.tex_coord),
    };
    GltfMaterial {
        name: mat.name.clone(),
        pbr_metallic_roughness: Some(GltfPbrMetallicRoughness {
            base_color_factor: Some(mat.base_color_factor),
            base_color_texture: mat.base_color_texture.map(to_tex_info),
            metallic_factor: Some(mat.metallic_factor),
            roughness_factor: Some(mat.roughness_factor),
            metallic_roughness_texture: mat.metallic_roughness_texture.map(to_tex_info),
        }),
        normal_texture: mat.normal_texture.map(|r| GltfNormalTextureInfo {
            index: r.texture_index,
            tex_coord: (r.tex_coord != 0).then_some(r.tex_coord),
            scale: Some(mat.normal_scale),
        }),
        occlusion_texture: mat.occlusion_texture.map(|r| GltfOcclusionTextureInfo {
            index: r.texture_index,
            tex_coord: (r.tex_coord != 0).then_some(r.tex_coord),
            strength: Some(mat.occlusion_strength),
        }),
        emissive_texture: mat.emissive_texture.map(to_tex_info),
        emissive_factor: Some(mat.emissive_factor),
        alpha_mode: Some(mat.alpha_mode.as_gltf_str().to_string()),
        alpha_cutoff: Some(mat.alpha_cutoff),
        double_sided: Some(mat.double_sided),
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
    semantic: &str,
    out: &mut Vec<[f32; 3]>,
) -> Result<(), AssetError> {
    let accessor = doc.accessors.get(accessor_idx).ok_or_else(|| {
        AssetError::InvalidFormat(format!("glTF accessor index {accessor_idx} out of bounds"))
    })?;
    if accessor.accessor_type != "VEC3" || accessor.component_type != GLTF_COMPONENT_FLOAT {
        return Err(AssetError::InvalidFormat(format!(
            "glTF {semantic} accessor must be VEC3 FLOAT (5126), got {} ({})",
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

fn read_vec4_f32_accessor(
    doc: &GltfDocument,
    bin: &[u8],
    accessor_idx: usize,
    semantic: &str,
    out: &mut Vec<[f32; 4]>,
) -> Result<(), AssetError> {
    let accessor = doc.accessors.get(accessor_idx).ok_or_else(|| {
        AssetError::InvalidFormat(format!("glTF accessor index {accessor_idx} out of bounds"))
    })?;
    if accessor.accessor_type != "VEC4" || accessor.component_type != GLTF_COMPONENT_FLOAT {
        return Err(AssetError::InvalidFormat(format!(
            "glTF {semantic} accessor must be VEC4 FLOAT (5126), got {} ({})",
            accessor.accessor_type, accessor.component_type
        )));
    }
    let (acc, data, stride) = resolve_accessor_slice(doc, bin, accessor_idx, 16)?;
    out.reserve(acc.count);
    for i in 0..acc.count {
        let off = i * stride;
        out.push([
            f32::from_le_bytes(data[off..off + 4].try_into().unwrap()),
            f32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()),
            f32::from_le_bytes(data[off + 8..off + 12].try_into().unwrap()),
            f32::from_le_bytes(data[off + 12..off + 16].try_into().unwrap()),
        ]);
    }
    Ok(())
}

fn read_indices_accessor(
    doc: &GltfDocument,
    bin: &[u8],
    accessor_idx: usize,
    vertex_offset: usize,
    vertex_count: usize,
    out: &mut Vec<u32>,
) -> Result<(), AssetError> {
    let accessor = doc.accessors.get(accessor_idx).ok_or_else(|| {
        AssetError::InvalidFormat(format!("glTF accessor index {accessor_idx} out of bounds"))
    })?;
    if accessor.accessor_type != "SCALAR" {
        return Err(AssetError::InvalidFormat(format!(
            "glTF indices accessor must be SCALAR, got {}",
            accessor.accessor_type
        )));
    }
    let base_vertex = u32::try_from(vertex_offset)
        .map_err(|_| AssetError::InvalidFormat("glTF vertex offset exceeds u32".into()))?;
    out.reserve(accessor.count);

    let mut push_checked = |local_idx: u32| -> Result<(), AssetError> {
        if (local_idx as usize) >= vertex_count {
            return Err(AssetError::InvalidFormat(format!(
                "glTF index {local_idx} out of bounds for primitive vertex count {vertex_count}"
            )));
        }
        let global_idx = base_vertex
            .checked_add(local_idx)
            .ok_or_else(|| AssetError::InvalidFormat("glTF global vertex index overflow".into()))?;
        out.push(global_idx);
        Ok(())
    };

    match accessor.component_type {
        GLTF_COMPONENT_UNSIGNED_BYTE => {
            let (acc, data, stride) = resolve_accessor_slice(doc, bin, accessor_idx, 1)?;
            for i in 0..acc.count {
                push_checked(data[i * stride] as u32)?;
            }
            Ok(())
        }
        GLTF_COMPONENT_UNSIGNED_SHORT => {
            let (acc, data, stride) = resolve_accessor_slice(doc, bin, accessor_idx, 2)?;
            for i in 0..acc.count {
                let off = i * stride;
                let idx = u16::from_le_bytes(data[off..off + 2].try_into().unwrap());
                push_checked(idx as u32)?;
            }
            Ok(())
        }
        GLTF_COMPONENT_UNSIGNED_INT => {
            let (acc, data, stride) = resolve_accessor_slice(doc, bin, accessor_idx, 4)?;
            for i in 0..acc.count {
                let off = i * stride;
                let idx = u32::from_le_bytes(data[off..off + 4].try_into().unwrap());
                push_checked(idx)?;
            }
            Ok(())
        }
        other => Err(AssetError::InvalidFormat(format!(
            "unsupported glTF indices componentType {other}"
        ))),
    }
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

fn decode_gltf_image(
    doc: &GltfDocument,
    bin: &[u8],
    image: &GltfImage,
) -> Result<(String, Vec<u8>), AssetError> {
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
        let bytes = bin[view.byte_offset..end].to_vec();
        let mime = image
            .mime_type
            .clone()
            .unwrap_or_else(|| detect_image_mime_type(&bytes).to_string());
        return Ok((mime, bytes));
    }

    if let Some(uri) = &image.uri {
        if let Some((prefix, b64)) = uri.split_once(";base64,") {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| {
                    AssetError::InvalidFormat(format!("invalid glTF image data URI: {e}"))
                })?;
            let mime = image
                .mime_type
                .clone()
                .or_else(|| {
                    prefix
                        .strip_prefix("data:")
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| detect_image_mime_type(&decoded).to_string());
            return Ok((mime, decoded));
        }
    }

    Ok((
        image
            .mime_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".to_string()),
        Vec::new(),
    ))
}

struct ExtractedPbrAssets {
    materials: Vec<PbrMaterial>,
    textures: Vec<EmbeddedTexture>,
    primary_texture_bytes: Vec<u8>,
}

fn extract_materials_and_textures(
    doc: &GltfDocument,
    bin: &[u8],
) -> Result<ExtractedPbrAssets, AssetError> {
    let mut decoded_images: Vec<(String, Vec<u8>)> = Vec::with_capacity(doc.images.len());
    for image in &doc.images {
        decoded_images.push(decode_gltf_image(doc, bin, image)?);
    }

    let mut textures = Vec::new();
    if !doc.textures.is_empty() {
        textures.reserve(doc.textures.len());
        for tex in &doc.textures {
            let sampler = if let Some(sampler_idx) = tex.sampler {
                let s = doc.samplers.get(sampler_idx).ok_or_else(|| {
                    AssetError::InvalidFormat(format!(
                        "glTF sampler index {sampler_idx} out of bounds"
                    ))
                })?;
                TextureSampler {
                    mag_filter: s.mag_filter,
                    min_filter: s.min_filter,
                    wrap_s: s.wrap_s.unwrap_or(GLTF_WRAP_REPEAT),
                    wrap_t: s.wrap_t.unwrap_or(GLTF_WRAP_REPEAT),
                }
            } else {
                TextureSampler::default()
            };

            let (mime_type, bytes) = if let Some(img_idx) = tex.source {
                let (mime, raw) = decoded_images.get(img_idx).ok_or_else(|| {
                    AssetError::InvalidFormat(format!(
                        "glTF texture image source index {img_idx} out of bounds"
                    ))
                })?;
                (mime.clone(), raw.clone())
            } else {
                ("application/octet-stream".to_string(), Vec::new())
            };

            textures.push(EmbeddedTexture {
                mime_type,
                bytes,
                sampler,
            });
        }
        for (_, raw) in &mut decoded_images {
            raw.zeroize();
        }
    } else {
        textures.reserve(decoded_images.len());
        for (mime_type, bytes) in decoded_images {
            textures.push(EmbeddedTexture {
                mime_type,
                bytes,
                sampler: TextureSampler::default(),
            });
        }
    }

    let mut materials = Vec::with_capacity(doc.materials.len());
    let tex_count = textures.len();
    let validate_tex_ref =
        |index: usize, tex_coord: Option<u32>| -> Result<PbrTextureRef, AssetError> {
            if index >= tex_count {
                return Err(AssetError::InvalidFormat(format!(
                    "glTF material texture index {index} out of bounds"
                )));
            }
            Ok(PbrTextureRef {
                texture_index: index,
                tex_coord: tex_coord.unwrap_or(0),
            })
        };

    for mat in &doc.materials {
        let pbr = mat.pbr_metallic_roughness.as_ref();
        let base_color_texture = pbr
            .and_then(|p| p.base_color_texture.as_ref())
            .map(|t| validate_tex_ref(t.index, t.tex_coord))
            .transpose()?;
        let metallic_roughness_texture = pbr
            .and_then(|p| p.metallic_roughness_texture.as_ref())
            .map(|t| validate_tex_ref(t.index, t.tex_coord))
            .transpose()?;
        let normal_texture = mat
            .normal_texture
            .as_ref()
            .map(|t| validate_tex_ref(t.index, t.tex_coord))
            .transpose()?;
        let occlusion_texture = mat
            .occlusion_texture
            .as_ref()
            .map(|t| validate_tex_ref(t.index, t.tex_coord))
            .transpose()?;
        let emissive_texture = mat
            .emissive_texture
            .as_ref()
            .map(|t| validate_tex_ref(t.index, t.tex_coord))
            .transpose()?;
        let alpha_mode = mat
            .alpha_mode
            .as_deref()
            .map(AlphaMode::from_gltf_str)
            .transpose()?
            .unwrap_or_default();

        materials.push(PbrMaterial {
            name: mat.name.clone(),
            base_color_factor: pbr
                .and_then(|p| p.base_color_factor)
                .unwrap_or([1.0, 1.0, 1.0, 1.0]),
            base_color_texture,
            metallic_factor: pbr.and_then(|p| p.metallic_factor).unwrap_or(1.0),
            roughness_factor: pbr.and_then(|p| p.roughness_factor).unwrap_or(1.0),
            metallic_roughness_texture,
            normal_texture,
            normal_scale: mat
                .normal_texture
                .as_ref()
                .and_then(|t| t.scale)
                .unwrap_or(1.0),
            occlusion_texture,
            occlusion_strength: mat
                .occlusion_texture
                .as_ref()
                .and_then(|t| t.strength)
                .unwrap_or(1.0),
            emissive_texture,
            emissive_factor: mat.emissive_factor.unwrap_or([0.0, 0.0, 0.0]),
            alpha_mode,
            alpha_cutoff: mat.alpha_cutoff.unwrap_or(0.5),
            double_sided: mat.double_sided.unwrap_or(false),
        });
    }

    // Preserve primary `texture_bytes` for legacy callers: prefer the first material's base color
    // texture, otherwise fall back to the first non-empty embedded texture.
    let primary_texture_bytes = materials
        .iter()
        .find_map(|m| m.base_color_texture)
        .and_then(|r| textures.get(r.texture_index))
        .filter(|t| !t.bytes.is_empty())
        .or_else(|| textures.iter().find(|t| !t.bytes.is_empty()))
        .map(|t| t.bytes.clone())
        .unwrap_or_default();

    Ok(ExtractedPbrAssets {
        materials,
        textures,
        primary_texture_bytes,
    })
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

    fn push_vec3(bin: &mut Vec<u8>, items: &[[f32; 3]]) -> (usize, usize) {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let offset = bin.len();
        for p in items {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        (offset, bin.len() - offset)
    }

    fn push_vec4(bin: &mut Vec<u8>, items: &[[f32; 4]]) -> (usize, usize) {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let offset = bin.len();
        for p in items {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        (offset, bin.len() - offset)
    }

    fn push_vec2(bin: &mut Vec<u8>, items: &[[f32; 2]]) -> (usize, usize) {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let offset = bin.len();
        for p in items {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        (offset, bin.len() - offset)
    }

    fn assert_vec3_approx(actual: [f32; 3], expected: [f32; 3], eps: f32) {
        for axis in 0..3 {
            assert!(
                (actual[axis] - expected[axis]).abs() <= eps,
                "axis {axis} mismatch: actual={actual:?}, expected={expected:?}"
            );
        }
    }

    #[test]
    fn decodes_indexed_meshes_for_u8_u16_and_u32_index_buffers() {
        let verts = [
            [0.0_f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ];
        let mut bin = Vec::new();
        let (pos_off, pos_len) = push_vec3(&mut bin, &verts);

        // u8 indices (6 bytes)
        let idx8_off = bin.len();
        let idx8: [u8; 6] = [0, 1, 2, 0, 2, 3];
        bin.extend_from_slice(&idx8);
        let idx8_len = idx8.len();

        // u16 indices (12 bytes, 4-byte aligned)
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let idx16_off = bin.len();
        let idx16: [u16; 6] = [0, 1, 2, 0, 2, 3];
        for i in idx16 {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let idx16_len = bin.len() - idx16_off;

        // u32 indices (24 bytes)
        let idx32_off = bin.len();
        let idx32: [u32; 6] = [0, 1, 2, 0, 2, 3];
        for i in idx32 {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let idx32_len = bin.len() - idx32_off;

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 },
                { "buffer": 0, "byteOffset": idx8_off, "byteLength": idx8_len, "target": 34963 },
                { "buffer": 0, "byteOffset": idx16_off, "byteLength": idx16_len, "target": 34963 },
                { "buffer": 0, "byteOffset": idx32_off, "byteLength": idx32_len, "target": 34963 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5121, "count": 6, "type": "SCALAR" },
                { "bufferView": 2, "componentType": 5123, "count": 6, "type": "SCALAR" },
                { "bufferView": 3, "componentType": 5125, "count": 6, "type": "SCALAR" }
            ],
            "meshes": [{
                "name": "QuadVariants",
                "primitives": [
                    { "attributes": { "POSITION": 0 }, "indices": 1, "mode": 4 },
                    { "attributes": { "POSITION": 0 }, "indices": 2, "mode": 4 },
                    { "attributes": { "POSITION": 0 }, "indices": 3, "mode": 4 }
                ]
            }]
        });

        let glb = build_glb(&json.to_string(), &bin);
        let parsed = VolatileMesh::from_glb_bytes(&glb).unwrap();

        assert_eq!(parsed.positions.len(), 12);
        assert_eq!(parsed.submeshes.len(), 3);
        assert_eq!(
            parsed.indices,
            vec![
                0, 1, 2, 0, 2, 3, // submesh 0 (u8)
                4, 5, 6, 4, 6, 7, // submesh 1 (u16, offset +4)
                8, 9, 10, 8, 10, 11 // submesh 2 (u32, offset +8)
            ]
        );
        for (i, sub) in parsed.submeshes.iter().enumerate() {
            assert_eq!(sub.vertex_offset, i * 4);
            assert_eq!(sub.vertex_count, 4);
            assert_eq!(sub.index_offset, i * 6);
            assert_eq!(sub.index_count, 6);
            assert_eq!(sub.topology, PrimitiveTopology::Triangles);
        }
    }

    #[test]
    fn applies_multi_node_scene_transforms_to_positions_normals_and_tangents() {
        let positions = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let normals = [[1.0_f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let tangents = [
            [0.0_f32, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, -1.0],
            [1.0, 0.0, 0.0, 1.0],
        ];

        let mut bin = Vec::new();
        let (pos_off, pos_len) = push_vec3(&mut bin, &positions);
        let (norm_off, norm_len) = push_vec3(&mut bin, &normals);
        let (tan_off, tan_len) = push_vec4(&mut bin, &tangents);

        // Parent: translate (10, 0, 0), rotate +90deg around Z (quat [0, 0, sin(45), cos(45)]).
        // Child: translate (0, 2, 0).
        // Combined world transform for child: rotateZ(90) * T(0,2,0) then + (10,0,0)
        //   p = (x, y, z) -> local (x, y+2, z) -> rotZ(90) (-(y+2), x, z) -> +(10,0,0) = (8-y, x, z).
        let s45 = std::f32::consts::FRAC_1_SQRT_2;
        // Matrix node: translate (0, 5, -3) with scale (2, 1, 1) (column-major).
        let mat_cols = Mat4::from_scale_rotation_translation(
            Vec3::new(2.0, 1.0, 1.0),
            Quat::IDENTITY,
            Vec3::new(0.0, 5.0, -3.0),
        )
        .to_cols_array();

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "name": "Main", "nodes": [0, 2] }],
            "nodes": [
                {
                    "name": "Parent",
                    "translation": [10.0, 0.0, 0.0],
                    "rotation": [0.0, 0.0, s45, s45],
                    "children": [1]
                },
                {
                    "name": "ChildPart",
                    "translation": [0.0, 2.0, 0.0],
                    "mesh": 0
                },
                {
                    "name": "MatrixPart",
                    "matrix": mat_cols,
                    "mesh": 0
                }
            ],
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 },
                { "buffer": 0, "byteOffset": norm_off, "byteLength": norm_len, "target": 34962 },
                { "buffer": 0, "byteOffset": tan_off, "byteLength": tan_len, "target": 34962 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC4" }
            ],
            "meshes": [{
                "name": "Tri",
                "primitives": [{
                    "attributes": { "POSITION": 0, "NORMAL": 1, "TANGENT": 2 }
                }]
            }]
        });

        let glb = build_glb(&json.to_string(), &bin);
        let parsed = VolatileMesh::from_glb_bytes(&glb).unwrap();

        assert_eq!(parsed.submeshes.len(), 2);
        assert_eq!(parsed.submeshes[0].node_name.as_deref(), Some("ChildPart"));
        assert_eq!(parsed.submeshes[1].node_name.as_deref(), Some("MatrixPart"));

        // ChildPart positions: (8 - y, x, z)
        assert_vec3_approx(parsed.positions[0], [8.0, 1.0, 0.0], 1e-4);
        assert_vec3_approx(parsed.positions[1], [7.0, 0.0, 0.0], 1e-4);
        assert_vec3_approx(parsed.positions[2], [8.0, 0.0, 1.0], 1e-4);

        // ChildPart normals rotated +90deg around Z: (1,0,0)->(0,1,0), (0,1,0)->(-1,0,0), (0,0,1)->(0,0,1)
        assert_vec3_approx(parsed.normals[0], [0.0, 1.0, 0.0], 1e-4);
        assert_vec3_approx(parsed.normals[1], [-1.0, 0.0, 0.0], 1e-4);
        assert_vec3_approx(parsed.normals[2], [0.0, 0.0, 1.0], 1e-4);

        // ChildPart tangents rotated +90deg around Z with preserved handedness w
        assert_vec3_approx(
            [
                parsed.tangents[0][0],
                parsed.tangents[0][1],
                parsed.tangents[0][2],
            ],
            [-1.0, 0.0, 0.0],
            1e-4,
        );
        assert_eq!(parsed.tangents[0][3], 1.0);
        assert_eq!(parsed.tangents[1][3], -1.0);

        // MatrixPart positions: scale (2,1,1) + translate (0,5,-3)
        assert_vec3_approx(parsed.positions[3], [2.0, 5.0, -3.0], 1e-4);
        assert_vec3_approx(parsed.positions[4], [0.0, 6.0, -3.0], 1e-4);
        assert_vec3_approx(parsed.positions[5], [0.0, 5.0, -2.0], 1e-4);
    }

    #[test]
    fn computes_flat_fallback_normals_when_normal_attribute_is_absent() {
        let positions = [[0.0_f32, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]];
        let mut bin = Vec::new();
        let (pos_off, pos_len) = push_vec3(&mut bin, &positions);

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" }
            ],
            "meshes": [{
                "primitives": [{ "attributes": { "POSITION": 0 } }]
            }]
        });

        let glb = build_glb(&json.to_string(), &bin);
        let parsed = VolatileMesh::from_glb_bytes(&glb).unwrap();
        assert_eq!(parsed.normals.len(), 3);
        for n in &parsed.normals {
            assert_vec3_approx(*n, [0.0, 0.0, 1.0], 1e-5);
        }
    }

    #[test]
    fn extracts_all_pbr_material_channels_and_embedded_textures() {
        let positions = [[0.0_f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let uvs = [[0.0_f32, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let albedo_png = b"\x89PNG\r\n\x1a\nalbedo-bytes";
        let normal_jpg = b"\xFF\xD8\xFFnormal-bytes";
        let mr_png = b"\x89PNG\r\n\x1a\nmetallic-roughness";
        let ao_png = b"\x89PNG\r\n\x1a\nocclusion-uri";
        let emissive_jpg = b"\xFF\xD8\xFFemissive-uri";

        let mut bin = Vec::new();
        let (pos_off, pos_len) = push_vec3(&mut bin, &positions);
        let (uv_off, uv_len) = push_vec2(&mut bin, &uvs);
        let albedo_off = bin.len();
        bin.extend_from_slice(albedo_png);
        let normal_off = bin.len();
        bin.extend_from_slice(normal_jpg);
        let mr_off = bin.len();
        bin.extend_from_slice(mr_png);

        let ao_uri = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(ao_png)
        );
        let emissive_uri = format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(emissive_jpg)
        );

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 },
                { "buffer": 0, "byteOffset": uv_off, "byteLength": uv_len, "target": 34962 },
                { "buffer": 0, "byteOffset": albedo_off, "byteLength": albedo_png.len() },
                { "buffer": 0, "byteOffset": normal_off, "byteLength": normal_jpg.len() },
                { "buffer": 0, "byteOffset": mr_off, "byteLength": mr_png.len() }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2" }
            ],
            "samplers": [
                { "magFilter": 9729, "minFilter": 9987, "wrapS": 33071, "wrapT": 33648 }
            ],
            "images": [
                { "bufferView": 2, "mimeType": "image/png" },
                { "bufferView": 3, "mimeType": "image/jpeg" },
                { "bufferView": 4, "mimeType": "image/png" },
                { "uri": ao_uri },
                { "uri": emissive_uri }
            ],
            "textures": [
                { "sampler": 0, "source": 0 },
                { "source": 1 },
                { "source": 2 },
                { "source": 3 },
                { "source": 4 }
            ],
            "materials": [{
                "name": "HeroPropPbr",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.8, 0.7, 0.6, 1.0],
                    "baseColorTexture": { "index": 0 },
                    "metallicFactor": 0.25,
                    "roughnessFactor": 0.65,
                    "metallicRoughnessTexture": { "index": 2 }
                },
                "normalTexture": { "index": 1, "scale": 1.25 },
                "occlusionTexture": { "index": 3, "strength": 0.8 },
                "emissiveTexture": { "index": 4 },
                "emissiveFactor": [0.1, 0.2, 0.3],
                "alphaMode": "MASK",
                "alphaCutoff": 0.4,
                "doubleSided": true
            }],
            "meshes": [{
                "primitives": [{
                    "attributes": { "POSITION": 0, "TEXCOORD_0": 1 },
                    "material": 0
                }]
            }]
        });

        let glb = build_glb(&json.to_string(), &bin);
        let parsed = VolatileMesh::from_glb_bytes(&glb).unwrap();

        assert_eq!(parsed.textures.len(), 5);
        assert_eq!(parsed.textures[0].bytes, albedo_png);
        assert_eq!(parsed.textures[0].mime_type, "image/png");
        assert_eq!(parsed.textures[0].sampler.mag_filter, Some(9729));
        assert_eq!(parsed.textures[0].sampler.wrap_s, 33071);
        assert_eq!(parsed.textures[0].sampler.wrap_t, 33648);
        assert_eq!(parsed.textures[1].bytes, normal_jpg);
        assert_eq!(parsed.textures[1].mime_type, "image/jpeg");
        assert_eq!(parsed.textures[2].bytes, mr_png);
        assert_eq!(parsed.textures[3].bytes, ao_png);
        assert_eq!(parsed.textures[3].mime_type, "image/png");
        assert_eq!(parsed.textures[4].bytes, emissive_jpg);
        assert_eq!(parsed.textures[4].mime_type, "image/jpeg");

        // Primary texture_bytes compatibility field holds base color texture.
        assert_eq!(parsed.texture_bytes, albedo_png);

        assert_eq!(parsed.materials.len(), 1);
        let mat = &parsed.materials[0];
        assert_eq!(mat.name.as_deref(), Some("HeroPropPbr"));
        assert_eq!(mat.base_color_factor, [0.8, 0.7, 0.6, 1.0]);
        assert_eq!(
            mat.base_color_texture,
            Some(PbrTextureRef {
                texture_index: 0,
                tex_coord: 0
            })
        );
        assert_eq!(
            mat.normal_texture,
            Some(PbrTextureRef {
                texture_index: 1,
                tex_coord: 0
            })
        );
        assert_eq!(mat.normal_scale, 1.25);
        assert_eq!(
            mat.metallic_roughness_texture,
            Some(PbrTextureRef {
                texture_index: 2,
                tex_coord: 0
            })
        );
        assert_eq!(
            mat.occlusion_texture,
            Some(PbrTextureRef {
                texture_index: 3,
                tex_coord: 0
            })
        );
        assert_eq!(mat.occlusion_strength, 0.8);
        assert_eq!(
            mat.emissive_texture,
            Some(PbrTextureRef {
                texture_index: 4,
                tex_coord: 0
            })
        );
        assert_eq!(mat.emissive_factor, [0.1, 0.2, 0.3]);
        assert_eq!(mat.alpha_mode, AlphaMode::Mask);
        assert_eq!(mat.alpha_cutoff, 0.4);
        assert!(mat.double_sided);
        assert_eq!(parsed.submeshes[0].material_index, Some(0));
    }

    #[test]
    fn rejects_unsupported_required_extensions_fast_and_allows_optional_extensions_used() {
        // Draco GLB omits bufferView on POSITION; parser must still fail fast with
        // UnsupportedGltfExtension before touching accessors.
        let draco_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "extensionsUsed": ["KHR_draco_mesh_compression"],
            "extensionsRequired": ["KHR_draco_mesh_compression"],
            "accessors": [
                { "componentType": 5126, "count": 3, "type": "VEC3" }
            ],
            "meshes": [{
                "primitives": [{ "attributes": { "POSITION": 0 } }]
            }]
        });
        let draco_glb = build_glb(&draco_json.to_string(), &[]);
        let err = VolatileMesh::from_glb_bytes(&draco_glb).unwrap_err();
        match &err {
            AssetError::UnsupportedGltfExtension {
                extension,
                export_hint,
            } => {
                assert_eq!(extension, "KHR_draco_mesh_compression");
                assert!(export_hint.contains("Draco"));
            }
            other => panic!("expected UnsupportedGltfExtension, got {other:?}"),
        }
        let reason = crate::asset_loader::AssetFailureReason::from_asset_error(&err);
        assert!(!reason.is_retryable());
        assert!(reason.user_message().contains("KHR_draco_mesh_compression"));

        // Mesh quantization GLB
        let quant_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "extensionsUsed": ["KHR_mesh_quantization"],
            "extensionsRequired": ["KHR_mesh_quantization"],
            "meshes": []
        });
        let quant_glb = build_glb(&quant_json.to_string(), &[]);
        let err = VolatileMesh::from_glb_bytes(&quant_glb).unwrap_err();
        assert!(matches!(
            err,
            AssetError::UnsupportedGltfExtension { ref extension, .. }
                if extension == "KHR_mesh_quantization"
        ));
        let reason = crate::asset_loader::AssetFailureReason::from_asset_error(&err);
        assert!(!reason.is_retryable());
        assert!(reason.user_message().contains("KHR_mesh_quantization"));

        // Optional extensionsUsed without extensionsRequired should parse normally.
        let mut bin = Vec::new();
        let (pos_off, pos_len) = push_vec3(
            &mut bin,
            &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        );
        let optional_ext_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "extensionsUsed": ["KHR_materials_unlit"],
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" }
            ],
            "meshes": [{
                "primitives": [{ "attributes": { "POSITION": 0 } }]
            }]
        });
        let ok_glb = build_glb(&optional_ext_json.to_string(), &bin);
        let parsed = VolatileMesh::from_glb_bytes(&ok_glb).unwrap();
        assert_eq!(parsed.positions.len(), 3);
    }

    #[test]
    fn rejects_cyclic_node_hierarchy_and_out_of_bounds_indices() {
        let mut bin = Vec::new();
        let (pos_off, pos_len) = push_vec3(
            &mut bin,
            &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        );
        let idx_off = bin.len();
        bin.extend_from_slice(&[0u8, 1, 9]); // 9 is out of bounds for 3 vertices

        let oob_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 },
                { "buffer": 0, "byteOffset": idx_off, "byteLength": 3, "target": 34963 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5121, "count": 3, "type": "SCALAR" }
            ],
            "meshes": [{
                "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 1 }]
            }]
        });
        let oob_glb = build_glb(&oob_json.to_string(), &bin);
        assert!(matches!(
            VolatileMesh::from_glb_bytes(&oob_glb),
            Err(AssetError::InvalidFormat(_))
        ));

        let cycle_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [
                { "children": [1] },
                { "children": [0] }
            ],
            "buffers": [{ "byteLength": pos_len }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" }
            ],
            "meshes": [{
                "primitives": [{ "attributes": { "POSITION": 0 } }]
            }]
        });
        let cycle_glb = build_glb(&cycle_json.to_string(), &bin[..pos_len]);
        assert!(matches!(
            VolatileMesh::from_glb_bytes(&cycle_glb),
            Err(AssetError::InvalidFormat(_))
        ));
    }
}
