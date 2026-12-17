//! Pure-Rust Ed25519 (RFC 8032) digital signatures and `did:key` encoding.
//!
//! Uses 51-bit limbs for field arithmetic mod p = 2^255 - 19 and exact
//! RFC 8032 scalar reduction mod L = 2^252 + 27742317777372353535851937790883648493.

use crate::crypto::sha2::{sha512, Sha512};
use crate::crypto::{base58btc_decode, base58btc_encode, ct_eq, zeroize_bytes};
use core::fmt;

/// Field element mod p = 2^255 - 19 represented as 5 51-bit limbs.
#[derive(Clone, Copy)]
struct Fe([u64; 5]);

const MASK51: u64 = (1u64 << 51) - 1;

impl Fe {
    const ZERO: Self = Self([0, 0, 0, 0, 0]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);

    // d = -121665 / 121666 mod p
    const D: Self = Self([
        929955233495203,
        466365720129213,
        1662059464998953,
        2033849074728123,
        1442794654840575,
    ]);

    // 2 * d mod p
    const D2: Self = Self([
        1859910466990425,
        932731440258426,
        1072319116312658,
        1815898335770999,
        633789495995903,
    ]);

    // sqrt(-1) = 2^((p-1)/4) mod p
    const SQRT_M1: Self = Self([
        1718705420411056,
        234908883556509,
        2233514472574048,
        2117202627021982,
        765476049583133,
    ]);

