use serde::{Deserialize, Serialize};

use crate::error::AssetError;
use crate::glb::VolatileMesh;

/// Total payload bits embedded in vertex micro-shifts: 128-bit watermark ID + 16-bit CRC-16.
pub const WATERMARK_TOTAL_BITS: usize = 144;
const WATERMARK_BASIS_DOMAIN: &[u8] = b"linkpoint-worlds:watermark-basis:v1";
const WATERMARK_UV_DOMAIN: &[u8] = b"linkpoint-worlds:watermark-uv:v1";
const PERCEPTUAL_HASH_DOMAIN: &[u8] = b"linkpoint-worlds:perceptual-3d-hash:v1";

/// Compact per-viewer watermark patch embedded inside a signed `LicenseEnvelope`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WatermarkPatch {
    /// 128-bit forensic identifier uniquely tied to `(viewer_did, buyer_receipt, asset_hash)`.
    pub watermark_id: u128,
    /// 32-byte seed for UV / secondary channel micro-shifts.
    pub watermark_seed: [u8; 32],
    /// Imperceptible micro-shift amplitude (in mesh coordinate units, e.g. 5e-5).
    pub amplitude_epsilon: f32,
}

/// Result returned by the forensic detector when extracting a watermark from a ripped mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedWatermark {
    pub watermark_id: u128,
    pub mean_bit_confidence: f32,
    pub max_vertex_displacement: f32,
}

