//! Cryptographic primitives for Linkpoint Worlds:
//! - Genuine RFC 8032 Ed25519 key generation, signing, and verification (pure Rust, zero deps)
//! - OS CSPRNG for random `world_seed`, `TopicId`, and Ed25519 secret keys
//! - RFC 4648 base64url (unpadded) and lowercase hex codecs

use std::fmt;

/// 32-byte Ed25519 public key (also serves as iroh Endpoint ID / world owner key).
pub type PublicKey = [u8; 32];
/// 32-byte Ed25519 secret seed.
pub type SecretKey = [u8; 32];
/// 64-byte Ed25519 signature.
pub type Signature = [u8; 64];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keypair {
    pub secret: SecretKey,
    pub public: PublicKey,
}

impl Keypair {
    pub fn generate() -> Self {
        let mut secret = [0u8; 32];
        fill_random_bytes(&mut secret);
        Self::from_secret(secret)
    }

    pub fn from_secret(secret: SecretKey) -> Self {
        let public = ed25519_public_key(&secret);
        Self { secret, public }
    }

    pub fn sign(&self, message: &[u8]) -> Signature {
        ed25519_sign(&self.secret, &self.public, message)
    }

    pub fn public_hex(&self) -> String {
        hex_encode(&self.public)
    }

    pub fn fingerprint(&self) -> String {
        hex_encode(&self.public[..8])
    }
}

pub fn verify_signature(public_key: &PublicKey, message: &[u8], signature: &Signature) -> bool {
    ed25519_verify(public_key, message, signature)
}

/// Fill a byte buffer from the operating system's CSPRNG.
pub fn fill_random_bytes(dest: &mut [u8]) {
    #[cfg(unix)]
    {
        use std::fs::File;
        use std::io::Read;
        if let Ok(mut f) = File::open("/dev/urandom") {
            if f.read_exact(dest).is_ok() {
                return;
            }
        }
    }
    fill_random_bytes_fallback(dest);
}

fn fill_random_bytes_fallback(dest: &mut [u8]) {
    // Fallback mixing time, monotonic counter, pid, and stack address through SHA-512
    // when /dev/urandom is unavailable (e.g., on Windows).
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static FALLBACK_SEQ: AtomicU64 = AtomicU64::new(1);

    let mut seed_input = Vec::with_capacity(64);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = FALLBACK_SEQ.fetch_add(1, Ordering::Relaxed);
    seed_input.extend_from_slice(&nanos.to_le_bytes());
    seed_input.extend_from_slice(&seq.to_le_bytes());
    seed_input.extend_from_slice(&std::process::id().to_le_bytes());
    let addr = dest.as_ptr() as usize;
    seed_input.extend_from_slice(&addr.to_le_bytes());
    let mut counter: u64 = 0;
    let mut offset = 0;
    while offset < dest.len() {
        let mut block_in = seed_input.clone();
        block_in.extend_from_slice(&counter.to_le_bytes());
        let digest = sha512(&block_in);
        let take = (dest.len() - offset).min(digest.len());
        dest[offset..offset + take].copy_from_slice(&digest[..take]);
        offset += take;
        counter += 1;
    }
}

pub fn random_u64() -> u64 {
    let mut buf = [0u8; 8];
    fill_random_bytes(&mut buf);
    u64::from_le_bytes(buf)
}

pub fn random_bytes_32() -> [u8; 32] {
    let mut buf = [0u8; 32];
    fill_random_bytes(&mut buf);
    buf
}

// ---------------------------------------------------------------------------
// Hex codec
// ---------------------------------------------------------------------------

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(pub String);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for DecodeError {}

pub fn hex_decode(s: &str) -> Result<Vec<u8>, DecodeError> {
    if !s.len().is_multiple_of(2) {
        return Err(DecodeError("odd hex length".into()));
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, DecodeError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(DecodeError(format!("invalid hex char: {}", b as char))),
    }
}