    fn from_bytes(bytes: &[u8; 32]) -> Self {
        let load8 =
            |off: usize| -> u64 { u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap()) };
        let t0 = load8(0);
        let t1 = load8(6) >> 3;
        let t2 = load8(12) >> 6;
        let t3 = load8(19) >> 1;
        let t4 = load8(24) >> 12;
        Self([
            t0 & MASK51,
            t1 & MASK51,
            t2 & MASK51,
            t3 & MASK51,
            t4 & MASK51,
        ])
    }

    fn reduce(mut self) -> Self {
        let mut c = self.0[0] >> 51;
        self.0[0] &= MASK51;
        self.0[1] += c;
        c = self.0[1] >> 51;
        self.0[1] &= MASK51;
        self.0[2] += c;
        c = self.0[2] >> 51;
        self.0[2] &= MASK51;
        self.0[3] += c;
        c = self.0[3] >> 51;
        self.0[3] &= MASK51;
        self.0[4] += c;
        c = self.0[4] >> 51;
        self.0[4] &= MASK51;
        self.0[0] += c * 19;
        c = self.0[0] >> 51;
        self.0[0] &= MASK51;
        self.0[1] += c;
        self
    }

    fn to_bytes(self) -> [u8; 32] {
        let mut h = self.reduce();
        // Canonical reduction mod p = 2^255 - 19
        let mut q = (h.0[0] + 19) >> 51;
        q = (h.0[1] + q) >> 51;
        q = (h.0[2] + q) >> 51;
        q = (h.0[3] + q) >> 51;
        q = (h.0[4] + q) >> 51;

        h.0[0] += 19 * q;
        let mut c = h.0[0] >> 51;
        h.0[0] &= MASK51;
        h.0[1] += c;
        c = h.0[1] >> 51;
        h.0[1] &= MASK51;
        h.0[2] += c;
        c = h.0[2] >> 51;
        h.0[2] &= MASK51;
        h.0[3] += c;
        c = h.0[3] >> 51;
        h.0[3] &= MASK51;
        h.0[4] += c;
        h.0[4] &= MASK51;

        let mut out = [0u8; 32];
        let w0 = h.0[0] | (h.0[1] << 51);
        let w1 = (h.0[1] >> 13) | (h.0[2] << 38);
        let w2 = (h.0[2] >> 26) | (h.0[3] << 25);
        let w3 = (h.0[3] >> 39) | (h.0[4] << 12);
        out[0..8].copy_from_slice(&w0.to_le_bytes());
        out[8..16].copy_from_slice(&w1.to_le_bytes());
        out[16..24].copy_from_slice(&w2.to_le_bytes());
        out[24..32].copy_from_slice(&w3.to_le_bytes());
        out
    }

    fn add(self, rhs: Self) -> Self {
        Self([
            self.0[0] + rhs.0[0],
            self.0[1] + rhs.0[1],
            self.0[2] + rhs.0[2],
            self.0[3] + rhs.0[3],
            self.0[4] + rhs.0[4],
        ])
        .reduce()
    }

    fn sub(self, rhs: Self) -> Self {
        let b = rhs.reduce();
        // Add 2p to keep limbs non-negative
        Self([
            self.0[0] + 0x000F_FFFF_FFFF_FFDA - b.0[0],
            self.0[1] + 0x000F_FFFF_FFFF_FFFE - b.0[1],
            self.0[2] + 0x000F_FFFF_FFFF_FFFE - b.0[2],
            self.0[3] + 0x000F_FFFF_FFFF_FFFE - b.0[3],
            self.0[4] + 0x000F_FFFF_FFFF_FFFE - b.0[4],
        ])
        .reduce()
    }

    fn neg(self) -> Self {
        Self::ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let a = self.reduce().0;
        let b = rhs.reduce().0;
        let a0 = a[0] as u128;
        let a1 = a[1] as u128;
        let a2 = a[2] as u128;
        let a3 = a[3] as u128;
        let a4 = a[4] as u128;
        let b0 = b[0] as u128;
        let b1 = b[1] as u128;
        let b2 = b[2] as u128;
        let b3 = b[3] as u128;
        let b4 = b[4] as u128;

        let b1_19 = b1 * 19;
        let b2_19 = b2 * 19;
        let b3_19 = b3 * 19;
        let b4_19 = b4 * 19;

        let mut t0 = a0 * b0 + a1 * b4_19 + a2 * b3_19 + a3 * b2_19 + a4 * b1_19;
        let mut t1 = a0 * b1 + a1 * b0 + a2 * b4_19 + a3 * b3_19 + a4 * b2_19;
        let mut t2 = a0 * b2 + a1 * b1 + a2 * b0 + a3 * b4_19 + a4 * b3_19;
        let mut t3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + a4 * b4_19;
        let mut t4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

        let mut c = t0 >> 51;
        t0 &= MASK51 as u128;
        t1 += c;
        c = t1 >> 51;
        t1 &= MASK51 as u128;
        t2 += c;
        c = t2 >> 51;
        t2 &= MASK51 as u128;
        t3 += c;
        c = t3 >> 51;
        t3 &= MASK51 as u128;
        t4 += c;
        c = t4 >> 51;
        t4 &= MASK51 as u128;
        t0 += c * 19;
        c = t0 >> 51;
        t0 &= MASK51 as u128;
        t1 += c;

        Self([t0 as u64, t1 as u64, t2 as u64, t3 as u64, t4 as u64])
    }

    fn sq(self) -> Self {
        self.mul(self)
    }

    fn pow_p_minus_2(self) -> Self {
        let t0 = self.sq();
        let t1 = t0.sq().sq();
        let t2 = self.mul(t1);
        let t3 = t0.mul(t2);
        let t4 = t3.sq();
        let t5 = t2.mul(t4);
        let mut t6 = t5;
        for _ in 0..5 {
            t6 = t6.sq();
        }
        let t7 = t6.mul(t5);
        let mut t8 = t7;
        for _ in 0..10 {
            t8 = t8.sq();
        }
        let t9 = t8.mul(t7);
        let mut t10 = t9;
        for _ in 0..20 {
            t10 = t10.sq();
        }
        let t11 = t10.mul(t9);
        let mut t12 = t11;
        for _ in 0..10 {
            t12 = t12.sq();
        }
        let t13 = t12.mul(t7);
        let mut t14 = t13;
        for _ in 0..50 {
            t14 = t14.sq();
        }
        let t15 = t14.mul(t13);
        let mut t16 = t15;
        for _ in 0..100 {
            t16 = t16.sq();
        }
        let t17 = t16.mul(t15);
        let mut t18 = t17;
        for _ in 0..50 {
            t18 = t18.sq();
        }
        let t19 = t18.mul(t13);
        let mut t20 = t19;
        for _ in 0..5 {
            t20 = t20.sq();
        }
        t20.mul(t3)
    }

    /// Compute self^((p - 5) / 8) for square root recovery.
    fn pow22523(self) -> Self {
        let mut t0 = self.sq();
        let mut t1 = t0.sq().sq();
        let mut t2 = self.mul(t1);
        t0 = t0.mul(t2);
        t0 = t0.sq();
        t0 = t2.mul(t0);
        t1 = t0;
        for _ in 0..5 {
            t1 = t1.sq();
        }
        t0 = t1.mul(t0);
        t1 = t0;
        for _ in 0..10 {
            t1 = t1.sq();
        }
        t1 = t1.mul(t0);
        t2 = t1;
        for _ in 0..20 {
            t2 = t2.sq();
        }
        t1 = t2.mul(t1);
        for _ in 0..10 {
            t1 = t1.sq();
        }
        t0 = t1.mul(t0);
        t1 = t0;
        for _ in 0..50 {
            t1 = t1.sq();
        }
        t1 = t1.mul(t0);
        t2 = t1;
        for _ in 0..100 {
            t2 = t2.sq();
        }
        t1 = t2.mul(t1);
        for _ in 0..50 {
            t1 = t1.sq();
        }
        t0 = t1.mul(t0);
        t0 = t0.sq().sq();
        self.mul(t0)
    }

    fn is_zero(self) -> bool {
        ct_eq(&self.to_bytes(), &[0u8; 32])
    }

    fn is_negative(self) -> bool {
        (self.to_bytes()[0] & 1) == 1
    }
}

