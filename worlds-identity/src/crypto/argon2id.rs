//! Pure-Rust Argon2id (RFC 9106) memory-hard key derivation function.
//!
//! Used to derive the XChaCha20-Poly1305 vault encryption key from a user's
//! passphrase, resisting offline brute-force attacks.

use crate::crypto::blake2b::{blake2b_long, Blake2b};

const ARGON2_VERSION: u32 = 0x13;
const ARGON2ID_TYPE: u32 = 2;
const SYNC_POINTS: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Argon2idParams {
    /// Memory cost in KiB (e.g., 65536 = 64 MiB for production).
    pub memory_kib: u32,
    /// Number of iterations (time cost, >= 1).
    pub iterations: u32,
    /// Parallelism (lanes, >= 1).
    pub parallelism: u32,
}

impl Argon2idParams {
    /// Production recommendation (RFC 9106 / OWASP): 64 MiB, 3 iterations, 4 lanes.
    pub const PRODUCTION: Self = Self {
        memory_kib: 65_536,
        iterations: 3,
        parallelism: 4,
    };

    /// Lightweight parameters strictly for fast unit/integration tests.
    pub const TEST_FAST: Self = Self {
        memory_kib: 256,
        iterations: 2,
        parallelism: 1,
    };

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.parallelism == 0 {
            return Err("argon2id parallelism must be >= 1");
        }
        if self.iterations == 0 {
            return Err("argon2id iterations must be >= 1");
        }
        if self.memory_kib < 8 * self.parallelism {
            return Err("argon2id memory_kib must be >= 8 * parallelism");
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Block {
    v: [u64; 128],
}

impl Block {
    fn zero() -> Self {
        Self { v: [0u64; 128] }
    }

    fn from_bytes(bytes: &[u8]) -> Self {
        let mut v = [0u64; 128];
        for i in 0..128 {
            v[i] = u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap());
        }
        Self { v }
    }

    fn to_bytes(&self) -> [u8; 1024] {
        let mut out = [0u8; 1024];
        for i in 0..128 {
            out[i * 8..i * 8 + 8].copy_from_slice(&self.v[i].to_le_bytes());
        }
        out
    }

    fn xor_with(&mut self, other: &Block) {
        for i in 0..128 {
            self.v[i] ^= other.v[i];
        }
    }
}

#[inline]
fn f_bla_mka(x: u64, y: u64) -> u64 {
    let xy = (x & 0xFFFF_FFFF).wrapping_mul(y & 0xFFFF_FFFF);
    x.wrapping_add(y).wrapping_add(xy.wrapping_shl(1))
}

#[inline]
fn g_argon2(a: &mut u64, b: &mut u64, c: &mut u64, d: &mut u64) {
    *a = f_bla_mka(*a, *b);
    *d = (*d ^ *a).rotate_right(32);
    *c = f_bla_mka(*c, *d);
    *b = (*b ^ *c).rotate_right(24);
    *a = f_bla_mka(*a, *b);
    *d = (*d ^ *a).rotate_right(16);
    *c = f_bla_mka(*c, *d);
    *b = (*b ^ *c).rotate_right(63);
}

fn permute_p(v: &mut [u64; 16]) {
    let mut a = v[0];
    let mut b = v[1];
    let mut c = v[2];
    let mut d = v[3];
    let mut e = v[4];
    let mut f = v[5];
    let mut g = v[6];
    let mut h = v[7];
    let mut i = v[8];
    let mut j = v[9];
    let mut k = v[10];
    let mut l = v[11];
    let mut m = v[12];
    let mut n = v[13];
    let mut o = v[14];
    let mut p = v[15];

    g_argon2(&mut a, &mut e, &mut i, &mut m);
    g_argon2(&mut b, &mut f, &mut j, &mut n);
    g_argon2(&mut c, &mut g, &mut k, &mut o);
    g_argon2(&mut d, &mut h, &mut l, &mut p);

    g_argon2(&mut a, &mut f, &mut k, &mut p);
    g_argon2(&mut b, &mut g, &mut l, &mut m);
    g_argon2(&mut c, &mut h, &mut i, &mut n);
    g_argon2(&mut d, &mut e, &mut j, &mut o);

    *v = [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p];
}

fn compress_block(x: &Block, y: &Block) -> Block {
    let mut r = Block::zero();
    for i in 0..128 {
        r.v[i] = x.v[i] ^ y.v[i];
    }
    let mut z = r.clone();

    // Row-wise P
    for row in 0..8 {
        let base = row * 16;
        let mut s: [u64; 16] = z.v[base..base + 16].try_into().unwrap();
        permute_p(&mut s);
        z.v[base..base + 16].copy_from_slice(&s);
    }

    // Column-wise P
    for col in 0..8 {
        let mut s = [0u64; 16];
        for row in 0..8 {
            s[row * 2] = z.v[row * 16 + col * 2];
            s[row * 2 + 1] = z.v[row * 16 + col * 2 + 1];
        }
        permute_p(&mut s);
        for row in 0..8 {
            z.v[row * 16 + col * 2] = s[row * 2];
            z.v[row * 16 + col * 2 + 1] = s[row * 2 + 1];
        }
    }

    for i in 0..128 {
        z.v[i] ^= r.v[i];
    }
    z
}

fn index_alpha(
    pass: u32,
    slice: u32,
    index: u32,
    lane_length: u32,
    segment_length: u32,
    same_lane: bool,
    pseudo_rand: u32,
) -> u32 {
    let ref_area_size = if pass == 0 {
        if slice == 0 {
            index - 1
        } else if same_lane {
            slice * segment_length + index - 1
        } else {
            slice * segment_length - if index == 0 { 1 } else { 0 }
        }
    } else if same_lane {
        lane_length - segment_length + index - 1
    } else {
        lane_length - segment_length - if index == 0 { 1 } else { 0 }
    };

    let mut rel_pos = pseudo_rand as u64;
    rel_pos = (rel_pos * rel_pos) >> 32;
    rel_pos = (ref_area_size as u64) - 1 - (((ref_area_size as u64) * rel_pos) >> 32);

    let start_pos = if pass != 0 && slice != SYNC_POINTS - 1 {
        (slice + 1) * segment_length
    } else {
        0
    };

    ((start_pos as u64 + rel_pos) % (lane_length as u64)) as u32
}

/// Derive a key of `out_len` bytes using Argon2id (RFC 9106).
pub fn argon2id_derive(
    password: &[u8],
    salt: &[u8],
    secret: &[u8],
    ad: &[u8],
    params: Argon2idParams,
    out_len: usize,
) -> Result<Vec<u8>, &'static str> {
    params.validate()?;
    if out_len < 4 {
        return Err("argon2id output length must be >= 4");
    }

