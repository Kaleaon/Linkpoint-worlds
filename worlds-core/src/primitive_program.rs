//! Primitive programs: kilobyte-scale signed-primitive assets (WORLD-FORMAT §12).
//!
//! A primitive program is a data-only list of signed analytic primitives
//! (8 shape parameters each: anisotropic scale, rounding, dilation, taper,
//! bulge, onion/hollowing) with a transform, a CSG sign, and a material
//! slot. It is the asset-layer companion to the forward-authored
//! `procedural` recipe DAG in [`crate::procedural`]: where that block
//! synthesizes terrain/architecture/materials from a seed, a primitive
//! program *is* one prop/building/avatar-shell asset, small enough to
//! gossip over iroh and to edit as CRDT parameter deltas.
//!
//! Determinism: SDF evaluation and meshing are pure functions of the
//! program (and grid resolution). The binary codec is canonical —
//! `encode(decode(encode(p))) == encode(p)` — so BLAKE3 content
//! addressing (Track B `assets/<blake3>.lpp`) is stable.
//!
//! Honesty bounds: the SDF is exact for the rounded-box core, but taper
//! and bulge are coordinate warps and onion is `abs(d) - t`, so the
//! result is an approximate signed field (sign is reliable; magnitude
//! is not a true Euclidean distance away from the surface). Meshing
//! only needs the sign and a gradient direction, both of which hold.
//! Programs are lossy for chaotic micro-detail by design; see §12.

use thiserror::Error;

use crate::procedural::ProceduralMesh;

/// Hard safety limits for untrusted primitive programs, in the spirit of
/// [`crate::procedural::ProceduralLimits`].
pub struct PrimitiveProgramLimits;

impl PrimitiveProgramLimits {
    /// Current binary format version.
    pub const CURRENT_VERSION: u8 = 1;
    /// Maximum primitives in one program.
    pub const MAX_PRIMITIVES: usize = 4_096;
    /// Maximum encoded size in bytes (header + chunk + 31 B/primitive).
    pub const MAX_ENCODED_BYTES: usize = 44 + Self::MAX_PRIMITIVES * 31;
    /// Highest valid material slot index (inclusive).
    pub const MAX_MATERIAL_SLOT: u8 = 63;
    /// Maximum meshing grid resolution (cells per axis).
    pub const MAX_GRID_RESOLUTION: u32 = 64;
    /// Minimum meshing grid resolution (cells per axis).
    pub const MIN_GRID_RESOLUTION: u32 = 4;
    /// Maximum vertices a single mesh call may emit by default.
    pub const DEFAULT_MAX_VERTICES: usize = 250_000;
    /// Largest allowed primitive half-extent scale component, in metres.
    pub const MAX_SCALE: f32 = 256.0;
    /// Smallest allowed primitive half-extent scale component, in metres.
    pub const MIN_SCALE: f32 = 0.001;
}

/// CSG sign of a primitive: positive adds volume, negative carves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimitiveSign {
    /// Unioned into the program volume.
    Positive,
    /// Subtracted from the program volume.
    Negative,
}

/// One signed analytic primitive (a tapered/bulged/onioned rounded box).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SignedPrimitive {
    /// Centre position in program-local metres.
    pub position: [f32; 3],
    /// Orientation quaternion `(x, y, z, w)`; normalized on use.
    pub rotation: [f32; 4],
    /// Anisotropic half-extents in metres (shape params 1–3).
    pub scale: [f32; 3],
    /// Corner rounding radius, `0..=min(scale)` (shape param 4).
    pub rounding: f32,
    /// Uniform outward offset of the surface, in metres (shape param 5).
    pub dilation: f32,
    /// Linear XY taper along local Z, `-1.5..=1.5` (shape param 6).
    pub taper: f32,
    /// Mid-height XY bulge along local Z, `-1.0..=3.0` (shape param 7).
    pub bulge: f32,
    /// Hollowing shell thickness; `0` is solid (shape param 8).
    pub onion: f32,
    /// CSG sign.
    pub sign: PrimitiveSign,
    /// Material slot index, `0..=63`.
    pub material_slot: u8,
}

impl SignedPrimitive {
    /// A solid positive rounded box at the origin with identity rotation.
    #[must_use]
    pub fn rounded_box(scale: [f32; 3], rounding: f32) -> Self {
        Self {
            position: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale,
            rounding,
            dilation: 0.0,
            taper: 0.0,
            bulge: 0.0,
            onion: 0.0,
            sign: PrimitiveSign::Positive,
            material_slot: 0,
        }
    }

