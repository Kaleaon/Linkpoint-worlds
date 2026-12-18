//! Inverse compiler v0: triangle mesh in, primitive program out (§12.6).
//!
//! Deterministic greedy residual fitting in the spirit of ResFit /
//! DualPrim, without ML: the mesh is sampled into a bounded occupancy
//! grid (ray-parity point-in-mesh at cell centres), then signed
//! primitives are added one at a time — each step picks, from
//! candidates derived from the residual (uncovered target) and
//! false-positive connected components and their recursive half-splits,
//! the positive union or negative carve that most improves occupancy
//! IoU on the grid, followed by coordinate-descent refinement of its
//! position/scale/rounding. Same input + options => identical encoded
//! bytes (no hash-map iteration, deterministic candidate order and
//! tie-breaking).
//!
//! Honesty bounds: v0 fits occupancy of axis-aligned rounded boxes
//! (rotation is identity; taper/bulge/onion are emitted as 0). It does
//! not recover materials, UVs, rigs, skinning, clothing, or animation,
//! and detail below the grid cell size is lost. Every compile returns
//! a [`CompileReport`] naming those losses explicitly — the
//! lossless-or-explicit rule, as with `.oar` import. glTF input is out
//! of scope for v0; OBJ (`v`/`f` lines) is the text front-end.

use thiserror::Error;

use crate::primitive_program::{
    PrimitiveProgram, PrimitiveProgramError, PrimitiveProgramLimits, PrimitiveSign, SignedPrimitive,
};
use crate::procedural::ProceduralMesh;

/// Hard caps for the inverse compiler, mirroring the §12.3 posture:
/// untrusted meshes must not exhaust CPU or memory at import time.
pub struct InverseCompilerLimits;

impl InverseCompilerLimits {
    /// Maximum grid cells per axis (samples are cell centres).
    pub const MAX_GRID_RESOLUTION: u32 = 64;
    /// Minimum grid cells per axis.
    pub const MIN_GRID_RESOLUTION: u32 = 8;
    /// Maximum primitives one compile may emit.
    pub const MAX_PRIMITIVES: usize = 512;
    /// Maximum input vertices.
    pub const MAX_VERTICES: usize = 2_000_000;
    /// Maximum input triangles.
    pub const MAX_TRIANGLES: usize = 4_000_000;
}

/// A plain indexed triangle mesh: the compiler's input.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InputMesh {
    /// Vertex positions in metres.
    pub positions: Vec<[f32; 3]>,
    /// Triangle corner indices, three per triangle.
    pub indices: Vec<u32>,
}

impl InputMesh {
    /// Raw byte estimate as stored buffers: 12 B/vertex + 4 B/index.
    /// Excludes normals/UVs/textures, so it understates a real glTF.
    #[must_use]
    pub fn raw_bytes_estimate(&self) -> usize {
        self.positions.len() * 12 + self.indices.len() * 4
    }

    fn validate(&self) -> Result<(), InverseCompileError> {
        if self.positions.is_empty() || self.indices.is_empty() {
            return Err(InverseCompileError::EmptyMesh);
        }
        if self.positions.len() > InverseCompilerLimits::MAX_VERTICES
            || self.indices.len() / 3 > InverseCompilerLimits::MAX_TRIANGLES
        {
            return Err(InverseCompileError::MeshTooLarge);
        }
        if !self.indices.len().is_multiple_of(3) {
            return Err(InverseCompileError::BadIndexCount);
        }
        if self
            .positions
            .iter()
            .any(|p| p.iter().any(|v| !v.is_finite()))
        {
            return Err(InverseCompileError::NonFiniteVertex);
        }
        let n = self.positions.len() as u32;
        if self.indices.iter().any(|&i| i >= n) {
            return Err(InverseCompileError::IndexOutOfBounds);
        }
        Ok(())
    }
}

impl From<&ProceduralMesh> for InputMesh {
    fn from(mesh: &ProceduralMesh) -> Self {
        Self {
            positions: mesh.positions.clone(),
            indices: mesh.indices.clone(),
        }
    }
}

/// Compiler knobs. Defaults: 64 primitives, 32-cell grid, stop at
/// IoU 0.98, material slot 0, negative carving allowed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InverseCompileOptions {
    /// Stop after this many primitives (`1..=512`).
    pub max_primitives: usize,
    /// Grid cells along the longest axis (`8..=64`).
    pub grid_resolution: u32,
    /// Stop early once grid IoU reaches this (`0.0..=1.0`).
    pub target_iou: f32,
    /// Material slot stamped on every emitted primitive (`0..=63`).
    pub material_slot: u8,
    /// Allow negative carving primitives (DualPrim-style).
    pub allow_negative: bool,
}