    let p = params.parallelism;
    let m_prime = 4 * p * (params.memory_kib / (4 * p));
    let q = m_prime / p;
    let segment_length = q / SYNC_POINTS;

    // Step 1: H_0 = BLAKE2b-512(...)
    let mut h0_hasher = Blake2b::new(64);
    h0_hasher.update(&p.to_le_bytes());
    h0_hasher.update(&(out_len as u32).to_le_bytes());
    h0_hasher.update(&params.memory_kib.to_le_bytes());
    h0_hasher.update(&params.iterations.to_le_bytes());
    h0_hasher.update(&ARGON2_VERSION.to_le_bytes());
    h0_hasher.update(&ARGON2ID_TYPE.to_le_bytes());
    h0_hasher.update(&(password.len() as u32).to_le_bytes());
    h0_hasher.update(password);
    h0_hasher.update(&(salt.len() as u32).to_le_bytes());
    h0_hasher.update(salt);
    h0_hasher.update(&(secret.len() as u32).to_le_bytes());
    h0_hasher.update(secret);
    h0_hasher.update(&(ad.len() as u32).to_le_bytes());
    h0_hasher.update(ad);
    let h0 = h0_hasher.finalize();

    // Allocate memory blocks: p lanes x q blocks
    let mut memory = vec![Block::zero(); (p * q) as usize];