    /// Approximate signed field of this primitive alone at `point`.
    /// Negative inside, positive outside (see module docs on exactness).
    #[must_use]
    pub fn sdf(&self, point: [f32; 3]) -> f32 {
        let rel = [
            point[0] - self.position[0],
            point[1] - self.position[1],
            point[2] - self.position[2],
        ];
        let mut local = quat_rotate_inverse(self.rotation, rel);
        // Taper/bulge warp: scale XY by a factor depending on local Z.
        let zn = (local[2] / self.scale[2]).clamp(-1.0, 1.0);
        let warp = (1.0 + 0.5 * self.taper * zn + self.bulge * (1.0 - zn * zn)).max(0.05);
        local[0] /= warp;
        local[1] /= warp;
        // Rounded-box SDF (exact for the unwarped core).
        let r = self
            .rounding
            .clamp(0.0, self.scale[0].min(self.scale[1]).min(self.scale[2]));
        let q = [
            local[0].abs() - (self.scale[0] - r),
            local[1].abs() - (self.scale[1] - r),
            local[2].abs() - (self.scale[2] - r),
        ];
        let outside = length([q[0].max(0.0), q[1].max(0.0), q[2].max(0.0)]);
        let inside = q[0].max(q[1]).max(q[2]).min(0.0);
        let mut d = outside + inside - r - self.dilation;
        if self.onion > 0.0 {
            d = d.abs() - self.onion;
        }
        d
    }

    /// Conservative bounding-sphere radius around `position`.
    #[must_use]
    pub fn bounding_radius(&self) -> f32 {
        let warp_max = 1.0 + 0.5 * self.taper.abs() + self.bulge.max(0.0);
        let xy = (self.scale[0].max(self.scale[1])) * warp_max;
        length([xy, xy, self.scale[2]]) + self.dilation + self.onion
    }

    fn validate(&self) -> Result<(), PrimitiveProgramError> {
        let finite = self.position.iter().all(|v| v.is_finite())
            && self.rotation.iter().all(|v| v.is_finite())
            && self.scale.iter().all(|v| v.is_finite())
            && [
                self.rounding,
                self.dilation,
                self.taper,
                self.bulge,
                self.onion,
            ]
            .iter()
            .all(|v| v.is_finite());
        if !finite {
            return Err(PrimitiveProgramError::NonFinite);
        }
        if self.scale.iter().any(|s| {
            !(PrimitiveProgramLimits::MIN_SCALE..=PrimitiveProgramLimits::MAX_SCALE).contains(s)
        }) {
            return Err(PrimitiveProgramError::ScaleOutOfRange);
        }
        let min_scale = self.scale[0].min(self.scale[1]).min(self.scale[2]);
        if !(0.0..=min_scale).contains(&self.rounding)
            || !(0.0..=64.0).contains(&self.dilation)
            || !(0.0..=64.0).contains(&self.onion)
            || !(-1.5..=1.5).contains(&self.taper)
            || !(-1.0..=3.0).contains(&self.bulge)
        {
            return Err(PrimitiveProgramError::ParamOutOfRange);
        }
        let quat_norm = length4(self.rotation);
        if !(0.5..=1.5).contains(&quat_norm) {
            return Err(PrimitiveProgramError::BadRotation);
        }
        if self.material_slot > PrimitiveProgramLimits::MAX_MATERIAL_SLOT {
            return Err(PrimitiveProgramError::MaterialSlotOutOfRange);
        }
        if self.position.iter().any(|v| v.abs() > 1_000_000.0) {
            return Err(PrimitiveProgramError::ParamOutOfRange);
        }
        Ok(())
    }
}

/// Errors from validating, decoding, or meshing a primitive program.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PrimitiveProgramError {
    /// Program has no primitives.
    #[error("primitive program is empty")]
    Empty,
    /// Program exceeds the primitive-count budget.
    #[error("primitive count {0} exceeds budget")]
    TooManyPrimitives(usize),
    /// A parameter is NaN or infinite.
    #[error("primitive parameter is not finite")]
    NonFinite,
    /// A scale component is outside the allowed range.
    #[error("primitive scale out of range")]
    ScaleOutOfRange,
    /// A shape parameter is outside its allowed range.
    #[error("primitive shape parameter out of range")]
    ParamOutOfRange,
    /// Rotation quaternion norm is not near 1.
    #[error("primitive rotation quaternion is degenerate")]
    BadRotation,
    /// Material slot exceeds the budget.
    #[error("primitive material slot out of range")]
    MaterialSlotOutOfRange,
    /// Encoded bytes do not start with the program magic.
    #[error("bad primitive program magic")]
    BadMagic,
    /// Encoded version is not supported by this reader.
    #[error("unsupported primitive program version {0}")]
    UnsupportedVersion(u8),
    /// Encoded bytes end before the declared layout is complete.
    #[error("truncated primitive program")]
    Truncated,
    /// Encoded bytes are longer than the declared layout / budget.
    #[error("primitive program has trailing or oversized data")]
    Oversized,
    /// Header/chunk fields are inconsistent or reserved bits are set.
    #[error("corrupt primitive program header")]
    CorruptHeader,
    /// Meshing was requested for a program with no positive volume.
    #[error("primitive program has no positive primitive to mesh")]
    NoPositivePrimitive,
    /// Meshing resolution is outside the allowed range.
    #[error("mesh grid resolution out of range")]
    BadResolution,
    /// Meshing would exceed the vertex budget.
    #[error("mesh exceeds vertex budget")]
    VertexBudgetExceeded,
}