/// Computes a coarse perceptual 3D geometry hash invariant to imperceptible micro-shifts.
///
/// Creators store this perceptual hash on upload and use it to match ripped meshes back to
/// their original base asset before running watermark extraction.
pub fn compute_perceptual_3d_hash(positions: &[[f32; 3]]) -> [u8; 32] {
    if positions.is_empty() {
        return *blake3::hash(PERCEPTUAL_HASH_DOMAIN).as_bytes();
    }

    let mut sum = [0.0_f64; 3];
    for p in positions {
        sum[0] += p[0] as f64;
        sum[1] += p[1] as f64;
        sum[2] += p[2] as f64;
    }
    let n = positions.len() as f64;
    let centroid = [sum[0] / n, sum[1] / n, sum[2] / n];

    let mut max_radius = 0.0_f64;
    for p in positions {
        let dx = p[0] as f64 - centroid[0];
        let dy = p[1] as f64 - centroid[1];
        let dz = p[2] as f64 - centroid[2];
        let r = (dx * dx + dy * dy + dz * dz).sqrt();
        if r > max_radius {
            max_radius = r;
        }
    }
    let norm = max_radius.max(1e-6);

    // 16 coarse radial bins + 8 octant counts, quantized to 2% buckets so micro-shifts (~1e-4)
    // do not alter the perceptual hash.
    let mut radial_bins = [0u32; 16];
    let mut octant_bins = [0u32; 8];
    for p in positions {
        let dx = (p[0] as f64 - centroid[0]) / norm;
        let dy = (p[1] as f64 - centroid[1]) / norm;
        let dz = (p[2] as f64 - centroid[2]) / norm;
        let r = (dx * dx + dy * dy + dz * dz).sqrt().min(0.9999);
        let bin = ((r * 16.0) as usize).min(15);
        radial_bins[bin] += 1;

        let octant = (usize::from(dx >= 0.0) << 2)
            | (usize::from(dy >= 0.0) << 1)
            | usize::from(dz >= 0.0);
        octant_bins[octant] += 1;
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(PERCEPTUAL_HASH_DOMAIN);
    for count in radial_bins {
        let bucket = ((count as f64 / n) * 50.0).round() as u16;
        hasher.update(&bucket.to_le_bytes());
    }
    for count in octant_bins {
        let bucket = ((count as f64 / n) * 50.0).round() as u16;
        hasher.update(&bucket.to_le_bytes());
    }
    *hasher.finalize().as_bytes()
}

/// Applies the imperceptible spread-spectrum geometric and UV micro-shift watermark to a
/// decrypted mesh directly in volatile RAM before uploading buffers to the GPU.
pub fn apply_watermark_in_ram(
    mesh: &mut VolatileMesh,
    asset_hash: &[u8; 32],
    patch: &WatermarkPatch,
) -> Result<(), AssetError> {
    let total_coords = mesh.positions.len() * 3;
    if total_coords < WATERMARK_TOTAL_BITS {
        return Err(AssetError::MeshTooSmallForWatermark {
            vertex_count: mesh.positions.len(),
            required_bits: WATERMARK_TOTAL_BITS,
        });
    }

    let bits = encode_payload_bits(patch.watermark_id);
    let eps = patch.amplitude_epsilon;

    // Partition the 3*N scalar vertex coordinates disjointly across the 144 payload bits so
    // bits never interfere with one another, using keyed pseudorandom carrier signs.
    for (v_idx, pos) in mesh.positions.iter_mut().enumerate() {
        for (axis, coord) in pos.iter_mut().enumerate() {
            let k = (v_idx * 3 + axis) as u64;
            let bit_idx = (k as usize) % WATERMARK_TOTAL_BITS;
            let carrier_sign = basis_sign(asset_hash, k);
            let bit_sign = if bits[bit_idx] { 1.0_f32 } else { -1.0_f32 };
            *coord += carrier_sign * bit_sign * eps;
        }
    }

    // Also apply imperceptible UV channel micro-shifts tied to `watermark_seed`.
    let uv_eps = eps * 0.25;
    for (uv_idx, uv) in mesh.uvs.iter_mut().enumerate() {
        let sign_u = uv_sign(&patch.watermark_seed, (uv_idx as u64) * 2);
        let sign_v = uv_sign(&patch.watermark_seed, (uv_idx as u64) * 2 + 1);
        uv[0] += sign_u * uv_eps;
        uv[1] += sign_v * uv_eps;
    }

    Ok(())
}

/// Forensic watermark extractor: recovers the embedded 128-bit `watermark_id` from a ripped
/// GPU vertex buffer by correlating displacements against the creator's base mesh.
pub fn extract_watermark(
    base_positions: &[[f32; 3]],
    ripped_positions: &[[f32; 3]],
    asset_hash: &[u8; 32],
) -> Result<ExtractedWatermark, AssetError> {
    if base_positions.len() != ripped_positions.len() {
        return Err(AssetError::VertexCountMismatch {
            base_count: base_positions.len(),
            ripped_count: ripped_positions.len(),
        });
    }
    let total_coords = base_positions.len() * 3;
    if total_coords < WATERMARK_TOTAL_BITS {
        return Err(AssetError::MeshTooSmallForWatermark {
            vertex_count: base_positions.len(),
            required_bits: WATERMARK_TOTAL_BITS,
        });
    }

    let mut sums = [0.0_f64; WATERMARK_TOTAL_BITS];
    let mut counts = [0u64; WATERMARK_TOTAL_BITS];
    let mut max_vertex_displacement = 0.0_f32;

    for (v_idx, (base, ripped)) in base_positions.iter().zip(ripped_positions.iter()).enumerate() {
        let dx = ripped[0] - base[0];
        let dy = ripped[1] - base[1];
        let dz = ripped[2] - base[2];
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        if dist > max_vertex_displacement {
            max_vertex_displacement = dist;
        }

        let deltas = [dx, dy, dz];
        for (axis, delta) in deltas.into_iter().enumerate() {
            let k = (v_idx * 3 + axis) as u64;
            let bit_idx = (k as usize) % WATERMARK_TOTAL_BITS;
            let carrier_sign = basis_sign(asset_hash, k) as f64;
            sums[bit_idx] += carrier_sign * (delta as f64);
            counts[bit_idx] += 1;
        }
    }

    let mut recovered_bits = [false; WATERMARK_TOTAL_BITS];
    let mut abs_corr_sum = 0.0_f64;
    for j in 0..WATERMARK_TOTAL_BITS {
        let mean_corr = sums[j] / (counts[j] as f64);
        recovered_bits[j] = mean_corr >= 0.0;
        abs_corr_sum += mean_corr.abs();
    }

    let (watermark_id, embedded_crc) = decode_payload_bits(&recovered_bits);
    let expected_crc = crc16_ccitt(&watermark_id.to_le_bytes());
    if embedded_crc != expected_crc {
        return Err(AssetError::WatermarkCorrupted {
            expected_crc,
            actual_crc: embedded_crc,
        });
    }

    Ok(ExtractedWatermark {
        watermark_id,
        mean_bit_confidence: (abs_corr_sum / WATERMARK_TOTAL_BITS as f64) as f32,
        max_vertex_displacement,
    })
}

fn encode_payload_bits(watermark_id: u128) -> [bool; WATERMARK_TOTAL_BITS] {
    let id_bytes = watermark_id.to_le_bytes();
    let crc = crc16_ccitt(&id_bytes).to_le_bytes();
    let mut payload = [0u8; 18];
    payload[0..16].copy_from_slice(&id_bytes);
    payload[16..18].copy_from_slice(&crc);

    let mut bits = [false; WATERMARK_TOTAL_BITS];
    for (byte_idx, byte) in payload.iter().enumerate() {
        for bit_in_byte in 0..8 {
            bits[byte_idx * 8 + bit_in_byte] = ((byte >> bit_in_byte) & 1) == 1;
        }
    }
    bits
}

fn decode_payload_bits(bits: &[bool; WATERMARK_TOTAL_BITS]) -> (u128, u16) {
    let mut payload = [0u8; 18];
    for (byte_idx, byte) in payload.iter_mut().enumerate() {
        let mut acc = 0u8;
        for bit_in_byte in 0..8 {
            if bits[byte_idx * 8 + bit_in_byte] {
                acc |= 1u8 << bit_in_byte;
            }
        }
        *byte = acc;
    }
    let mut id_bytes = [0u8; 16];
    id_bytes.copy_from_slice(&payload[0..16]);
    let crc = u16::from_le_bytes([payload[16], payload[17]]);
    (u128::from_le_bytes(id_bytes), crc)
}

fn basis_sign(asset_hash: &[u8; 32], coord_index: u64) -> f32 {
    // Fast keyed splitmix64 derived from asset_hash + coord_index for O(1) carrier generation.
    let k0 = u64::from_le_bytes(asset_hash[0..8].try_into().unwrap());
    let k1 = u64::from_le_bytes(asset_hash[8..16].try_into().unwrap());
    let domain_tag = u64::from_le_bytes(WATERMARK_BASIS_DOMAIN[0..8].try_into().unwrap());
    let mut x = coord_index
        .wrapping_add(k0)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ k1
        ^ domain_tag;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    if (x & 1) == 0 {
        1.0_f32
    } else {
        -1.0_f32
    }
}

fn uv_sign(seed: &[u8; 32], idx: u64) -> f32 {
    let k0 = u64::from_le_bytes(seed[0..8].try_into().unwrap());
    let domain_tag = u64::from_le_bytes(WATERMARK_UV_DOMAIN[0..8].try_into().unwrap());
    let mut x = idx
        .wrapping_add(k0)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ domain_tag;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 31;
    if (x & 1) == 0 {
        1.0_f32
    } else {
        -1.0_f32
    }
}

fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc = 0xFFFF_u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}