impl Default for InverseCompileOptions {
    fn default() -> Self {
        Self {
            max_primitives: 64,
            grid_resolution: 32,
            target_iou: 0.98,
            material_slot: 0,
            allow_negative: true,
        }
    }
}

/// Measured outcome of one compile. All numbers are measured on the
/// sampling grid / encoded bytes, never estimated from the research.
#[derive(Debug, Clone, PartialEq)]
pub struct CompileReport {
    /// Input vertex count.
    pub input_vertices: usize,
    /// Input triangle count.
    pub input_triangles: usize,
    /// Input raw buffer estimate (see [`InputMesh::raw_bytes_estimate`]).
    pub input_raw_bytes: usize,
    /// Positive primitives emitted.
    pub positive_primitives: usize,
    /// Negative (carving) primitives emitted.
    pub negative_primitives: usize,
    /// Encoded program size via the §12.2 codec, bytes.
    pub encoded_bytes: usize,
    /// Occupancy IoU of program vs mesh on the sampling grid, `0..=1`.
    pub occupancy_iou: f32,
    /// Mean |program SDF| at input vertices, metres (surface error).
    pub mean_surface_error: f32,
    /// Grid dimensions actually sampled.
    pub grid_dims: [u32; 3],
    /// Grid cell size, metres. Detail below this is not represented.
    pub cell_size: f32,
    /// Explicit losses: what v0 dropped or cannot represent.
    pub loss_notes: Vec<String>,
}

/// A compiled program plus its measured report.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledProgram {
    /// The fitted primitive program (slice-1 type, §12.2 codec).
    pub program: PrimitiveProgram,
    /// Measured size/error/loss report.
    pub report: CompileReport,
}

/// Errors from validating or compiling an input mesh.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum InverseCompileError {
    /// Mesh has no vertices or no triangles.
    #[error("input mesh is empty")]
    EmptyMesh,
    /// Mesh exceeds the vertex/triangle caps.
    #[error("input mesh exceeds size caps")]
    MeshTooLarge,
    /// Index count is not a multiple of three.
    #[error("index count is not a multiple of three")]
    BadIndexCount,
    /// A vertex coordinate is NaN or infinite.
    #[error("input vertex is not finite")]
    NonFiniteVertex,
    /// An index references a missing vertex.
    #[error("input index out of bounds")]
    IndexOutOfBounds,
    /// Mesh bounds are degenerate (zero extent on every axis).
    #[error("input mesh has degenerate bounds")]
    DegenerateBounds,
    /// No grid cell centre fell inside the mesh (too thin for grid).
    #[error("no occupancy samples inside mesh at this grid resolution")]
    NoOccupancy,
    /// Options are outside their allowed ranges.
    #[error("inverse compile options out of range")]
    BadOptions,
    /// OBJ text could not be parsed.
    #[error("OBJ parse error at line {0}")]
    ObjParse(usize),
    /// The fitted program failed §12.3 validation.
    #[error("fitted program invalid: {0}")]
    Program(#[from] PrimitiveProgramError),
}

/// Occupancy sampling grid over the padded mesh bounds.
struct Grid {
    origin: [f32; 3],
    cell: f32,
    dims: [usize; 3],
    target: Vec<bool>,
    target_total: usize,
}

impl Grid {
    fn index(&self, x: usize, y: usize, z: usize) -> usize {
        (z * self.dims[1] + y) * self.dims[0] + x
    }
    fn centre(&self, x: usize, y: usize, z: usize) -> [f32; 3] {
        [
            self.origin[0] + (x as f32 + 0.5) * self.cell,
            self.origin[1] + (y as f32 + 0.5) * self.cell,
            self.origin[2] + (z as f32 + 0.5) * self.cell,
        ]
    }
    fn len(&self) -> usize {
        self.dims[0] * self.dims[1] * self.dims[2]
    }
}

/// Ray-parity point-in-mesh test. Winding-independent, so a nested
/// inner shell reads as a cavity. The ray direction is deliberately
/// non-axis-aligned with irrational-ish components: an axis ray from
/// grid-aligned cell centres hits quad diagonals/edges exactly and
/// double-counts crossings, punching holes in box occupancy.
/// Triangle edge/cross terms are precomputed once per compile;
/// sampling is O(cells x triangles) in v0, which bounds practical
/// input size at import time (documented in §12.6).
struct PreparedTri {
    a: [f32; 3],
    e1: [f32; 3],
    e2: [f32; 3],
    pvec: [f32; 3],
    inv_det: f32,
}