/// A validated list of signed primitives forming one asset.
#[derive(Debug, Clone, PartialEq)]
pub struct PrimitiveProgram {
    primitives: Vec<SignedPrimitive>,
    /// Quantization frame preserved from decode, so re-encoding a
    /// decoded program is byte-identical (canonical form). Authored
    /// programs derive the frame from their primitives instead.
    frame: Option<([f32; 3], [f32; 3])>,
}

impl PrimitiveProgram {
    /// Builds a program, enforcing all validator budgets.
    pub fn new(primitives: Vec<SignedPrimitive>) -> Result<Self, PrimitiveProgramError> {
        let program = Self {
            primitives,
            frame: None,
        };
        program.validate()?;
        Ok(program)
    }

    /// The primitives, in authored order.
    #[must_use]
    pub fn primitives(&self) -> &[SignedPrimitive] {
        &self.primitives
    }

    /// Enforces count and per-primitive budgets.
    pub fn validate(&self) -> Result<(), PrimitiveProgramError> {
        if self.primitives.is_empty() {
            return Err(PrimitiveProgramError::Empty);
        }
        if self.primitives.len() > PrimitiveProgramLimits::MAX_PRIMITIVES {
            return Err(PrimitiveProgramError::TooManyPrimitives(
                self.primitives.len(),
            ));
        }
        for prim in &self.primitives {
            prim.validate()?;
        }
        Ok(())
    }

    /// Program signed field: plain-min union of positive primitives,
    /// then carving by every negative primitive (`max(d, -d_neg)`).
    /// Plain min (not smooth-min) keeps the field deterministic and
    /// the CSG semantics exact at the sign level.
    #[must_use]
    pub fn sdf(&self, point: [f32; 3]) -> f32 {
        let mut d = f32::INFINITY;
        for prim in &self.primitives {
            if prim.sign == PrimitiveSign::Positive {
                d = d.min(prim.sdf(point));
            }
        }
        for prim in &self.primitives {
            if prim.sign == PrimitiveSign::Negative {
                d = d.max(-prim.sdf(point));
            }
        }
        d
    }