// ---------------------------------------------------------------------------
// Base64url (RFC 4648 §5, unpadded)
// ---------------------------------------------------------------------------

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(B64URL[((n >> 18) & 63) as usize] as char);
        out.push(B64URL[((n >> 12) & 63) as usize] as char);
        out.push(B64URL[((n >> 6) & 63) as usize] as char);
        out.push(B64URL[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(B64URL[((n >> 18) & 63) as usize] as char);
        out.push(B64URL[((n >> 12) & 63) as usize] as char);
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(B64URL[((n >> 18) & 63) as usize] as char);
        out.push(B64URL[((n >> 12) & 63) as usize] as char);
        out.push(B64URL[((n >> 6) & 63) as usize] as char);
    }
    out
}

pub fn base64url_decode(input: &str) -> Result<Vec<u8>, DecodeError> {
    let trimmed = input.trim_end_matches('=');
    let bytes = trimmed.as_bytes();
    if bytes.len() % 4 == 1 {
        return Err(DecodeError("invalid base64url length".into()));
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let a = b64_val(bytes[i])? as u32;
        let b = b64_val(bytes[i + 1])? as u32;
        let c = b64_val(bytes[i + 2])? as u32;
        let d = b64_val(bytes[i + 3])? as u32;
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push((n >> 16) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    let rem = bytes.len() - i;
    if rem == 2 {
        let a = b64_val(bytes[i])? as u32;
        let b = b64_val(bytes[i + 1])? as u32;
        let n = (a << 18) | (b << 12);
        out.push((n >> 16) as u8);
    } else if rem == 3 {
        let a = b64_val(bytes[i])? as u32;
        let b = b64_val(bytes[i + 1])? as u32;
        let c = b64_val(bytes[i + 2])? as u32;
        let n = (a << 18) | (b << 12) | (c << 6);
        out.push((n >> 16) as u8);
        out.push(((n >> 8) & 0xff) as u8);
    }
    Ok(out)
}

fn b64_val(b: u8) -> Result<u8, DecodeError> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'-' | b'+' => Ok(62),
        b'_' | b'/' => Ok(63),
        _ => Err(DecodeError(format!("invalid base64url byte: {}", b))),
    }
}

// ---------------------------------------------------------------------------
// SHA-512 (FIPS 180-4)
// ---------------------------------------------------------------------------

const SHA512_K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

pub fn sha512(data: &[u8]) -> [u8; 64] {
    let mut h: [u64; 8] = [
        0x6a09e667f3bcc908,
        0xbb67ae8584caa73b,
        0x3c6ef372fe94f82b,
        0xa54ff53a5f1d36f1,
        0x510e527fade682d1,
        0x9b05688c2b3e6c1f,
        0x1f83d9abfb41bd6b,
        0x5be0cd19137e2179,
    ];

    let bit_len = (data.len() as u128) * 8;
    let mut padded = Vec::with_capacity((data.len() + 17).div_ceil(128) * 128);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 128) != 112 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<128>().0 {
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = u64::from_be_bytes(block[i * 8..(i + 1) * 8].try_into().unwrap());
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA512_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 64];
    for (i, word) in h.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// RFC 8032 Ed25519 (TweetNaCl 16-limb field arithmetic)
// ---------------------------------------------------------------------------

type Gf = [i64; 16];

const GF0: Gf = [0; 16];
const GF1: Gf = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

const D: Gf = [
    0x78a3, 0x1359, 0x4dca, 0x75eb, 0xd8ab, 0x4141, 0x0a4d, 0x0070, 0xe898, 0x7779, 0x4079, 0x8cc7,
    0xfe73, 0x2b6f, 0x6cee, 0x5203,
];
const D2: Gf = [
    0xf159, 0x26b2, 0x9b94, 0xebd6, 0xb156, 0x8283, 0x149a, 0x00e0, 0xd130, 0xeef3, 0x80f2, 0x198e,
    0xfce7, 0x56df, 0xd9dc, 0x2406,
];
const X_BASE: Gf = [
    0xd51a, 0x8f25, 0x2d60, 0xc956, 0xa7b2, 0x9525, 0xc760, 0x692c, 0xdc5c, 0xfdd6, 0xe231, 0xc0a4,
    0x53fe, 0xcd6e, 0x36d3, 0x2169,
];
const Y_BASE: Gf = [
    0x6658, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666, 0x6666,
    0x6666, 0x6666, 0x6666, 0x6666,
];
const I_SQRT: Gf = [
    0xa0b0, 0x4a0e, 0x1b27, 0xc4ee, 0xe478, 0xad2f, 0x1806, 0x2f43, 0xd7a7, 0x3dfb, 0x0099, 0x2b4d,
    0xdf0b, 0x4fc1, 0x2480, 0x2b83,
];