const RAY_DIR: [f32; 3] = [0.934_172_4, 0.346_871_2, 0.180_720_9];

fn prepare_triangles(mesh: &InputMesh) -> Vec<PreparedTri> {
    let mut out = Vec::with_capacity(mesh.indices.len() / 3);
    for tri in mesh.indices.as_chunks::<3>().0 {
        let a = mesh.positions[tri[0] as usize];
        let b = mesh.positions[tri[1] as usize];
        let c = mesh.positions[tri[2] as usize];
        let e1 = sub(b, a);
        let e2 = sub(c, a);
        let pvec = cross(RAY_DIR, e2);
        let det = dot(e1, pvec);
        if det.abs() < 1e-12 {
            continue; // degenerate / ray-parallel triangle
        }
        out.push(PreparedTri {
            a,
            e1,
            e2,
            pvec,
            inv_det: 1.0 / det,
        });
    }
    out
}

fn point_inside(tris: &[PreparedTri], point: [f32; 3]) -> bool {
    let mut crossings = 0u32;
    for tri in tris {
        // Möller–Trumbore along RAY_DIR, precomputed terms.
        let tvec = sub(point, tri.a);
        let u = dot(tvec, tri.pvec) * tri.inv_det;
        if !(0.0..=1.0).contains(&u) {
            continue;
        }
        let q = cross(tvec, tri.e1);
        let v = dot(RAY_DIR, q) * tri.inv_det;
        if v < 0.0 || u + v > 1.0 {
            continue;
        }
        if dot(tri.e2, q) * tri.inv_det > 1e-9 {
            crossings += 1;
        }
    }
    crossings % 2 == 1
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn sample_grid(mesh: &InputMesh, resolution: u32) -> Result<Grid, InverseCompileError> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in &mesh.positions {
        for axis in 0..3 {
            min[axis] = min[axis].min(p[axis]);
            max[axis] = max[axis].max(p[axis]);
        }
    }
    let extent = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
    let max_extent = extent[0].max(extent[1]).max(extent[2]);
    if max_extent <= 0.0 {
        return Err(InverseCompileError::DegenerateBounds);
    }
    // One padding cell on every side so false positives are visible.
    let cell = max_extent / resolution as f32;
    let mut dims = [0usize; 3];
    for axis in 0..3 {
        dims[axis] = ((extent[axis] / cell).ceil() as usize + 2).max(3);
    }
    let origin = [min[0] - cell, min[1] - cell, min[2] - cell];
    let tris = prepare_triangles(mesh);
    let mut grid = Grid {
        origin,
        cell,
        dims,
        target: vec![false; dims[0] * dims[1] * dims[2]],
        target_total: 0,
    };
    for z in 0..dims[2] {
        for y in 0..dims[1] {
            for x in 0..dims[0] {
                if point_inside(&tris, grid.centre(x, y, z)) {
                    let i = grid.index(x, y, z);
                    grid.target[i] = true;
                    grid.target_total += 1;
                }
            }
        }
    }
    if grid.target_total == 0 {
        return Err(InverseCompileError::NoOccupancy);
    }
    Ok(grid)
}

/// Connected components (6-connectivity) of cells where `mask` holds,
/// returned as cell-index lists in deterministic scan order.
fn components(grid: &Grid, mask: &[bool]) -> Vec<Vec<usize>> {
    let mut seen = vec![false; grid.len()];
    let mut out = Vec::new();
    for start in 0..grid.len() {
        if !mask[start] || seen[start] {
            continue;
        }
        let mut comp = Vec::new();
        let mut stack = vec![start];
        seen[start] = true;
        while let Some(i) = stack.pop() {
            comp.push(i);
            let x = i % grid.dims[0];
            let y = (i / grid.dims[0]) % grid.dims[1];
            let z = i / (grid.dims[0] * grid.dims[1]);
            for (nx, ny, nz) in neighbours(grid, x, y, z) {
                let ni = grid.index(nx, ny, nz);
                if mask[ni] && !seen[ni] {
                    seen[ni] = true;
                    stack.push(ni);
                }
            }
        }
        out.push(comp);
    }
    out
}

fn neighbours(
    grid: &Grid,
    x: usize,
    y: usize,
    z: usize,
) -> impl Iterator<Item = (usize, usize, usize)> {
    let dims = grid.dims;
    [
        (x.wrapping_sub(1), y, z),
        (x + 1, y, z),
        (x, y.wrapping_sub(1), z),
        (x, y + 1, z),
        (x, y, z.wrapping_sub(1)),
        (x, y, z + 1),
    ]
    .into_iter()
    .filter(move |(nx, ny, nz)| *nx < dims[0] && *ny < dims[1] && *nz < dims[2])
}