    /// Axis-aligned bounds of the positive volume (conservative:
    /// bounding spheres, so the meshing grid always contains the asset).
    #[must_use]
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        let mut any = false;
        for prim in &self.primitives {
            if prim.sign != PrimitiveSign::Positive {
                continue;
            }
            any = true;
            let r = prim.bounding_radius();
            for axis in 0..3 {
                min[axis] = min[axis].min(prim.position[axis] - r);
                max[axis] = max[axis].max(prim.position[axis] + r);
            }
        }
        any.then_some((min, max))
    }

    /// Encodes to the canonical SoA binary layout (WORLD-FORMAT §12.2):
    /// 36 B header + 8 B GEO chunk header + 31 B/primitive, fields
    /// grouped by type so an outer entropy coder (zstd/LZMA2/rANS)
    /// sees correlated byte streams. Positions are wrapping-delta
    /// coded within each axis array.
    pub fn encode(&self) -> Result<Vec<u8>, PrimitiveProgramError> {
        self.validate()?;
        let (bbox_min, bbox_max) = self.encode_frame();
        let extent = [
            (bbox_max[0] - bbox_min[0]).max(1e-6),
            (bbox_max[1] - bbox_min[1]).max(1e-6),
            (bbox_max[2] - bbox_min[2]).max(1e-6),
        ];
        let max_extent = extent[0].max(extent[1]).max(extent[2]);
        let n = self.primitives.len();
        let mut out = Vec::with_capacity(44 + n * 31);
        out.extend_from_slice(b"LPPG");
        out.push(PrimitiveProgramLimits::CURRENT_VERSION);
        out.push(0); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // reserved
        out.extend_from_slice(&(n as u32).to_le_bytes());
        for axis in 0..3 {
            out.extend_from_slice(&bbox_min[axis].to_le_bytes());
        }
        for axis in 0..3 {
            out.extend_from_slice(&extent[axis].to_le_bytes());
        }
        out.extend_from_slice(b"GEO1");
        out.extend_from_slice(&((n * 31) as u32).to_le_bytes());

        // SoA arrays, grouped by field.
        for axis in 0..3 {
            let mut prev: u16 = 0;
            for prim in &self.primitives {
                let q = quantize_u16((prim.position[axis] - bbox_min[axis]) / extent[axis]);
                out.extend_from_slice(&q.wrapping_sub(prev).to_le_bytes());
                prev = q;
            }
        }
        for component in 0..4 {
            for prim in &self.primitives {
                let quat = normalize4(prim.rotation);
                out.extend_from_slice(&quantize_i16(quat[component], 1.0).to_le_bytes());
            }
        }
        for axis in 0..3 {
            for prim in &self.primitives {
                out.extend_from_slice(&quantize_u16(prim.scale[axis] / max_extent).to_le_bytes());
            }
        }
        for prim in &self.primitives {
            out.extend_from_slice(&quantize_u16(prim.rounding / max_extent).to_le_bytes());
        }
        for prim in &self.primitives {
            out.extend_from_slice(&quantize_u16(prim.dilation / max_extent).to_le_bytes());
        }
        for prim in &self.primitives {
            out.extend_from_slice(&quantize_i16(prim.taper, 2.0).to_le_bytes());
        }
        for prim in &self.primitives {
            out.extend_from_slice(&quantize_i16(prim.bulge, 4.0).to_le_bytes());
        }
        for prim in &self.primitives {
            out.extend_from_slice(&quantize_u16(prim.onion / max_extent).to_le_bytes());
        }
        for prim in &self.primitives {
            let sign_bit = match prim.sign {
                PrimitiveSign::Positive => 0,
                PrimitiveSign::Negative => 0x80,
            };
            out.push(sign_bit | prim.material_slot);
        }
        Ok(out)
    }

    /// Decodes untrusted bytes, enforcing every budget before any
    /// allocation proportional to the declared primitive count.
    pub fn decode(bytes: &[u8]) -> Result<Self, PrimitiveProgramError> {
        if bytes.len() > PrimitiveProgramLimits::MAX_ENCODED_BYTES {
            return Err(PrimitiveProgramError::Oversized);
        }
        if bytes.len() < 44 {
            return Err(PrimitiveProgramError::Truncated);
        }
        if &bytes[0..4] != b"LPPG" {
            return Err(PrimitiveProgramError::BadMagic);
        }
        if bytes[4] != PrimitiveProgramLimits::CURRENT_VERSION {
            return Err(PrimitiveProgramError::UnsupportedVersion(bytes[4]));
        }
        if bytes[5] != 0 || bytes[6] != 0 || bytes[7] != 0 {
            return Err(PrimitiveProgramError::CorruptHeader);
        }
        let n = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        if n == 0 {
            return Err(PrimitiveProgramError::Empty);
        }
        if n > PrimitiveProgramLimits::MAX_PRIMITIVES {
            return Err(PrimitiveProgramError::TooManyPrimitives(n));
        }
        let read_f32 = |offset: usize| -> f32 {
            f32::from_le_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ])
        };
        let bbox_min = [read_f32(12), read_f32(16), read_f32(20)];
        let extent = [read_f32(24), read_f32(28), read_f32(32)];
        if bbox_min.iter().any(|v| !v.is_finite())
            || extent
                .iter()
                .any(|v| !v.is_finite() || *v <= 0.0 || *v > 4_000_000.0)
        {
            return Err(PrimitiveProgramError::CorruptHeader);
        }
        if &bytes[36..40] != b"GEO1" {
            return Err(PrimitiveProgramError::CorruptHeader);
        }
        let chunk_len = u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]) as usize;
        if chunk_len != n * 31 {
            return Err(PrimitiveProgramError::CorruptHeader);
        }
        if bytes.len() < 44 + chunk_len {
            return Err(PrimitiveProgramError::Truncated);
        }
        if bytes.len() > 44 + chunk_len {
            return Err(PrimitiveProgramError::Oversized);
        }
        let max_extent = extent[0].max(extent[1]).max(extent[2]);
        let body = &bytes[44..];
        let mut cursor = Reader { body, offset: 0 };

        let mut positions = vec![[0.0f32; 3]; n];
        for axis in 0..3 {
            let mut acc: u16 = 0;
            for slot in positions.iter_mut() {
                acc = acc.wrapping_add(cursor.u16()?);
                slot[axis] = bbox_min[axis] + dequantize_u16(acc) * extent[axis];
            }
        }
        let mut rotations = vec![[0.0f32; 4]; n];
        for component in 0..4 {
            for slot in rotations.iter_mut() {
                slot[component] = dequantize_i16(cursor.i16()?, 1.0);
            }
        }
        let mut scales = vec![[0.0f32; 3]; n];
        for axis in 0..3 {
            for slot in scales.iter_mut() {
                slot[axis] = dequantize_u16(cursor.u16()?) * max_extent;
            }
        }
        let read_lengths = |cursor: &mut Reader<'_>| -> Result<Vec<f32>, PrimitiveProgramError> {
            let mut values = Vec::with_capacity(n);
            for _ in 0..n {
                values.push(dequantize_u16(cursor.u16()?) * max_extent);
            }
            Ok(values)
        };
        let roundings = read_lengths(&mut cursor)?;
        let dilations = read_lengths(&mut cursor)?;
        let mut tapers = Vec::with_capacity(n);
        for _ in 0..n {
            tapers.push(dequantize_i16(cursor.i16()?, 2.0));
        }
        let mut bulges = Vec::with_capacity(n);
        for _ in 0..n {
            bulges.push(dequantize_i16(cursor.i16()?, 4.0));
        }
        let onions = read_lengths(&mut cursor)?;

        let mut primitives = Vec::with_capacity(n);
        for i in 0..n {
            let packed = cursor.u8()?;
            primitives.push(SignedPrimitive {
                position: positions[i],
                rotation: normalize4(rotations[i]),
                // Quantization can round a tiny scale to 0; clamp back
                // into the valid range instead of rejecting the asset.
                scale: [
                    scales[i][0].max(PrimitiveProgramLimits::MIN_SCALE),
                    scales[i][1].max(PrimitiveProgramLimits::MIN_SCALE),
                    scales[i][2].max(PrimitiveProgramLimits::MIN_SCALE),
                ],
                rounding: roundings[i],
                dilation: dilations[i],
                taper: tapers[i],
                bulge: bulges[i],
                onion: onions[i],
                sign: if packed & 0x80 != 0 {
                    PrimitiveSign::Negative
                } else {
                    PrimitiveSign::Positive
                },
                material_slot: packed & 0x7f,
            });
        }
        // Rounding is relative to the (quantized) scale; clamp the
        // same way the SDF does so decode never rejects its own encode.
        for prim in &mut primitives {
            let min_scale = prim.scale[0].min(prim.scale[1]).min(prim.scale[2]);
            prim.rounding = prim.rounding.min(min_scale);
        }
        let mut program = Self::new(primitives)?;
        program.frame = Some((
            bbox_min,
            [
                bbox_min[0] + extent[0],
                bbox_min[1] + extent[1],
                bbox_min[2] + extent[2],
            ],
        ));
        Ok(program)
    }

    /// Meshes the program by marching tetrahedra over the SDF on a
    /// capped grid. Deterministic: identical program + resolution
    /// yields an identical mesh. `material_slot` is set only when all
    /// positive primitives share one slot (per-vertex material
    /// assignment is a later slice); UVs are a planar XY projection.
    pub fn mesh(
        &self,
        resolution: u32,
        max_vertices: usize,
    ) -> Result<ProceduralMesh, PrimitiveProgramError> {
        self.validate()?;
        if !(PrimitiveProgramLimits::MIN_GRID_RESOLUTION
            ..=PrimitiveProgramLimits::MAX_GRID_RESOLUTION)
            .contains(&resolution)
        {
            return Err(PrimitiveProgramError::BadResolution);
        }
        let (min, max) = self
            .bounds()
            .ok_or(PrimitiveProgramError::NoPositivePrimitive)?;
        let res = resolution as usize;
        let step = [
            (max[0] - min[0]) / resolution as f32,
            (max[1] - min[1]) / resolution as f32,
            (max[2] - min[2]) / resolution as f32,
        ];
        // Sample the field on the node grid once.
        let nodes = res + 1;
        let mut field = vec![0.0f32; nodes * nodes * nodes];
        for z in 0..nodes {
            for y in 0..nodes {
                for x in 0..nodes {
                    let point = [
                        min[0] + step[0] * x as f32,
                        min[1] + step[1] * y as f32,
                        min[2] + step[2] * z as f32,
                    ];
                    field[(z * nodes + y) * nodes + x] = self.sdf(point);
                }
            }
        }
        let node_point = |x: usize, y: usize, z: usize| -> [f32; 3] {
            [
                min[0] + step[0] * x as f32,
                min[1] + step[1] * y as f32,
                min[2] + step[2] * z as f32,
            ]
        };
        let mut mesh = ProceduralMesh {
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            indices: Vec::new(),
            material_slot: self.shared_material_slot(),
            instance_count: 1,
        };
        // Six tetrahedra per cube around the (0,0,0)-(1,1,1) diagonal.
        const TETS: [[usize; 4]; 6] = [
            [0, 1, 3, 7],
            [0, 1, 5, 7],
            [0, 2, 3, 7],
            [0, 2, 6, 7],
            [0, 4, 5, 7],
            [0, 4, 6, 7],
        ];
        for z in 0..res {
            for y in 0..res {
                for x in 0..res {
                    let mut corners = [[0.0f32; 3]; 8];
                    let mut values = [0.0f32; 8];
                    for (i, corner) in corners.iter_mut().enumerate() {
                        let dx = i & 1;
                        let dy = (i >> 1) & 1;
                        let dz = (i >> 2) & 1;
                        *corner = node_point(x + dx, y + dy, z + dz);
                        values[i] = field[((z + dz) * nodes + (y + dy)) * nodes + (x + dx)];
                    }
                    for tet in TETS {
                        self.polygonize_tet(
                            &tet.map(|i| corners[i]),
                            &tet.map(|i| values[i]),
                            &min,
                            &max,
                            max_vertices,
                            &mut mesh,
                        )?;
                    }
                }
            }
        }
        Ok(mesh)
    }

    fn shared_material_slot(&self) -> Option<String> {
        let mut slot: Option<u8> = None;
        for prim in &self.primitives {
            if prim.sign != PrimitiveSign::Positive {
                continue;
            }
            match slot {
                None => slot = Some(prim.material_slot),
                Some(existing) if existing != prim.material_slot => return None,
                _ => {}
            }
        }
        slot.map(|s| format!("slot_{s}"))
    }

    fn encode_frame(&self) -> ([f32; 3], [f32; 3]) {
        if let Some(frame) = self.frame {
            return frame;
        }
        // Frame covers every primitive centre (negative ones too, so
        // their positions quantize inside the frame).
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for prim in &self.primitives {
            let r = prim.bounding_radius();
            for axis in 0..3 {
                min[axis] = min[axis].min(prim.position[axis] - r);
                max[axis] = max[axis].max(prim.position[axis] + r);
            }
        }
        (min, max)
    }

    #[allow(clippy::too_many_arguments)]
    fn polygonize_tet(
        &self,
        points: &[[f32; 3]; 4],
        values: &[f32; 4],
        bounds_min: &[f32; 3],
        bounds_max: &[f32; 3],
        max_vertices: usize,
        mesh: &mut ProceduralMesh,
    ) -> Result<(), PrimitiveProgramError> {
        let inside: Vec<usize> = (0..4).filter(|&i| values[i] < 0.0).collect();
        let outside: Vec<usize> = (0..4).filter(|&i| values[i] >= 0.0).collect();
        let edge_point = |a: usize, b: usize| -> [f32; 3] {
            let t = values[a] / (values[a] - values[b]);
            [
                points[a][0] + (points[b][0] - points[a][0]) * t,
                points[a][1] + (points[b][1] - points[a][1]) * t,
                points[a][2] + (points[b][2] - points[a][2]) * t,
            ]
        };
        let triangles: Vec<[[f32; 3]; 3]> = match inside.len() {
            1 => {
                let a = inside[0];
                vec![[
                    edge_point(a, outside[0]),
                    edge_point(a, outside[1]),
                    edge_point(a, outside[2]),
                ]]
            }
            3 => {
                let a = outside[0];
                vec![[
                    edge_point(a, inside[0]),
                    edge_point(a, inside[1]),
                    edge_point(a, inside[2]),
                ]]
            }
            2 => {
                let p = edge_point(inside[0], outside[0]);
                let q = edge_point(inside[0], outside[1]);
                let r = edge_point(inside[1], outside[1]);
                let s = edge_point(inside[1], outside[0]);
                vec![[p, q, r], [p, r, s]]
            }
            _ => Vec::new(),
        };
        for mut tri in triangles {
            // Orient outward against the field gradient at the centroid,
            // so winding never depends on tetrahedron case tables.
            let centroid = [
                (tri[0][0] + tri[1][0] + tri[2][0]) / 3.0,
                (tri[0][1] + tri[1][1] + tri[2][1]) / 3.0,
                (tri[0][2] + tri[1][2] + tri[2][2]) / 3.0,
            ];
            let gradient = self.gradient(centroid);
            let normal = face_normal(&tri);
            if dot(normal, gradient) < 0.0 {
                tri.swap(1, 2);
            }
            if mesh.positions.len() + 3 > max_vertices {
                return Err(PrimitiveProgramError::VertexBudgetExceeded);
            }
            for vertex in tri {
                let base = mesh.positions.len() as u32;
                mesh.positions.push(vertex);
                mesh.normals.push(normalize3(self.gradient(vertex)));
                mesh.uvs.push([
                    (vertex[0] - bounds_min[0]) / (bounds_max[0] - bounds_min[0]).max(1e-6),
                    (vertex[1] - bounds_min[1]) / (bounds_max[1] - bounds_min[1]).max(1e-6),
                ]);
                mesh.indices.push(base);
            }
        }
        Ok(())
    }

    fn gradient(&self, point: [f32; 3]) -> [f32; 3] {
        let eps = 1e-3;
        let mut grad = [0.0f32; 3];
        for axis in 0..3 {
            let mut plus = point;
            let mut minus = point;
            plus[axis] += eps;
            minus[axis] -= eps;
            grad[axis] = self.sdf(plus) - self.sdf(minus);
        }
        grad
    }
}