/// Extended twisted Edwards point (X:Y:Z:T) where x = X/Z, y = Y/Z, xy = T/Z.
#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl Point {
    const IDENTITY: Self = Self {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    fn basepoint() -> Self {
        // B_y = 4/5 mod p, B_x > 0 (even)
        let mut by = [0u8; 32];
        // 4/5 mod (2^255-19) in little-endian:
        // 0x5866666666666666666666666666666666666666666666666666666666666666
        by[0] = 0x58;
        for b in &mut by[1..32] {
            *b = 0x66;
        }
        Self::decompress(&by).expect("valid Ed25519 basepoint")
    }

    fn add(self, other: Self) -> Self {
        let a = self.y.sub(self.x).mul(other.y.sub(other.x));
        let b = self.y.add(self.x).mul(other.y.add(other.x));
        let c = self.t.mul(Fe::D2).mul(other.t);
        let d = self.z.add(self.z).mul(other.z);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    fn double(self) -> Self {
        let a = self.x.sq();
        let b = self.y.sq();
        let c = self.z.sq();
        let c = c.add(c);
        let h = a.add(b);
        let e = h.sub(self.x.add(self.y).sq());
        let g = a.sub(b);
        let f = c.add(g);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    fn scalar_mul(self, scalar: &[u8; 32]) -> Self {
        let mut acc = Self::IDENTITY;
        let mut addend = self;
        for &byte in scalar.iter() {
            for bit in 0..8 {
                if (byte >> bit) & 1 == 1 {
                    acc = acc.add(addend);
                }
                addend = addend.double();
            }
        }
        acc
    }

    fn compress(self) -> [u8; 32] {
        let z_inv = self.z.pow_p_minus_2();
        let x = self.x.mul(z_inv);
        let y = self.y.mul(z_inv);
        let mut out = y.to_bytes();
        if x.is_negative() {
            out[31] |= 0x80;
        }
        out
    }

    fn decompress(bytes: &[u8; 32]) -> Option<Self> {
        let sign = (bytes[31] >> 7) & 1;
        let mut y_bytes = *bytes;
        y_bytes[31] &= 0x7f;

        // Check y < p = 2^255 - 19
        let p_bytes: [u8; 32] = [
            0xed, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0x7f,
        ];
        // Compare y_bytes >= p_bytes in big-endian order
        for i in (0..32).rev() {
            if y_bytes[i] < p_bytes[i] {
                break;
            }
            if y_bytes[i] > p_bytes[i] {
                return None;
            }
            if i == 0 {
                // y == p
                return None;
            }
        }

        let y = Fe::from_bytes(&y_bytes);
        let y2 = y.sq();
        let u = y2.sub(Fe::ONE);
        let v = Fe::D.mul(y2).add(Fe::ONE);

        // x = u * v^3 * (u * v^7)^((p-5)/8)
        let v3 = v.sq().mul(v);
        let v7 = v3.sq().mul(v);
        let mut x = u.mul(v3).mul(u.mul(v7).pow22523());

        let check = v.mul(x.sq());
        if !check.sub(u).is_zero() {
            if !check.add(u).is_zero() {
                return None;
            }
            x = x.mul(Fe::SQRT_M1);
            if !v.mul(x.sq()).sub(u).is_zero() {
                return None;
            }
        }

        if x.is_zero() && sign == 1 {
            return None;
        }
        if (x.is_negative() as u8) != sign {
            x = x.neg();
        }

        Some(Self {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }
}

/// Group order L = 2^252 + 27742317777372353535851937790883648493 (little-endian 32 bytes).
const L: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

fn is_canonical_scalar(s: &[u8; 32]) -> bool {
    for i in (0..32).rev() {
        if s[i] < L[i] {
            return true;
        }
        if s[i] > L[i] {
            return false;
        }
    }
    false
}

/// Reduce a 512-bit little-endian integer modulo L using schoolbook bit-by-bit division.
/// Used only on 64-byte hashes (h, r) during signing/verification; simple, exact, and auditable.
fn reduce_mod_l(input: &[u8; 64]) -> [u8; 32] {
    // Represent remainder as 33-byte little-endian integer (up to 2*L).
    let mut rem = [0u8; 33];
    for byte_idx in (0..64).rev() {
        let byte = input[byte_idx];
        for bit_idx in (0..8).rev() {
            // rem = (rem << 1) | bit
            let mut carry = (byte >> bit_idx) & 1;
            for r in rem.iter_mut() {
                let next_carry = *r >> 7;
                *r = (*r << 1) | carry;
                carry = next_carry;
            }
            // If rem >= L, rem -= L
            if ge_l(&rem) {
                sub_l(&mut rem);
            }
        }
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&rem[..32]);
    out
}

fn ge_l(rem: &[u8; 33]) -> bool {
    if rem[32] > 0 {
        return true;
    }
    for i in (0..32).rev() {
        if rem[i] > L[i] {
            return true;
        }
        if rem[i] < L[i] {
            return false;
        }
    }
    true
}

fn sub_l(rem: &mut [u8; 33]) {
    let mut borrow: u16 = 0;
    for i in 0..32 {
        let lhs = rem[i] as u16;
        let rhs = L[i] as u16 + borrow;
        if lhs >= rhs {
            rem[i] = (lhs - rhs) as u8;
            borrow = 0;
        } else {
            rem[i] = (lhs + 256 - rhs) as u8;
            borrow = 1;
        }
    }
    rem[32] = rem[32].wrapping_sub(borrow as u8);
}

/// Compute (a + b * c) mod L where a, b, c are 32-byte little-endian scalars.
fn scalar_mul_add(a: &[u8; 32], b: &[u8; 32], c: &[u8; 32]) -> [u8; 32] {
    let mut prod = [0u8; 64];
    for i in 0..32 {
        let mut carry: u32 = 0;
        for j in 0..32 {
            let v = prod[i + j] as u32 + (b[i] as u32) * (c[j] as u32) + carry;
            prod[i + j] = (v & 0xff) as u8;
            carry = v >> 8;
        }
        prod[i + 32] = prod[i + 32].wrapping_add(carry as u8);
    }
    // Add a into prod
    let mut carry: u16 = 0;
    for i in 0..32 {
        let v = prod[i] as u16 + a[i] as u16 + carry;
        prod[i] = (v & 0xff) as u8;
        carry = v >> 8;
    }
    for byte in prod.iter_mut().skip(32) {
        if carry == 0 {
            break;
        }
        let v = *byte as u16 + carry;
        *byte = (v & 0xff) as u8;
        carry = v >> 8;
    }
    reduce_mod_l(&prod)
}

/// Ed25519 keypair with zeroization on drop and redacted `Debug` output.
#[derive(Clone)]
pub struct Ed25519Keypair {
    seed: [u8; 32],
    public: [u8; 32],
}

impl Drop for Ed25519Keypair {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.seed);
    }
}

impl fmt::Debug for Ed25519Keypair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ed25519Keypair")
            .field("public", &crate::crypto::hex_encode(&self.public))
            .field("seed", &"<redacted>")
            .finish()
    }
}

