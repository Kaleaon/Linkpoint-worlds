//! Deterministic spherical planetoid terrain generation for Bevy + Rapier.
//!
//! Generates a subdivided icosphere displaced along radial normals using
//! deterministic 3D gradient fBm noise seeded by `world_seed`. Produces both
//! a renderable Bevy `Mesh` (with biome vertex colors and smooth normals) and
//! a matching Rapier `Collider::trimesh`.

use std::collections::HashMap;

use bevy::math::Vec3;
use bevy::render::mesh::{Indices, Mesh, PrimitiveTopology};
use bevy::render::render_asset::RenderAssetUsages;
use bevy_rapier3d::prelude::Collider;

/// Default icosphere subdivision level (4 -> 2,562 vertices, 5,120 triangles).
pub const DEFAULT_SUBDIVISIONS: u32 = 4;

/// Maximum terrain elevation amplitude as a fraction of `planet_radius`.
pub const TERRAIN_AMPLITUDE_RATIO: f32 = 0.085;

/// Deterministic planet generation parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanetParams {
    pub seed: u64,
    pub radius: f32,
}

impl Default for PlanetParams {
    fn default() -> Self {
        Self {
            seed: 42,
            radius: 32.0,
        }
    }
}

/// Evaluates deterministic 3D fBm terrain height offset at unit direction `dir`.
pub fn terrain_height_offset(dir: Vec3, seed: u64, planet_radius: f32) -> f32 {
    let n_dir = dir.normalize_or(Vec3::Y);
    let freq = 2.15;
    let mut amp = 1.0_f32;
    let mut sum = 0.0_f32;
    let mut norm = 0.0_f32;
    let mut p = n_dir * freq;

    for octave in 0..4_u64 {
        let octave_seed = seed.wrapping_add(octave.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        sum += gradient_noise_3d(p, octave_seed) * amp;
        norm += amp;
        p *= 2.05;
        amp *= 0.5;
    }

    let normalized = sum / norm; // roughly in [-1, 1]
                                 // Gentle ocean floor clamp so low areas form walkable/visible basins.
    let shaped = if normalized < -0.15 {
        -0.15 + (normalized + 0.15) * 0.35
    } else {
        normalized
    };
    shaped * planet_radius * TERRAIN_AMPLITUDE_RATIO
}

/// Exact surface radius from planet center along unit direction `dir`.
pub fn surface_radius_at(dir: Vec3, seed: u64, planet_radius: f32) -> f32 {
    planet_radius + terrain_height_offset(dir, seed, planet_radius)
}

/// Biome vertex color based on normalized elevation `[-1, 1]` and latitude.
fn biome_color(height_ratio: f32, dir: Vec3) -> [f32; 4] {
    let polar_factor = dir.y.abs();
    if polar_factor > 0.88 && height_ratio > -0.05 {
        // Polar snowcaps (helps visually confirm crossing both poles!)
        return [0.90, 0.94, 0.98, 1.0];
    }
    if height_ratio < -0.12 {
        // Shallow coastal water / basin
        [0.14, 0.42, 0.68, 1.0]
    } else if height_ratio < -0.02 {
        // Sandy shore
        [0.82, 0.75, 0.55, 1.0]
    } else if height_ratio < 0.32 {
        // Lush grass meadow
        [0.26, 0.58, 0.30, 1.0]
    } else if height_ratio < 0.58 {
        // Highland rock
        [0.48, 0.46, 0.44, 1.0]
    } else {
        // Mountain peaks
        [0.92, 0.93, 0.96, 1.0]
    }
}

/// Raw deterministic planetoid geometry data.
#[derive(Debug, Clone)]
pub struct PlanetGeometry {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub colors: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
}

/// Generates deterministic planetoid geometry from `seed`, `radius`, and `subdivisions`.
pub fn generate_planet_geometry(seed: u64, radius: f32, subdivisions: u32) -> PlanetGeometry {
    let (unit_verts, indices) = build_icosphere(subdivisions);

    let max_amp = (radius * TERRAIN_AMPLITUDE_RATIO).max(0.001);
    let mut positions = Vec::with_capacity(unit_verts.len());
    let mut colors = Vec::with_capacity(unit_verts.len());

    for &dir in &unit_verts {
        let offset = terrain_height_offset(dir, seed, radius);
        let pos = dir * (radius + offset);
        positions.push(pos.to_array());
        colors.push(biome_color(offset / max_amp, dir));
    }

    // Compute smooth area-weighted vertex normals.
    let mut normal_accum = vec![Vec3::ZERO; positions.len()];
    for tri in indices.as_chunks::<3>().0 {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        let v0 = Vec3::from_array(positions[i0]);
        let v1 = Vec3::from_array(positions[i1]);
        let v2 = Vec3::from_array(positions[i2]);
        let face_normal = (v1 - v0).cross(v2 - v0);
        normal_accum[i0] += face_normal;
        normal_accum[i1] += face_normal;
        normal_accum[i2] += face_normal;
    }

    let normals = normal_accum
        .into_iter()
        .enumerate()
        .map(|(i, n)| n.normalize_or(unit_verts[i]).to_array())
        .collect();

    PlanetGeometry {
        positions,
        normals,
        colors,
        indices,
    }
}

/// Builds both a renderable Bevy `Mesh` and a Rapier `Collider::trimesh` for the planetoid.
pub fn build_planet_mesh_and_collider(
    seed: u64,
    radius: f32,
    subdivisions: u32,
) -> (Mesh, Collider) {
    let geom = generate_planet_geometry(seed, radius, subdivisions);

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, geom.positions.clone());
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, geom.normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, geom.colors);
    mesh.insert_indices(Indices::U32(geom.indices.clone()));

    let rapier_verts: Vec<Vec3> = geom.positions.into_iter().map(Vec3::from_array).collect();
    let rapier_indices: Vec<[u32; 3]> = geom.indices.as_chunks::<3>().0.to_vec();

    let collider = Collider::trimesh(rapier_verts, rapier_indices)
        .expect("planet icosphere trimesh must be valid");

    (mesh, collider)
}