struct Reader<'a> {
    body: &'a [u8],
    offset: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> Result<u8, PrimitiveProgramError> {
        let value = *self
            .body
            .get(self.offset)
            .ok_or(PrimitiveProgramError::Truncated)?;
        self.offset += 1;
        Ok(value)
    }

    fn u16(&mut self) -> Result<u16, PrimitiveProgramError> {
        let lo = self.u8()?;
        let hi = self.u8()?;
        Ok(u16::from_le_bytes([lo, hi]))
    }

    fn i16(&mut self) -> Result<i16, PrimitiveProgramError> {
        Ok(self.u16()? as i16)
    }
}

fn quantize_u16(unit: f32) -> u16 {
    (unit.clamp(0.0, 1.0) * 65_535.0).round() as u16
}

fn dequantize_u16(value: u16) -> f32 {
    value as f32 / 65_535.0
}

fn quantize_i16(value: f32, range: f32) -> i16 {
    ((value / range).clamp(-1.0, 1.0) * 32_767.0).round() as i16
}

fn dequantize_i16(value: i16, range: f32) -> f32 {
    value as f32 / 32_767.0 * range
}

fn length(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn length4(v: [f32; 4]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2] + v[3] * v[3]).sqrt()
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = length(v);
    if len <= 1e-9 {
        [0.0, 0.0, 1.0]
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

fn normalize4(v: [f32; 4]) -> [f32; 4] {
    let len = length4(v);
    if len <= 1e-9 {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        [v[0] / len, v[1] / len, v[2] / len, v[3] / len]
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn face_normal(tri: &[[f32; 3]; 3]) -> [f32; 3] {
    let u = [
        tri[1][0] - tri[0][0],
        tri[1][1] - tri[0][1],
        tri[1][2] - tri[0][2],
    ];
    let v = [
        tri[2][0] - tri[0][0],
        tri[2][1] - tri[0][1],
        tri[2][2] - tri[0][2],
    ];
    [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ]
}

/// Rotates `v` by the inverse of quaternion `(x, y, z, w)`.
fn quat_rotate_inverse(quat: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let q = normalize4(quat);
    let inverse = [-q[0], -q[1], -q[2], q[3]];
    // v' = v + 2 * cross(q.xyz, cross(q.xyz, v) + q.w * v)
    let u = [inverse[0], inverse[1], inverse[2]];
    let cross_uv = cross(u, v);
    let inner = [
        cross_uv[0] + inverse[3] * v[0],
        cross_uv[1] + inverse[3] * v[1],
        cross_uv[2] + inverse[3] * v[2],
    ];
    let outer = cross(u, inner);
    [
        v[0] + 2.0 * outer[0],
        v[1] + 2.0 * outer[1],
        v[2] + 2.0 * outer[2],
    ]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_program(count: usize) -> PrimitiveProgram {
        let mut primitives = Vec::with_capacity(count);
        for i in 0..count {
            let t = i as f32;
            let mut prim = SignedPrimitive::rounded_box(
                [0.4 + (t % 5.0) * 0.1, 0.3 + (t % 3.0) * 0.1, 0.5],
                0.1,
            );
            prim.position = [(t % 8.0) - 3.5, ((t / 8.0) % 8.0) - 3.5, (t % 4.0) * 0.25];
            prim.taper = ((t % 7.0) - 3.0) * 0.1;
            prim.bulge = (t % 5.0) * 0.1;
            prim.material_slot = (i % 4) as u8;
            if i % 9 == 8 {
                prim.sign = PrimitiveSign::Negative;
            }
            primitives.push(prim);
        }
        PrimitiveProgram::new(primitives).expect("sample program is valid")
    }

    #[test]
    fn codec_round_trip_is_canonical() {
        let program = sample_program(37);
        let encoded = program.encode().expect("encode");
        let decoded = PrimitiveProgram::decode(&encoded).expect("decode");
        assert_eq!(decoded.primitives().len(), 37);
        // Canonical: re-encoding the decoded program is byte-identical.
        assert_eq!(decoded.encode().expect("re-encode"), encoded);
        // Quantized parameters stay close to the authored ones.
        for (authored, round_tripped) in program.primitives().iter().zip(decoded.primitives()) {
            for axis in 0..3 {
                assert!((authored.position[axis] - round_tripped.position[axis]).abs() < 0.01);
                assert!((authored.scale[axis] - round_tripped.scale[axis]).abs() < 0.01);
            }
            assert_eq!(authored.sign, round_tripped.sign);
            assert_eq!(authored.material_slot, round_tripped.material_slot);
        }
    }

    #[test]
    fn measured_encoded_sizes() {
        // Measured layout: 44 B fixed + 31 B/primitive, before any
        // outer entropy coding. These exact numbers are the evidence
        // for the §12 byte budget.
        assert_eq!(sample_program(64).encode().expect("64").len(), 2_028);
        assert_eq!(sample_program(256).encode().expect("256").len(), 7_980);
        assert_eq!(sample_program(1).encode().expect("1").len(), 75);
    }

    #[test]
    fn negative_primitive_carves() {
        let solid = PrimitiveProgram::new(vec![SignedPrimitive::rounded_box([1.0, 1.0, 1.0], 0.2)])
            .expect("solid");
        assert!(solid.sdf([0.0, 0.0, 0.0]) < 0.0);

        let mut carver = SignedPrimitive::rounded_box([0.5, 0.5, 0.5], 0.1);
        carver.sign = PrimitiveSign::Negative;
        let carved = PrimitiveProgram::new(vec![
            SignedPrimitive::rounded_box([1.0, 1.0, 1.0], 0.2),
            carver,
        ])
        .expect("carved");
        // Centre is carved out; a corner region remains solid.
        assert!(carved.sdf([0.0, 0.0, 0.0]) > 0.0);
        assert!(carved.sdf([0.85, 0.85, 0.85]) < 0.0);
        assert!(carved.sdf([3.0, 0.0, 0.0]) > 0.0);
    }

    #[test]
    fn onion_makes_a_shell() {
        let mut prim = SignedPrimitive::rounded_box([1.0, 1.0, 1.0], 0.2);
        prim.onion = 0.1;
        let shell = PrimitiveProgram::new(vec![prim]).expect("shell");
        assert!(shell.sdf([0.0, 0.0, 0.0]) > 0.0, "hollow centre");
        assert!(shell.sdf([0.95, 0.0, 0.0]) < 0.0, "shell wall");
    }

    #[test]
    fn mesh_is_non_empty_deterministic_and_budgeted() {
        let program = sample_program(12);
        let mesh = program
            .mesh(24, PrimitiveProgramLimits::DEFAULT_MAX_VERTICES)
            .expect("mesh");
        assert!(!mesh.positions.is_empty());
        assert_eq!(mesh.positions.len(), mesh.normals.len());
        assert_eq!(mesh.positions.len(), mesh.uvs.len());
        assert_eq!(mesh.indices.len(), mesh.positions.len());
        assert!(mesh.positions.len() <= PrimitiveProgramLimits::DEFAULT_MAX_VERTICES);
        let again = program
            .mesh(24, PrimitiveProgramLimits::DEFAULT_MAX_VERTICES)
            .expect("mesh again");
        assert_eq!(mesh.positions, again.positions);
        assert_eq!(mesh.indices, again.indices);
        // A tiny vertex budget is refused, not silently exceeded.
        assert_eq!(
            program.mesh(24, 12),
            Err(PrimitiveProgramError::VertexBudgetExceeded)
        );
        assert_eq!(
            program.mesh(2, 1_000),
            Err(PrimitiveProgramError::BadResolution)
        );
    }

    #[test]
    fn mesh_of_single_box_is_closed_enough() {
        let program =
            PrimitiveProgram::new(vec![SignedPrimitive::rounded_box([1.0, 0.6, 0.8], 0.25)])
                .expect("box");
        let mesh = program.mesh(32, 100_000).expect("mesh");
        assert!(mesh.triangle_count() > 100);
        assert_eq!(mesh.material_slot.as_deref(), Some("slot_0"));
        // Vertices sit near the SDF zero level set.
        for vertex in &mesh.positions {
            assert!(program.sdf(*vertex).abs() < 0.15);
        }
    }

    #[test]
    fn invalid_programs_are_rejected() {
        assert_eq!(
            PrimitiveProgram::new(vec![]),
            Err(PrimitiveProgramError::Empty)
        );
        let mut nan = SignedPrimitive::rounded_box([1.0, 1.0, 1.0], 0.1);
        nan.taper = f32::NAN;
        assert_eq!(
            PrimitiveProgram::new(vec![nan]),
            Err(PrimitiveProgramError::NonFinite)
        );
        let mut huge = SignedPrimitive::rounded_box([1_000.0, 1.0, 1.0], 0.1);
        huge.rounding = 0.1;
        assert_eq!(
            PrimitiveProgram::new(vec![huge]),
            Err(PrimitiveProgramError::ScaleOutOfRange)
        );
        let mut slot = SignedPrimitive::rounded_box([1.0, 1.0, 1.0], 0.1);
        slot.material_slot = 200;
        assert_eq!(
            PrimitiveProgram::new(vec![slot]),
            Err(PrimitiveProgramError::MaterialSlotOutOfRange)
        );
        let many = vec![
            SignedPrimitive::rounded_box([0.1, 0.1, 0.1], 0.01);
            PrimitiveProgramLimits::MAX_PRIMITIVES + 1
        ];
        assert!(matches!(
            PrimitiveProgram::new(many),
            Err(PrimitiveProgramError::TooManyPrimitives(_))
        ));
    }

    #[test]
    fn corrupt_bytes_are_rejected_without_panic() {
        let encoded = sample_program(8).encode().expect("encode");
        assert_eq!(
            PrimitiveProgram::decode(&encoded[..20]),
            Err(PrimitiveProgramError::Truncated)
        );
        assert_eq!(
            PrimitiveProgram::decode(&encoded[..encoded.len() - 1]),
            Err(PrimitiveProgramError::Truncated)
        );
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert_eq!(
            PrimitiveProgram::decode(&bad_magic),
            Err(PrimitiveProgramError::BadMagic)
        );
        let mut bad_version = encoded.clone();
        bad_version[4] = 99;
        assert_eq!(
            PrimitiveProgram::decode(&bad_version),
            Err(PrimitiveProgramError::UnsupportedVersion(99))
        );
        let mut trailing = encoded.clone();
        trailing.push(0);
        assert_eq!(
            PrimitiveProgram::decode(&trailing),
            Err(PrimitiveProgramError::Oversized)
        );
        // Every single-byte corruption of the header must error or
        // decode to a still-valid program — never panic.
        for i in 0..44 {
            let mut mutated = encoded.clone();
            mutated[i] ^= 0xff;
            let _ = PrimitiveProgram::decode(&mutated);
        }
    }
}