impl Ed25519Keypair {
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let h = sha512(&seed);
        let mut a = [0u8; 32];
        a.copy_from_slice(&h[..32]);
        a[0] &= 248;
        a[31] &= 127;
        a[31] |= 64;
        let public = Point::basepoint().scalar_mul(&a).compress();
        Self { seed, public }
    }

    pub fn generate() -> Result<Self, String> {
        let seed = crate::crypto::rng::random_bytes::<32>()?;
        Ok(Self::from_seed(seed))
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.public
    }

    /// Expose the raw 32-byte seed ONLY for sealing into an encrypted vault.
    pub(crate) fn seed_bytes(&self) -> &[u8; 32] {
        &self.seed
    }

    /// Format this public key as a W3C `did:key` (`did:key:z6Mk...`) using
    /// multicodec prefix `0xed 0x01` (ed25519-pub).
    pub fn to_did_key(&self) -> String {
        pubkey_to_did_key(&self.public)
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        let h = sha512(&self.seed);
        let mut a = [0u8; 32];
        a.copy_from_slice(&h[..32]);
        a[0] &= 248;
        a[31] &= 127;
        a[31] |= 64;
        let prefix = &h[32..64];

        let mut r_hasher = Sha512::new();
        r_hasher.update(prefix);
        r_hasher.update(message);
        let r = reduce_mod_l(&r_hasher.finalize());
        let big_r = Point::basepoint().scalar_mul(&r).compress();

        let mut k_hasher = Sha512::new();
        k_hasher.update(&big_r);
        k_hasher.update(&self.public);
        k_hasher.update(message);
        let k = reduce_mod_l(&k_hasher.finalize());

        let s = scalar_mul_add(&r, &k, &a);

        let mut sig = [0u8; 64];
        sig[..32].copy_from_slice(&big_r);
        sig[32..64].copy_from_slice(&s);
        sig
    }
}