/// Cell-coordinate bbox `[min, max]` inclusive for a cell list.
fn cell_bbox(grid: &Grid, cells: &[usize]) -> ([usize; 3], [usize; 3]) {
    let mut lo = [usize::MAX; 3];
    let mut hi = [0usize; 3];
    for &i in cells {
        let c = [
            i % grid.dims[0],
            (i / grid.dims[0]) % grid.dims[1],
            i / (grid.dims[0] * grid.dims[1]),
        ];
        for axis in 0..3 {
            lo[axis] = lo[axis].min(c[axis]);
            hi[axis] = hi[axis].max(c[axis]);
        }
    }
    (lo, hi)
}

/// Primitive covering a cell bbox exactly (faces on cell boundaries).
fn prim_for_bbox(
    grid: &Grid,
    lo: [usize; 3],
    hi: [usize; 3],
    sign: PrimitiveSign,
    material_slot: u8,
    rounding_frac: f32,
) -> SignedPrimitive {
    let mut position = [0.0; 3];
    let mut scale = [0.0; 3];
    for axis in 0..3 {
        let a = grid.origin[axis] + lo[axis] as f32 * grid.cell;
        let b = grid.origin[axis] + (hi[axis] + 1) as f32 * grid.cell;
        position[axis] = 0.5 * (a + b);
        scale[axis] = (0.5 * (b - a)).max(PrimitiveProgramLimits::MIN_SCALE);
    }
    let min_scale = scale[0].min(scale[1]).min(scale[2]);
    SignedPrimitive {
        position,
        rotation: [0.0, 0.0, 0.0, 1.0],
        scale,
        rounding: rounding_frac * min_scale,
        dilation: 0.0,
        taper: 0.0,
        bulge: 0.0,
        onion: 0.0,
        sign,
        material_slot,
    }
}

/// Candidate bboxes: each component's bbox plus recursive half-splits
/// (depth 2) re-tightened to the masked cells inside each half. This
/// is what lets an L-shape decompose into two slabs instead of one
/// square with a false-positive corner.
fn candidate_bboxes(grid: &Grid, mask: &[bool]) -> Vec<([usize; 3], [usize; 3])> {
    fn split(
        grid: &Grid,
        mask: &[bool],
        lo: [usize; 3],
        hi: [usize; 3],
        depth: u32,
        out: &mut Vec<([usize; 3], [usize; 3])>,
    ) {
        // Tighten to masked cells inside this box.
        let mut cells = Vec::new();
        for z in lo[2]..=hi[2] {
            for y in lo[1]..=hi[1] {
                for x in lo[0]..=hi[0] {
                    let i = grid.index(x, y, z);
                    if mask[i] {
                        cells.push(i);
                    }
                }
            }
        }
        if cells.is_empty() {
            return;
        }
        let (tlo, thi) = cell_bbox(grid, &cells);
        if !out.contains(&(tlo, thi)) {
            out.push((tlo, thi));
        }
        if depth == 0 {
            return;
        }
        for axis in 0..3 {
            if thi[axis] > tlo[axis] {
                let mid = (tlo[axis] + thi[axis]) / 2;
                let mut hi_a = thi;
                hi_a[axis] = mid;
                let mut lo_b = tlo;
                lo_b[axis] = mid + 1;
                split(grid, mask, tlo, hi_a, depth - 1, out);
                split(grid, mask, lo_b, thi, depth - 1, out);
            }
        }
    }
    let mut out = Vec::new();
    for comp in components(grid, mask) {
        let (lo, hi) = cell_bbox(grid, &comp);
        split(grid, mask, lo, hi, 2, &mut out);
    }
    out
}

/// Cell range a primitive can affect (its bbox sphere, clamped).
fn affected_range(grid: &Grid, prim: &SignedPrimitive) -> ([usize; 3], [usize; 3]) {
    let r = prim.bounding_radius();
    let mut lo = [0usize; 3];
    let mut hi = [0usize; 3];
    for axis in 0..3 {
        let a = ((prim.position[axis] - r - grid.origin[axis]) / grid.cell).floor();
        let b = ((prim.position[axis] + r - grid.origin[axis]) / grid.cell).floor();
        lo[axis] = a.clamp(0.0, (grid.dims[axis] - 1) as f32) as usize;
        hi[axis] = b.clamp(0.0, (grid.dims[axis] - 1) as f32) as usize;
    }
    (lo, hi)
}