/// Constructs a unit icosphere with `subdivisions` recursive midpoint splits.
fn build_icosphere(subdivisions: u32) -> (Vec<Vec3>, Vec<u32>) {
    let t = (1.0 + 5.0_f32.sqrt()) * 0.5;
    let mut verts: Vec<Vec3> = vec![
        Vec3::new(-1.0, t, 0.0),
        Vec3::new(1.0, t, 0.0),
        Vec3::new(-1.0, -t, 0.0),
        Vec3::new(1.0, -t, 0.0),
        Vec3::new(0.0, -1.0, t),
        Vec3::new(0.0, 1.0, t),
        Vec3::new(0.0, -1.0, -t),
        Vec3::new(0.0, 1.0, -t),
        Vec3::new(t, 0.0, -1.0),
        Vec3::new(t, 0.0, 1.0),
        Vec3::new(-t, 0.0, -1.0),
        Vec3::new(-t, 0.0, 1.0),
    ]
    .into_iter()
    .map(Vec3::normalize)
    .collect();

    let mut faces: Vec<[u32; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];

    for _ in 0..subdivisions {
        let mut midpoint_cache: HashMap<(u32, u32), u32> = HashMap::new();
        let mut next_faces = Vec::with_capacity(faces.len() * 4);

        let mut get_midpoint = |a: u32, b: u32, verts: &mut Vec<Vec3>| -> u32 {
            let key = if a < b { (a, b) } else { (b, a) };
            if let Some(&idx) = midpoint_cache.get(&key) {
                return idx;
            }
            let mid = (verts[a as usize] + verts[b as usize]).normalize();
            let idx = verts.len() as u32;
            verts.push(mid);
            midpoint_cache.insert(key, idx);
            idx
        };

        for [a, b, c] in faces {
            let ab = get_midpoint(a, b, &mut verts);
            let bc = get_midpoint(b, c, &mut verts);
            let ca = get_midpoint(c, a, &mut verts);
            next_faces.push([a, ab, ca]);
            next_faces.push([b, bc, ab]);
            next_faces.push([c, ca, bc]);
            next_faces.push([ab, bc, ca]);
        }
        faces = next_faces;
    }

    let indices: Vec<u32> = faces.into_iter().flatten().collect();
    (verts, indices)
}