/// Verify an Ed25519 signature (RFC 8032).
pub fn ed25519_verify(public_key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let a_point = match Point::decompress(public_key) {
        Some(p) => p,
        None => return false,
    };
    let r_bytes: [u8; 32] = signature[..32].try_into().unwrap();
    let s_bytes: [u8; 32] = signature[32..64].try_into().unwrap();

    if !is_canonical_scalar(&s_bytes) {
        return false;
    }
    let r_point = match Point::decompress(&r_bytes) {
        Some(p) => p,
        None => return false,
    };

    let mut k_hasher = Sha512::new();
    k_hasher.update(&r_bytes);
    k_hasher.update(public_key);
    k_hasher.update(message);
    let k = reduce_mod_l(&k_hasher.finalize());

    let lhs = Point::basepoint().scalar_mul(&s_bytes);
    let rhs = r_point.add(a_point.scalar_mul(&k));
    ct_eq(&lhs.compress(), &rhs.compress())
}

/// Encode an Ed25519 public key as `did:key:z6Mk...`.
pub fn pubkey_to_did_key(public_key: &[u8; 32]) -> String {
    let mut prefixed = [0u8; 34];
    prefixed[0] = 0xed;
    prefixed[1] = 0x01;
    prefixed[2..34].copy_from_slice(public_key);
    format!("did:key:z{}", base58btc_encode(&prefixed))
}

/// Decode a `did:key:z6Mk...` string back into a 32-byte Ed25519 public key.
pub fn did_key_to_pubkey(did: &str) -> Result<[u8; 32], String> {
    let rest = did
        .strip_prefix("did:key:z")
        .ok_or_else(|| "DID must start with 'did:key:z'".to_string())?;
    let bytes = base58btc_decode(rest)?;
    if bytes.len() != 34 || bytes[0] != 0xed || bytes[1] != 0x01 {
        return Err("DID is not a valid Ed25519 did:key".to_string());
    }
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&bytes[2..34]);
    Ok(pubkey)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{hex_decode, hex_encode};

    #[test]
    fn ed25519_rfc8032_test_vector_1_empty_message() {
        let seed: [u8; 32] =
            hex_decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .unwrap()
                .try_into()
                .unwrap();
        let kp = Ed25519Keypair::from_seed(seed);
        assert_eq!(
            hex_encode(&kp.public_key()),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        let sig = kp.sign(b"");
        assert_eq!(
            hex_encode(&sig),
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        );
        assert!(ed25519_verify(&kp.public_key(), b"", &sig));
        assert!(!ed25519_verify(&kp.public_key(), b"x", &sig));
    }

    #[test]
    fn ed25519_rfc8032_test_vector_2_one_byte() {
        let seed: [u8; 32] =
            hex_decode("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb")
                .unwrap()
                .try_into()
                .unwrap();
        let kp = Ed25519Keypair::from_seed(seed);
        assert_eq!(
            hex_encode(&kp.public_key()),
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
        );
        let sig = kp.sign(&[0x72]);
        assert_eq!(
            hex_encode(&sig),
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
        );
        assert!(ed25519_verify(&kp.public_key(), &[0x72], &sig));
    }

    #[test]
    fn did_key_roundtrip() {
        let seed = [0x42u8; 32];
        let kp = Ed25519Keypair::from_seed(seed);
        let did = kp.to_did_key();
        assert!(did.starts_with("did:key:z6Mk"));
        let decoded = did_key_to_pubkey(&did).unwrap();
        assert_eq!(decoded, kp.public_key());
    }
}