/// IoU if `prim` were applied to `current` occupancy, given current
/// true/false positive counts. Returns (iou, delta_tp, delta_fp).
fn score_candidate(
    grid: &Grid,
    current: &[bool],
    tp: usize,
    fp: usize,
    prim: &SignedPrimitive,
) -> (f32, i64, i64) {
    let (lo, hi) = affected_range(grid, prim);
    let mut dtp: i64 = 0;
    let mut dfp: i64 = 0;
    for z in lo[2]..=hi[2] {
        for y in lo[1]..=hi[1] {
            for x in lo[0]..=hi[0] {
                let i = grid.index(x, y, z);
                let inside = prim.sdf(grid.centre(x, y, z)) <= 0.0;
                match prim.sign {
                    PrimitiveSign::Positive => {
                        if inside && !current[i] {
                            if grid.target[i] {
                                dtp += 1;
                            } else {
                                dfp += 1;
                            }
                        }
                    }
                    PrimitiveSign::Negative => {
                        if inside && current[i] {
                            if grid.target[i] {
                                dtp -= 1;
                            } else {
                                dfp -= 1;
                            }
                        }
                    }
                }
            }
        }
    }
    let new_tp = (tp as i64 + dtp).max(0) as usize;
    let new_fp = (fp as i64 + dfp).max(0) as usize;
    let fn_ = grid.target_total - new_tp;
    let denom = new_tp + new_fp + fn_;
    let iou = if denom == 0 {
        1.0
    } else {
        new_tp as f32 / denom as f32
    };
    (iou, dtp, dfp)
}

fn apply_candidate(grid: &Grid, current: &mut [bool], prim: &SignedPrimitive) {
    let (lo, hi) = affected_range(grid, prim);
    for z in lo[2]..=hi[2] {
        for y in lo[1]..=hi[1] {
            for x in lo[0]..=hi[0] {
                let i = grid.index(x, y, z);
                if prim.sdf(grid.centre(x, y, z)) <= 0.0 {
                    current[i] = prim.sign == PrimitiveSign::Positive;
                }
            }
        }
    }
}

/// Coordinate descent on position/scale/rounding, accepting only
/// strict IoU improvements. Deterministic step schedule.
fn refine(
    grid: &Grid,
    current: &[bool],
    tp: usize,
    fp: usize,
    mut prim: SignedPrimitive,
    mut best_iou: f32,
) -> (SignedPrimitive, f32) {
    for step_frac in [1.0f32, 0.5, 0.25] {
        let step = grid.cell * step_frac;
        for _pass in 0..3 {
            let mut improved = false;
            // (field, axis, delta) moves; field 0=position 1=scale 2=rounding.
            let mut moves: Vec<(u8, usize, f32)> = Vec::new();
            for axis in 0..3 {
                moves.push((0, axis, step));
                moves.push((0, axis, -step));
                moves.push((1, axis, step * 0.5));
                moves.push((1, axis, -step * 0.5));
            }
            moves.push((2, 0, step * 0.5));
            moves.push((2, 0, -step * 0.5));
            for (field, axis, delta) in moves {
                let mut trial = prim;
                match field {
                    0 => trial.position[axis] += delta,
                    1 => {
                        trial.scale[axis] = (trial.scale[axis] + delta).clamp(
                            PrimitiveProgramLimits::MIN_SCALE,
                            PrimitiveProgramLimits::MAX_SCALE,
                        )
                    }
                    _ => {
                        let min_scale = trial.scale[0].min(trial.scale[1]).min(trial.scale[2]);
                        trial.rounding = (trial.rounding + delta).clamp(0.0, min_scale);
                    }
                }
                let min_scale = trial.scale[0].min(trial.scale[1]).min(trial.scale[2]);
                trial.rounding = trial.rounding.clamp(0.0, min_scale);
                let (iou, _, _) = score_candidate(grid, current, tp, fp, &trial);
                if iou > best_iou + 1e-6 {
                    prim = trial;
                    best_iou = iou;
                    improved = true;
                }
            }
            if !improved {
                break;
            }
        }
    }
    (prim, best_iou)
}