    // Step 2: Fill first two blocks of each lane
    for lane in 0..p {
        for block_idx in 0..2u32 {
            let mut input = Vec::with_capacity(72);
            input.extend_from_slice(&h0);
            input.extend_from_slice(&block_idx.to_le_bytes());
            input.extend_from_slice(&lane.to_le_bytes());
            let bytes = blake2b_long(&input, 1024);
            memory[(lane * q + block_idx) as usize] = Block::from_bytes(&bytes);
        }
    }

    // Step 3: Iterative memory filling
    for pass in 0..params.iterations {
        for slice in 0..SYNC_POINTS {
            for lane in 0..p {
                let data_independent = pass == 0 && slice < 2;
                let mut address_block = Block::zero();
                let mut input_block = Block::zero();
                let zero_block = Block::zero();

                if data_independent {
                    input_block.v[0] = pass as u64;
                    input_block.v[1] = lane as u64;
                    input_block.v[2] = slice as u64;
                    input_block.v[3] = m_prime as u64;
                    input_block.v[4] = params.iterations as u64;
                    input_block.v[5] = ARGON2ID_TYPE as u64;
                }

                let start_idx = if pass == 0 && slice == 0 { 2 } else { 0 };
                for idx in start_idx..segment_length {
                    let cur_col = slice * segment_length + idx;
                    let prev_col = if cur_col == 0 { q - 1 } else { cur_col - 1 };

                    let (j1, j2) = if data_independent {
                        if idx % 128 == 0 || (pass == 0 && slice == 0 && idx == 2) {
                            // Ensure address block is generated for the first counter
                            let needed_counter = (idx / 128) as u64 + 1;
                            if input_block.v[6] != needed_counter {
                                input_block.v[6] = needed_counter;
                                let tmp = compress_block(&zero_block, &input_block);
                                address_block = compress_block(&zero_block, &tmp);
                            }
                        }
                        let val = address_block.v[(idx % 128) as usize];
                        (val as u32, (val >> 32) as u32)
                    } else {
                        let prev = &memory[(lane * q + prev_col) as usize];
                        let val = prev.v[0];
                        (val as u32, (val >> 32) as u32)
                    };

                    let ref_lane = if pass == 0 && slice == 0 {
                        lane
                    } else {
                        j2 % p
                    };
                    let ref_col = index_alpha(
                        pass,
                        slice,
                        idx,
                        q,
                        segment_length,
                        ref_lane == lane,
                        j1,
                    );

                    let prev_block = &memory[(lane * q + prev_col) as usize];
                    let ref_block = &memory[(ref_lane * q + ref_col) as usize];
                    let mut new_block = compress_block(prev_block, ref_block);
                    if pass > 0 {
                        new_block.xor_with(&memory[(lane * q + cur_col) as usize]);
                    }
                    memory[(lane * q + cur_col) as usize] = new_block;
                }
            }
        }
    }

    // Step 4: Final block C = XOR of last block of each lane
    let mut final_block = memory[(q - 1) as usize].clone();
    for lane in 1..p {
        final_block.xor_with(&memory[(lane * q + q - 1) as usize]);
    }

    Ok(blake2b_long(&final_block.to_bytes(), out_len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::hex_encode;

    #[test]
    fn argon2id_rfc9106_section_5_3_vector() {
        // RFC 9106 Section 5.3 Argon2id test vector:
        // p=4, T=32, m=32, t=3, v=0x13, y=2
        // P = [0x01; 32], S = [0x02; 16], K = [0x03; 8], X = [0x04; 12]
        let password = [0x01u8; 32];
        let salt = [0x02u8; 16];
        let secret = [0x03u8; 8];
        let ad = [0x04u8; 12];
        let params = Argon2idParams {
            memory_kib: 32,
            iterations: 3,
            parallelism: 4,
        };
        let tag = argon2id_derive(&password, &salt, &secret, &ad, params, 32).unwrap();
        assert_eq!(
            hex_encode(&tag),
            "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659"
        );
    }
}