fn car25519(o: &mut Gf) {
    for i in 0..16 {
        o[i] += 1 << 16;
        let c = o[i] >> 16;
        if i < 15 {
            o[i + 1] += c - 1;
        } else {
            o[0] += 38 * (c - 1);
        }
        o[i] -= c << 16;
    }
}

fn sel25519(p: &mut Gf, q: &mut Gf, b: i64) {
    let c = !(b - 1);
    for i in 0..16 {
        let t = c & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

fn pack25519(n: &Gf) -> [u8; 32] {
    let mut t = *n;
    car25519(&mut t);
    car25519(&mut t);
    car25519(&mut t);
    let mut m = [0i64; 16];
    for _ in 0..2 {
        m[0] = t[0] - 0xffed;
        for i in 1..15 {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        let b = (m[15] >> 16) & 1;
        m[14] &= 0xffff;
        sel25519(&mut t, &mut m, 1 - b);
    }
    let mut o = [0u8; 32];
    for i in 0..16 {
        o[2 * i] = (t[i] & 0xff) as u8;
        o[2 * i + 1] = ((t[i] >> 8) & 0xff) as u8;
    }
    o
}

fn neq25519(a: &Gf, b: &Gf) -> bool {
    let c = pack25519(a);
    let d = pack25519(b);
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= c[i] ^ d[i];
    }
    diff != 0
}

fn par25519(a: &Gf) -> u8 {
    pack25519(a)[0] & 1
}

fn unpack25519(n: &[u8; 32]) -> Gf {
    let mut o = GF0;
    for i in 0..16 {
        o[i] = (n[2 * i] as i64) + ((n[2 * i + 1] as i64) << 8);
    }
    o[15] &= 0x7fff;
    o
}

fn gf_add(a: &Gf, b: &Gf) -> Gf {
    let mut o = GF0;
    for i in 0..16 {
        o[i] = a[i] + b[i];
    }
    o
}

fn gf_sub(a: &Gf, b: &Gf) -> Gf {
    let mut o = GF0;
    for i in 0..16 {
        o[i] = a[i] - b[i];
    }
    o
}

fn gf_mul(a: &Gf, b: &Gf) -> Gf {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut o = GF0;
    o.copy_from_slice(&t[..16]);
    car25519(&mut o);
    car25519(&mut o);
    o
}

fn gf_sq(a: &Gf) -> Gf {
    gf_mul(a, a)
}

fn inv25519(i: &Gf) -> Gf {
    let mut c = *i;
    for a in (0..=253).rev() {
        c = gf_sq(&c);
        if a != 2 && a != 4 {
            c = gf_mul(&c, i);
        }
    }
    c
}

fn pow2523(i: &Gf) -> Gf {
    let mut c = *i;
    for a in (0..=250).rev() {
        c = gf_sq(&c);
        if a != 1 {
            c = gf_mul(&c, i);
        }
    }
    c
}

type Point = [Gf; 4];

fn point_add(p: &mut Point, q: &Point) {
    let a = gf_sub(&p[1], &p[0]);
    let t = gf_sub(&q[1], &q[0]);
    let a = gf_mul(&a, &t);
    let b = gf_add(&p[0], &p[1]);
    let t = gf_add(&q[0], &q[1]);
    let b = gf_mul(&b, &t);
    let c = gf_mul(&p[3], &q[3]);
    let c = gf_mul(&c, &D2);
    let d = gf_mul(&p[2], &q[2]);
    let d = gf_add(&d, &d);
    let e = gf_sub(&b, &a);
    let f = gf_sub(&d, &c);
    let g = gf_add(&d, &c);
    let h = gf_add(&b, &a);

    p[0] = gf_mul(&e, &f);
    p[1] = gf_mul(&h, &g);
    p[2] = gf_mul(&g, &f);
    p[3] = gf_mul(&e, &h);
}

fn cswap(p: &mut Point, q: &mut Point, b: i64) {
    for i in 0..4 {
        sel25519(&mut p[i], &mut q[i], b);
    }
}

fn pack_point(p: &Point) -> [u8; 32] {
    let zi = inv25519(&p[2]);
    let tx = gf_mul(&p[0], &zi);
    let ty = gf_mul(&p[1], &zi);
    let mut r = pack25519(&ty);
    r[31] ^= par25519(&tx) << 7;
    r
}

fn scalarmult(q: &Point, s: &[u8; 32]) -> Point {
    let mut p: Point = [GF0, GF1, GF1, GF0];
    let mut q_work = *q;
    for i in (0..=255).rev() {
        let b = ((s[i / 8] >> (i & 7)) & 1) as i64;
        cswap(&mut p, &mut q_work, b);
        point_add(&mut q_work, &p);
        let p_copy = p;
        point_add(&mut p, &p_copy);
        cswap(&mut p, &mut q_work, b);
    }
    p
}

fn scalarbase(s: &[u8; 32]) -> Point {
    let q: Point = [X_BASE, Y_BASE, GF1, gf_mul(&X_BASE, &Y_BASE)];
    scalarmult(&q, s)
}

fn unpackneg(p: &[u8; 32]) -> Option<Point> {
    let y = unpack25519(p);
    let num = gf_sub(&gf_sq(&y), &GF1);
    let den = gf_add(&gf_mul(&D, &gf_sq(&y)), &GF1);
    let den2 = gf_sq(&den);
    let den4 = gf_sq(&den2);
    let den6 = gf_mul(&den4, &den2);
    let t = gf_mul(&den6, &num);
    let t = gf_mul(&t, &den);
    let mut x = gf_mul(&pow2523(&t), &gf_mul(&num, &gf_mul(&den2, &den)));

    let mut chk = gf_mul(&gf_sq(&x), &den);
    if neq25519(&chk, &num) {
        x = gf_mul(&x, &I_SQRT);
    }
    chk = gf_mul(&gf_sq(&x), &den);
    if neq25519(&chk, &num) {
        return None;
    }
    if par25519(&x) == (p[31] >> 7) {
        x = gf_sub(&GF0, &x);
    }
    let t_coord = gf_mul(&x, &y);
    Some([x, y, GF1, t_coord])
}

const L: [u64; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

fn mod_l(x: &mut [i64; 64]) -> [u8; 32] {
    for i in (32..=63).rev() {
        let mut carry: i64 = 0;
        let mut j = i - 32;
        while j < i - 12 {
            x[j] += carry - 16 * x[i] * (L[j - (i - 32)] as i64);
            carry = (x[j] + 128) >> 8;
            x[j] -= carry << 8;
            j += 1;
        }
        x[j] += carry;
        x[i] = 0;
    }
    let mut carry: i64 = 0;
    for j in 0..32 {
        x[j] += carry - (x[31] >> 4) * (L[j] as i64);
        carry = x[j] >> 8;
        x[j] &= 255;
    }
    for j in 0..32 {
        x[j] -= carry * (L[j] as i64);
    }
    let mut r = [0u8; 32];
    for i in 0..32 {
        if i < 31 {
            x[i + 1] += x[i] >> 8;
        }
        r[i] = (x[i] & 255) as u8;
    }
    r
}

fn reduce(r: &[u8; 64]) -> [u8; 32] {
    let mut x = [0i64; 64];
    for i in 0..64 {
        x[i] = r[i] as i64;
    }
    mod_l(&mut x)
}

fn ed25519_public_key(secret: &SecretKey) -> PublicKey {
    let mut d = sha512(secret);
    d[0] &= 248;
    d[31] &= 127;
    d[31] |= 64;
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&d[..32]);
    let p = scalarbase(&scalar);
    pack_point(&p)
}

fn ed25519_sign(secret: &SecretKey, public: &PublicKey, msg: &[u8]) -> Signature {
    let mut d = sha512(secret);
    d[0] &= 248;
    d[31] &= 127;
    d[31] |= 64;

    let mut r_in = Vec::with_capacity(32 + msg.len());
    r_in.extend_from_slice(&d[32..64]);
    r_in.extend_from_slice(msg);
    let r_hash = sha512(&r_in);
    let r = reduce(&r_hash);

    let r_point = scalarbase(&r);
    let r_bytes = pack_point(&r_point);

    let mut h_in = Vec::with_capacity(64 + msg.len());
    h_in.extend_from_slice(&r_bytes);
    h_in.extend_from_slice(public);
    h_in.extend_from_slice(msg);
    let h_hash = sha512(&h_in);
    let h = reduce(&h_hash);

    let mut x = [0i64; 64];
    for i in 0..32 {
        x[i] = r[i] as i64;
    }
    for i in 0..32 {
        for j in 0..32 {
            x[i + j] += (h[i] as i64) * (d[j] as i64);
        }
    }
    let s = mod_l(&mut x);

    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&r_bytes);
    sig[32..64].copy_from_slice(&s);
    sig
}

fn ed25519_verify(public: &PublicKey, msg: &[u8], sig: &Signature) -> bool {
    let mut p = match unpackneg(public) {
        Some(pt) => pt,
        None => return false,
    };

    let mut h_in = Vec::with_capacity(64 + msg.len());
    h_in.extend_from_slice(&sig[..32]);
    h_in.extend_from_slice(public);
    h_in.extend_from_slice(msg);
    let h_hash = sha512(&h_in);
    let h = reduce(&h_hash);

    let mut s = [0u8; 32];
    s.copy_from_slice(&sig[32..64]);

    let q = scalarmult(&p, &h);
    let mut sb = scalarbase(&s);
    point_add(&mut sb, &q);
    let t = pack_point(&sb);

    // Silence unused mut warning if any
    let _ = &mut p;

    let mut diff = 0u8;
    for i in 0..32 {
        diff |= t[i] ^ sig[i];
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc8032_test_vector_1_empty_message() {
        let sk: [u8; 32] =
            hex_decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .unwrap()
                .try_into()
                .unwrap();
        let expected_pk = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let expected_sig = concat!(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        );

        let kp = Keypair::from_secret(sk);
        assert_eq!(hex_encode(&kp.public), expected_pk);

        let sig = kp.sign(b"");
        assert_eq!(hex_encode(&sig), expected_sig);
        assert!(verify_signature(&kp.public, b"", &sig));
        assert!(!verify_signature(&kp.public, b"tampered", &sig));
    }

    #[test]
    fn rfc8032_test_vector_2_one_byte() {
        let sk: [u8; 32] =
            hex_decode("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb")
                .unwrap()
                .try_into()
                .unwrap();
        let expected_pk = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
        let expected_sig = concat!(
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da",
            "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
        );

        let kp = Keypair::from_secret(sk);
        assert_eq!(hex_encode(&kp.public), expected_pk);

        let sig = kp.sign(&[0x72]);
        assert_eq!(hex_encode(&sig), expected_sig);
        assert!(verify_signature(&kp.public, &[0x72], &sig));

        let mut bad_sig = sig;
        bad_sig[0] ^= 0x01;
        assert!(!verify_signature(&kp.public, &[0x72], &bad_sig));
    }

    #[test]
    fn base64url_roundtrip() {
        for len in 0..=12 {
            let input: Vec<u8> = (0..len).map(|i| (i * 37 + 13) as u8).collect();
            let enc = base64url_encode(&input);
            assert!(!enc.contains('='));
            assert!(!enc.contains('+'));
            assert!(!enc.contains('/'));
            let dec = base64url_decode(&enc).unwrap();
            assert_eq!(dec, input);
        }
    }

    #[test]
    fn fallback_rng_produces_distinct_outputs() {
        let mut buf = [0u8; 32];
        fill_random_bytes_fallback(&mut buf);
        let first = buf;
        fill_random_bytes_fallback(&mut buf);
        let second = buf;
        assert_ne!(first, second);
    }
}