/// Compiles a triangle mesh into a primitive program + measured report.
pub fn compile_mesh(
    mesh: &InputMesh,
    options: &InverseCompileOptions,
) -> Result<CompiledProgram, InverseCompileError> {
    mesh.validate()?;
    if options.max_primitives == 0
        || options.max_primitives > InverseCompilerLimits::MAX_PRIMITIVES
        || !(InverseCompilerLimits::MIN_GRID_RESOLUTION
            ..=InverseCompilerLimits::MAX_GRID_RESOLUTION)
            .contains(&options.grid_resolution)
        || !(0.0..=1.0).contains(&options.target_iou)
        || options.material_slot > PrimitiveProgramLimits::MAX_MATERIAL_SLOT
    {
        return Err(InverseCompileError::BadOptions);
    }
    let grid = sample_grid(mesh, options.grid_resolution)?;
    let mut current = vec![false; grid.len()];
    let (mut tp, mut fp) = (0usize, 0usize);
    let mut primitives: Vec<SignedPrimitive> = Vec::new();
    let mut iou = 0.0f32;

    while primitives.len() < options.max_primitives && iou < options.target_iou {
        let residual: Vec<bool> = (0..grid.len())
            .map(|i| grid.target[i] && !current[i])
            .collect();
        let false_pos: Vec<bool> = (0..grid.len())
            .map(|i| current[i] && !grid.target[i])
            .collect();
        let mut best: Option<(SignedPrimitive, f32)> = None;
        let consider = |prim: SignedPrimitive, best: &mut Option<(SignedPrimitive, f32)>| {
            let (cand_iou, _, _) = score_candidate(&grid, &current, tp, fp, &prim);
            if cand_iou > iou + 1e-6 && best.as_ref().is_none_or(|(_, b)| cand_iou > *b + 1e-6) {
                *best = Some((prim, cand_iou));
            }
        };
        if residual.iter().any(|&b| b) {
            for (lo, hi) in candidate_bboxes(&grid, &residual) {
                for rounding_frac in [0.0f32, 0.5, 1.0] {
                    consider(
                        prim_for_bbox(
                            &grid,
                            lo,
                            hi,
                            PrimitiveSign::Positive,
                            options.material_slot,
                            rounding_frac,
                        ),
                        &mut best,
                    );
                }
            }
        }
        if options.allow_negative && !primitives.is_empty() && false_pos.iter().any(|&b| b) {
            for (lo, hi) in candidate_bboxes(&grid, &false_pos) {
                for rounding_frac in [0.0f32, 0.5] {
                    consider(
                        prim_for_bbox(
                            &grid,
                            lo,
                            hi,
                            PrimitiveSign::Negative,
                            options.material_slot,
                            rounding_frac,
                        ),
                        &mut best,
                    );
                }
            }
        }
        let Some((prim, cand_iou)) = best else {
            break;
        };
        let (prim, cand_iou) = refine(&grid, &current, tp, fp, prim, cand_iou);
        let (_, dtp, dfp) = score_candidate(&grid, &current, tp, fp, &prim);
        apply_candidate(&grid, &mut current, &prim);
        tp = (tp as i64 + dtp).max(0) as usize;
        fp = (fp as i64 + dfp).max(0) as usize;
        primitives.push(prim);
        iou = cand_iou;
    }

    if primitives.is_empty() {
        return Err(InverseCompileError::NoOccupancy);
    }
    let positive = primitives
        .iter()
        .filter(|p| p.sign == PrimitiveSign::Positive)
        .count();
    let program = PrimitiveProgram::new(primitives)?;
    let encoded = program.encode()?;
    let mean_surface_error = if mesh.positions.is_empty() {
        0.0
    } else {
        mesh.positions
            .iter()
            .map(|&p| program.sdf(p).abs())
            .sum::<f32>()
            / mesh.positions.len() as f32
    };
    let report = CompileReport {
        input_vertices: mesh.positions.len(),
        input_triangles: mesh.indices.len() / 3,
        input_raw_bytes: mesh.raw_bytes_estimate(),
        positive_primitives: positive,
        negative_primitives: program.primitives().len() - positive,
        encoded_bytes: encoded.len(),
        occupancy_iou: iou,
        mean_surface_error,
        grid_dims: [
            grid.dims[0] as u32,
            grid.dims[1] as u32,
            grid.dims[2] as u32,
        ],
        cell_size: grid.cell,
        loss_notes: vec![
            "materials/UVs/textures not represented (single material slot)".into(),
            "rig, skin weights, clothing, and animation not represented in v0".into(),
            format!(
                "detail below grid cell size {:.4} m is not represented",
                grid.cell
            ),
            "axis-aligned rounded boxes only (identity rotation, taper/bulge/onion = 0)".into(),
            "occupancy fit on sampled grid; surface micro-detail is lossy".into(),
        ],
    };
    Ok(CompiledProgram { program, report })
}

