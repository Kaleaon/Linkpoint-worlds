//! SIMD-accelerated BLAKE3 wrapper (hashing, keyed MAC, and streaming XOF).
//!
//! Delegates to the workspace `::blake3` crate for hardware-accelerated
//! hashing, content-addressing encrypted ciphertext blobs (`iroh-blobs`
//! compatible BLAKE3 hashes), authenticating ciphertext before RAM decryption,
//! and streaming per-asset cipher keystreams.

use std::fmt;

const OUT_LEN: usize = 32;
const KEY_LEN: usize = 32;
const XOF_XOR_CHUNK_LEN: usize = 8192;

/// A 32-byte BLAKE3 content hash.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hash(pub [u8; OUT_LEN]);

impl Hash {
    /// Returns the raw 32-byte digest.
    pub fn as_bytes(&self) -> &[u8; OUT_LEN] {
        &self.0
    }

    /// Encodes the hash as a 64-character lowercase hexadecimal string.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(OUT_LEN * 2);
        for &b in &self.0 {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }

    /// Parses a 64-character hexadecimal string into a `Hash`.
    pub fn from_hex(hex: &str) -> Option<Self> {
        if hex.len() != OUT_LEN * 2 {
            return None;
        }
        let mut out = [0u8; OUT_LEN];
        let bytes = hex.as_bytes();
        for i in 0..OUT_LEN {
            let hi = hex_nibble(bytes[i * 2])?;
            let lo = hex_nibble(bytes[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
        }
        Some(Hash(out))
    }

    /// Constant-time equality comparison for MAC / digest verification.
    pub fn ct_eq(&self, other: &Self) -> bool {
        ::blake3::Hash::from(self.0) == ::blake3::Hash::from(other.0)
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({})", self.to_hex())
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Streaming XOF output reader wrapping `::blake3::OutputReader`.
pub struct XofReader {
    inner: ::blake3::OutputReader,
}

impl XofReader {
    /// Fills `dest` with the next bytes from the XOF stream.
    pub fn fill(&mut self, dest: &mut [u8]) {
        self.inner.fill(dest);
    }

    /// XORs `src` with the next `src.len()` bytes from the XOF stream and
    /// writes the result into `dst`, using a small stack buffer instead of
    /// allocating a full-size keystream vector.
    ///
    /// # Panics
    ///
    /// Panics if `src.len() != dst.len()`.
    pub fn xor_into(&mut self, src: &[u8], dst: &mut [u8]) {
        assert_eq!(
            src.len(),
            dst.len(),
            "src and dst slices must have equal length"
        );
        let mut buf = [0u8; XOF_XOR_CHUNK_LEN];
        for (src_chunk, dst_chunk) in src
            .chunks(XOF_XOR_CHUNK_LEN)
            .zip(dst.chunks_mut(XOF_XOR_CHUNK_LEN))
        {
            let ks = &mut buf[..src_chunk.len()];
            self.inner.fill(ks);
            for ((d, &s), &k) in dst_chunk.iter_mut().zip(src_chunk.iter()).zip(ks.iter()) {
                *d = s ^ k;
            }
        }
        buf.fill(0);
    }

    /// XORs `src` with the next `src.len()` bytes from the XOF stream and
    /// appends the result into `dst`, using a small L1-resident stack buffer
    /// so callers can pre-allocate with `Vec::with_capacity` without a
    /// redundant zero-fill pass.
    pub fn xor_append(&mut self, src: &[u8], dst: &mut Vec<u8>) {
        let mut buf = [0u8; XOF_XOR_CHUNK_LEN];
        for src_chunk in src.chunks(XOF_XOR_CHUNK_LEN) {
            let ks = &mut buf[..src_chunk.len()];
            self.inner.fill(ks);
            for (k, &s) in ks.iter_mut().zip(src_chunk.iter()) {
                *k ^= s;
            }
            dst.extend_from_slice(ks);
        }
        buf.fill(0);
    }
}

/// Incremental BLAKE3 hasher supporting standard, keyed, and derive-key modes.
pub struct Hasher {
    inner: ::blake3::Hasher,
}

impl Hasher {
    pub fn new() -> Self {
        Self {
            inner: ::blake3::Hasher::new(),
        }
    }

    pub fn new_keyed(key: &[u8; KEY_LEN]) -> Self {
        Self {
            inner: ::blake3::Hasher::new_keyed(key),
        }
    }

    pub fn new_derive_key(context: &str) -> Self {
        Self {
            inner: ::blake3::Hasher::new_derive_key(context),
        }
    }

    pub fn update(&mut self, input: &[u8]) {
        self.inner.update(input);
    }

    pub fn finalize(&self) -> Hash {
        Hash(*self.inner.finalize().as_bytes())
    }

    pub fn finalize_xof(&self, out_slice: &mut [u8]) {
        self.inner.finalize_xof().fill(out_slice);
    }

    /// Returns a streaming XOF reader over this hasher's output.
    pub fn finalize_xof_reader(&self) -> XofReader {
        XofReader {
            inner: self.inner.finalize_xof(),
        }
    }
}

impl Default for Hasher {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes the standard 32-byte BLAKE3 hash of `input`.
pub fn hash(input: &[u8]) -> Hash {
    Hash(*::blake3::hash(input).as_bytes())
}

/// Computes a 32-byte keyed BLAKE3 MAC of `input` under `key`.
pub fn keyed_hash(key: &[u8; KEY_LEN], input: &[u8]) -> Hash {
    Hash(*::blake3::keyed_hash(key, input).as_bytes())
}

/// Generates an arbitrary-length keystream using BLAKE3 derive-key XOF mode.
pub fn derive_keystream(context: &str, key_material: &[u8], out: &mut [u8]) {
    let mut h = Hasher::new_derive_key(context);
    h.update(key_material);
    h.finalize_xof(out);
}

/// Streams a BLAKE3 derive-key XOF keystream and XORs `src` into `dst` without
/// allocating a full-size keystream buffer.
///
/// # Panics
///
/// Panics if `src.len() != dst.len()`.
pub fn xor_keystream(context: &str, key_material: &[u8], src: &[u8], dst: &mut [u8]) {
    let mut h = Hasher::new_derive_key(context);
    h.update(key_material);
    h.finalize_xof_reader().xor_into(src, dst);
}

/// Streams a BLAKE3 derive-key XOF keystream, XORs `src` with it, and appends
/// the result to `dst` without allocating a full-size keystream buffer.
pub fn xor_keystream_append(context: &str, key_material: &[u8], src: &[u8], dst: &mut Vec<u8>) {
    let mut h = Hasher::new_derive_key(context);
    h.update(key_material);
    h.finalize_xof_reader().xor_append(src, dst);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequential_input(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn official_blake3_test_vectors() {
        // Empty input
        assert_eq!(
            hash(b"").to_hex(),
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        // 1 byte
        assert_eq!(
            hash(&sequential_input(1)).to_hex(),
            "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213"
        );
        // 64 bytes (1 block)
        assert_eq!(
            hash(&sequential_input(64)).to_hex(),
            "4eed7141ea4a5cd4b788606bd23f46e212af9cacebacdc7d1f4c6dc7f2511b98"
        );
        // 1024 bytes (1 chunk)
        assert_eq!(
            hash(&sequential_input(1024)).to_hex(),
            "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7"
        );
        // 1025 bytes (2 chunks, Merkle parent merge)
        assert_eq!(
            hash(&sequential_input(1025)).to_hex(),
            "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444"
        );
        // Multi-chunk streaming consistency (4096 bytes: 4 chunks, 2-level Merkle tree)
        let data = sequential_input(4096);
        let oneshot = hash(&data);
        let mut streamed = Hasher::new();
        for piece in data.chunks(137) {
            streamed.update(piece);
        }
        assert_eq!(oneshot, streamed.finalize());
    }

    #[test]
    fn hex_roundtrip_and_ct_eq() {
        let h = hash(b"linkpoint-worlds");
        let parsed = Hash::from_hex(&h.to_hex()).expect("valid hex");
        assert!(h.ct_eq(&parsed));
        assert!(!h.ct_eq(&hash(b"other")));
    }

    #[test]
    fn streaming_xof_xor_matches_derive_keystream() {
        let context = "linkpoint.worlds.encrypted_streaming.v1.cipher";
        let key_material = [0x42u8; 48];
        for len in [0usize, 1, 63, 64, 8191, 8192, 8193, 20_000] {
            let src = sequential_input(len);
            let mut keystream = vec![0u8; len];
            derive_keystream(context, &key_material, &mut keystream);
            let expected: Vec<u8> = src
                .iter()
                .zip(keystream.iter())
                .map(|(&s, &k)| s ^ k)
                .collect();

            let mut actual = vec![0u8; len];
            xor_keystream(context, &key_material, &src, &mut actual);
            assert_eq!(actual, expected, "mismatch at len={len}");
        }
    }
}