/// Deterministic 3D Perlin-style gradient noise in `[-1, 1]`.
fn gradient_noise_3d(p: Vec3, seed: u64) -> f32 {
    let xi = p.x.floor() as i32;
    let yi = p.y.floor() as i32;
    let zi = p.z.floor() as i32;

    let xf = p.x - xi as f32;
    let yf = p.y - yi as f32;
    let zf = p.z - zi as f32;

    let u = fade(xf);
    let v = fade(yf);
    let w = fade(zf);

    let g = |dx: i32, dy: i32, dz: i32| -> f32 {
        let grad = hash_gradient(
            xi.wrapping_add(dx),
            yi.wrapping_add(dy),
            zi.wrapping_add(dz),
            seed,
        );
        grad.dot(Vec3::new(xf - dx as f32, yf - dy as f32, zf - dz as f32))
    };

    let x00 = lerp(g(0, 0, 0), g(1, 0, 0), u);
    let x10 = lerp(g(0, 1, 0), g(1, 1, 0), u);
    let x01 = lerp(g(0, 0, 1), g(1, 0, 1), u);
    let x11 = lerp(g(0, 1, 1), g(1, 1, 1), u);

    let y0 = lerp(x00, x10, v);
    let y1 = lerp(x01, x11, v);

    lerp(y0, y1, w)
}

#[inline]
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + t * (b - a)
}

/// Maps integer lattice coordinates + seed to one of 12 canonical Perlin 3D gradients.
fn hash_gradient(x: i32, y: i32, z: i32, seed: u64) -> Vec3 {
    let mut h = seed;
    h ^= (x as i64 as u64).wrapping_mul(0x517C_C1B7_2722_0A95);
    h = h.rotate_left(27).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= (y as i64 as u64).wrapping_mul(0x2545_F491_4F6C_DD1D);
    h = h.rotate_left(31).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= (z as i64 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;

    const GRADS: [Vec3; 12] = [
        Vec3::new(1.0, 1.0, 0.0),
        Vec3::new(-1.0, 1.0, 0.0),
        Vec3::new(1.0, -1.0, 0.0),
        Vec3::new(-1.0, -1.0, 0.0),
        Vec3::new(1.0, 0.0, 1.0),
        Vec3::new(-1.0, 0.0, 1.0),
        Vec3::new(1.0, 0.0, -1.0),
        Vec3::new(-1.0, 0.0, -1.0),
        Vec3::new(0.0, 1.0, 1.0),
        Vec3::new(0.0, -1.0, 1.0),
        Vec3::new(0.0, 1.0, -1.0),
        Vec3::new(0.0, -1.0, -1.0),
    ];
    GRADS[(h % 12) as usize]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planet_generation_is_deterministic_for_same_seed() {
        let a = generate_planet_geometry(1337, 32.0, 3);
        let b = generate_planet_geometry(1337, 32.0, 3);
        assert_eq!(a.positions, b.positions);
        assert_eq!(a.normals, b.normals);
        assert_eq!(a.indices, b.indices);
        assert!(!a.positions.is_empty());
        assert_eq!(a.indices.len() % 3, 0);
    }

    #[test]
    fn different_seeds_produce_different_terrain() {
        let a = generate_planet_geometry(42, 32.0, 2);
        let b = generate_planet_geometry(99, 32.0, 2);
        assert_ne!(a.positions, b.positions);
    }

    #[test]
    fn build_mesh_and_collider_succeeds() {
        let (mesh, _collider) = build_planet_mesh_and_collider(42, 32.0, 3);
        assert!(mesh.count_vertices() > 100);
    }
}