/// Minimal OBJ front-end: `v` and `f` lines only (polygons fan-
/// triangulated; `v/vt/vn` index forms and negative relative indices
/// supported). Everything else is ignored, and that is a loss the
/// caller must note — see [`CompileReport::loss_notes`].
pub fn parse_obj(text: &str) -> Result<InputMesh, InverseCompileError> {
    let mut mesh = InputMesh::default();
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.trim();
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("v") => {
                let coords: Vec<f32> = parts
                    .take(3)
                    .map(|s| s.parse::<f32>())
                    .collect::<Result<_, _>>()
                    .map_err(|_| InverseCompileError::ObjParse(lineno + 1))?;
                if coords.len() != 3 {
                    return Err(InverseCompileError::ObjParse(lineno + 1));
                }
                mesh.positions.push([coords[0], coords[1], coords[2]]);
            }
            Some("f") => {
                let mut face = Vec::new();
                for token in parts {
                    let head = token.split('/').next().unwrap_or("");
                    let raw_idx: i64 = head
                        .parse()
                        .map_err(|_| InverseCompileError::ObjParse(lineno + 1))?;
                    let idx = if raw_idx < 0 {
                        mesh.positions.len() as i64 + raw_idx
                    } else {
                        raw_idx - 1
                    };
                    if idx < 0 || idx >= mesh.positions.len() as i64 {
                        return Err(InverseCompileError::ObjParse(lineno + 1));
                    }
                    face.push(idx as u32);
                }
                if face.len() < 3 {
                    return Err(InverseCompileError::ObjParse(lineno + 1));
                }
                for k in 1..face.len() - 1 {
                    mesh.indices
                        .extend_from_slice(&[face[0], face[k], face[k + 1]]);
                }
            }
            _ => {}
        }
    }
    mesh.validate()?;
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box_mesh(min: [f32; 3], max: [f32; 3]) -> InputMesh {
        let v = [
            [min[0], min[1], min[2]],
            [max[0], min[1], min[2]],
            [max[0], max[1], min[2]],
            [min[0], max[1], min[2]],
            [min[0], min[1], max[2]],
            [max[0], min[1], max[2]],
            [max[0], max[1], max[2]],
            [min[0], max[1], max[2]],
        ];
        let quads = [
            [0, 1, 2, 3],
            [4, 7, 6, 5],
            [0, 4, 5, 1],
            [2, 6, 7, 3],
            [0, 3, 7, 4],
            [1, 5, 6, 2],
        ];
        let mut indices = Vec::new();
        for q in quads {
            indices.extend_from_slice(&[q[0], q[1], q[2], q[0], q[2], q[3]]);
        }
        InputMesh {
            positions: v.to_vec(),
            indices,
        }
    }

    fn union_meshes(a: InputMesh, b: InputMesh) -> InputMesh {
        let offset = a.positions.len() as u32;
        let mut positions = a.positions;
        positions.extend(b.positions);
        let mut indices = a.indices;
        indices.extend(b.indices.iter().map(|i| i + offset));
        InputMesh { positions, indices }
    }

    fn sphere_mesh(radius: f32, lat: usize, lon: usize) -> InputMesh {
        let mut positions = Vec::new();
        for i in 0..=lat {
            let theta = std::f32::consts::PI * i as f32 / lat as f32;
            for j in 0..lon {
                let phi = std::f32::consts::TAU * j as f32 / lon as f32;
                positions.push([
                    radius * theta.sin() * phi.cos(),
                    radius * theta.sin() * phi.sin(),
                    radius * theta.cos(),
                ]);
            }
        }
        let mut indices = Vec::new();
        for i in 0..lat {
            for j in 0..lon {
                let a = (i * lon + j) as u32;
                let b = (i * lon + (j + 1) % lon) as u32;
                let c = ((i + 1) * lon + j) as u32;
                let d = ((i + 1) * lon + (j + 1) % lon) as u32;
                indices.extend_from_slice(&[a, c, b, b, c, d]);
            }
        }
        InputMesh { positions, indices }
    }

    fn compile(mesh: &InputMesh) -> CompiledProgram {
        let out = compile_mesh(mesh, &InverseCompileOptions::default()).unwrap();
        eprintln!(
            "prims +{} -{} iou {:.4} encoded {}B raw {}B surf_err {:.4}",
            out.report.positive_primitives,
            out.report.negative_primitives,
            out.report.occupancy_iou,
            out.report.encoded_bytes,
            out.report.input_raw_bytes,
            out.report.mean_surface_error
        );
        out
    }

    #[test]
    fn box_compiles_to_few_primitives_high_iou() {
        let out = compile(&box_mesh([0.0, 0.0, 0.0], [2.0, 1.0, 1.0]));
        assert_eq!(out.report.positive_primitives, 1);
        assert!(out.report.occupancy_iou > 0.99);
    }

    #[test]
    fn two_box_union_and_l_shape() {
        let two = union_meshes(
            box_mesh([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]),
            box_mesh([2.0, 0.0, 0.0], [3.0, 1.0, 1.0]),
        );
        let out = compile(&two);
        assert!(out.report.positive_primitives <= 3);
        assert!(out.report.occupancy_iou > 0.99);

        let l = union_meshes(
            box_mesh([0.0, 0.0, 0.0], [1.0, 3.0, 1.0]),
            box_mesh([0.0, 0.0, 0.0], [3.0, 1.0, 1.0]),
        );
        let out = compile(&l);
        assert!(out.report.occupancy_iou > 0.99);
    }

    #[test]
    fn hollow_shape_uses_negative_carving() {
        // Outer shell with a cubic cavity: nested inner box reads as
        // void under ray parity.
        let hollow = union_meshes(
            box_mesh([0.0, 0.0, 0.0], [3.0, 3.0, 3.0]),
            box_mesh([1.0, 1.0, 1.0], [2.0, 2.0, 2.0]),
        );
        let with_neg = compile(&hollow);
        let opts = InverseCompileOptions {
            allow_negative: false,
            ..Default::default()
        };
        let pos_only = compile_mesh(&hollow, &opts).unwrap();
        eprintln!("pos-only iou {:.4}", pos_only.report.occupancy_iou);
        assert!(
            with_neg.report.negative_primitives >= 1
                || with_neg.report.occupancy_iou > pos_only.report.occupancy_iou
        );
        assert!(with_neg.report.occupancy_iou > 0.99);
    }

    #[test]
    fn sphere_bounded_primitives_and_size_win() {
        let mesh = sphere_mesh(1.0, 24, 32);
        let out = compile(&mesh);
        assert!(out.report.positive_primitives + out.report.negative_primitives <= 4);
        assert!(out.report.occupancy_iou > 0.95);
        assert!(out.report.encoded_bytes * 100 < out.report.input_raw_bytes);
    }

    #[test]
    fn deterministic_and_obj_round_trip() {
        let mesh = union_meshes(
            box_mesh([0.0, 0.0, 0.0], [1.0, 2.0, 1.0]),
            box_mesh([1.0, 0.0, 0.0], [2.0, 1.0, 1.0]),
        );
        let a = compile(&mesh);
        let b = compile(&mesh);
        assert_eq!(
            a.program.encode().unwrap(),
            b.program.encode().unwrap(),
            "same input must compile to identical bytes"
        );

        let obj = "\
v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\n\
v 0 0 1\nv 1 0 1\nv 1 1 1\nv 0 1 1\n\
f 1 2 3 4\nf 5 8 7 6\nf 1 5 6 2\nf 3 7 8 4\nf 1 4 8 5\nf 2 6 7 3\n";
        let parsed = parse_obj(obj).unwrap();
        assert_eq!(parsed.positions.len(), 8);
        assert_eq!(parsed.indices.len(), 36);
        let out = compile(&parsed);
        assert!(out.report.occupancy_iou > 0.99);
        assert!(!out.report.loss_notes.is_empty());
    }

    #[test]
    fn invalid_inputs_rejected() {
        let empty = InputMesh::default();
        assert_eq!(
            compile_mesh(&empty, &InverseCompileOptions::default()),
            Err(InverseCompileError::EmptyMesh)
        );
        let mut nan = box_mesh([0.0; 3], [1.0; 3]);
        nan.positions[0][0] = f32::NAN;
        assert_eq!(
            compile_mesh(&nan, &InverseCompileOptions::default()),
            Err(InverseCompileError::NonFiniteVertex)
        );
        let mut oob = box_mesh([0.0; 3], [1.0; 3]);
        oob.indices[0] = 999;
        assert_eq!(
            compile_mesh(&oob, &InverseCompileOptions::default()),
            Err(InverseCompileError::IndexOutOfBounds)
        );
        let opts = InverseCompileOptions {
            grid_resolution: 128,
            ..Default::default()
        };
        assert_eq!(
            compile_mesh(&box_mesh([0.0; 3], [1.0; 3]), &opts),
            Err(InverseCompileError::BadOptions)
        );
        assert!(parse_obj("v 0 0\nf 1 2 3\n").is_err());
        assert!(parse_obj("").is_err());
    }
}
