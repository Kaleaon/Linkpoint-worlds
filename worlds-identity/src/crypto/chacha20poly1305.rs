//! Pure-Rust ChaCha20, HChaCha20, Poly1305, ChaCha20-Poly1305 (RFC 8439),
//! and XChaCha20-Poly1305 (draft-irtf-cfrg-xchacha) AEAD.

use crate::crypto::ct_eq;

const CONSTANTS: [u32; 4] = [0x61707865, 0x3320646e, 0x79622d32, 0x6b206574];

#[inline]
fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

fn chacha20_core(state: &[u32; 16]) -> [u32; 16] {
    let mut w = *state;
    for _ in 0..10 {
        quarter_round(&mut w, 0, 4, 8, 12);
        quarter_round(&mut w, 1, 5, 9, 13);
        quarter_round(&mut w, 2, 6, 10, 14);
        quarter_round(&mut w, 3, 7, 11, 15);
        quarter_round(&mut w, 0, 5, 10, 15);
        quarter_round(&mut w, 1, 6, 11, 12);
        quarter_round(&mut w, 2, 7, 8, 13);
        quarter_round(&mut w, 3, 4, 9, 14);
    }
    w
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[..4].copy_from_slice(&CONSTANTS);
    for i in 0..8 {
        state[4 + i] = u32::from_le_bytes(key[i * 4..i * 4 + 4].try_into().unwrap());
    }
    state[12] = counter;
    for i in 0..3 {
        state[13 + i] = u32::from_le_bytes(nonce[i * 4..i * 4 + 4].try_into().unwrap());
    }
    let working = chacha20_core(&state);
    let mut out = [0u8; 64];
    for i in 0..16 {
        let word = working[i].wrapping_add(state[i]);
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

pub fn hchacha20(key: &[u8; 32], nonce16: &[u8; 16]) -> [u8; 32] {
    let mut state = [0u32; 16];
    state[..4].copy_from_slice(&CONSTANTS);
    for i in 0..8 {
        state[4 + i] = u32::from_le_bytes(key[i * 4..i * 4 + 4].try_into().unwrap());
    }
    for i in 0..4 {
        state[12 + i] = u32::from_le_bytes(nonce16[i * 4..i * 4 + 4].try_into().unwrap());
    }
    let w = chacha20_core(&state);
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 4..i * 4 + 4].copy_from_slice(&w[i].to_le_bytes());
    }
    for i in 0..4 {
        out[16 + i * 4..16 + i * 4 + 4].copy_from_slice(&w[12 + i].to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    let mut ctr = counter;
    for chunk in data.chunks_mut(64) {
        let block = chacha20_block(key, ctr, nonce);
        for (b, k) in chunk.iter_mut().zip(block.iter()) {
            *b ^= *k;
        }
        ctr = ctr.wrapping_add(1);
    }
}

/// Poly1305 one-time authenticator (RFC 8439) using 26-bit limbs.
struct Poly1305 {
    r: [u32; 5],
    s: [u32; 4],
    h: [u32; 5],
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        let t0 = u32::from_le_bytes(key[0..4].try_into().unwrap());
        let t1 = u32::from_le_bytes(key[4..8].try_into().unwrap());
        let t2 = u32::from_le_bytes(key[8..12].try_into().unwrap());
        let t3 = u32::from_le_bytes(key[12..16].try_into().unwrap());

        let r0 = t0 & 0x03ff_ffff;
        let r1 = ((t0 >> 26) | (t1 << 6)) & 0x03ff_ff03;
        let r2 = ((t1 >> 20) | (t2 << 12)) & 0x03ff_c0ff;
        let r3 = ((t2 >> 14) | (t3 << 18)) & 0x03f0_3fff;
        let r4 = (t3 >> 8) & 0x000f_ffff;

        let s = [
            u32::from_le_bytes(key[16..20].try_into().unwrap()),
            u32::from_le_bytes(key[20..24].try_into().unwrap()),
            u32::from_le_bytes(key[24..28].try_into().unwrap()),
            u32::from_le_bytes(key[28..32].try_into().unwrap()),
        ];

        Self {
            r: [r0, r1, r2, r3, r4],
            s,
            h: [0u32; 5],
        }
    }

    fn update_block(&mut self, block: &[u8], full: bool) {
        let mut buf = [0u8; 17];
        buf[..block.len()].copy_from_slice(block);
        if full {
            buf[16] = 1;
        } else {
            buf[block.len()] = 1;
        }

        let t0 = u32::from_le_bytes(buf[0..4].try_into().unwrap());
        let t1 = u32::from_le_bytes(buf[4..8].try_into().unwrap());
        let t2 = u32::from_le_bytes(buf[8..12].try_into().unwrap());
        let t3 = u32::from_le_bytes(buf[12..16].try_into().unwrap());
        let hibit = (buf[16] as u32) << 24;

        let mut h0 = self.h[0] + (t0 & 0x03ff_ffff);
        let mut h1 = self.h[1] + (((t0 >> 26) | (t1 << 6)) & 0x03ff_ffff);
        let mut h2 = self.h[2] + (((t1 >> 20) | (t2 << 12)) & 0x03ff_ffff);
        let mut h3 = self.h[3] + (((t2 >> 14) | (t3 << 18)) & 0x03ff_ffff);
        let mut h4 = self.h[4] + ((t3 >> 8) | hibit);

        let r0 = self.r[0] as u64;
        let r1 = self.r[1] as u64;
        let r2 = self.r[2] as u64;
        let r3 = self.r[3] as u64;
        let r4 = self.r[4] as u64;

        let s1 = r1 * 5;
        let s2 = r2 * 5;
        let s3 = r3 * 5;
        let s4 = r4 * 5;

        let d0 = (h0 as u64) * r0
            + (h1 as u64) * s4
            + (h2 as u64) * s3
            + (h3 as u64) * s2
            + (h4 as u64) * s1;
        let mut d1 = (h0 as u64) * r1
            + (h1 as u64) * r0
            + (h2 as u64) * s4
            + (h3 as u64) * s3
            + (h4 as u64) * s2;
        let mut d2 = (h0 as u64) * r2
            + (h1 as u64) * r1
            + (h2 as u64) * r0
            + (h3 as u64) * s4
            + (h4 as u64) * s3;
        let mut d3 = (h0 as u64) * r3
            + (h1 as u64) * r2
            + (h2 as u64) * r1
            + (h3 as u64) * r0
            + (h4 as u64) * s4;
        let mut d4 = (h0 as u64) * r4
            + (h1 as u64) * r3
            + (h2 as u64) * r2
            + (h3 as u64) * r1
            + (h4 as u64) * r0;

        let mut c: u32;
        c = (d0 >> 26) as u32;
        h0 = (d0 as u32) & 0x03ff_ffff;
        d1 += c as u64;
        c = (d1 >> 26) as u32;
        h1 = (d1 as u32) & 0x03ff_ffff;
        d2 += c as u64;
        c = (d2 >> 26) as u32;
        h2 = (d2 as u32) & 0x03ff_ffff;
        d3 += c as u64;
        c = (d3 >> 26) as u32;
        h3 = (d3 as u32) & 0x03ff_ffff;
        d4 += c as u64;
        c = (d4 >> 26) as u32;
        h4 = (d4 as u32) & 0x03ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        h1 += c;

        self.h = [h0, h1, h2, h3, h4];
    }

    fn update(&mut self, data: &[u8]) {
        for chunk in data.chunks(16) {
            self.update_block(chunk, chunk.len() == 16);
        }
    }

    fn finalize(self) -> [u8; 16] {
        let mut h0 = self.h[0];
        let mut h1 = self.h[1];
        let mut h2 = self.h[2];
        let mut h3 = self.h[3];
        let mut h4 = self.h[4];

        let mut c = h1 >> 26;
        h1 &= 0x03ff_ffff;
        h2 += c;
        c = h2 >> 26;
        h2 &= 0x03ff_ffff;
        h3 += c;
        c = h3 >> 26;
        h3 &= 0x03ff_ffff;
        h4 += c;
        c = h4 >> 26;
        h4 &= 0x03ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        h1 += c;

        let mut g0 = h0.wrapping_add(5);
        c = g0 >> 26;
        g0 &= 0x03ff_ffff;
        let mut g1 = h1.wrapping_add(c);
        c = g1 >> 26;
        g1 &= 0x03ff_ffff;
        let mut g2 = h2.wrapping_add(c);
        c = g2 >> 26;
        g2 &= 0x03ff_ffff;
        let mut g3 = h3.wrapping_add(c);
        c = g3 >> 26;
        g3 &= 0x03ff_ffff;
        let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);

        let mask = (g4 >> 31).wrapping_sub(1);
        g0 &= mask;
        g1 &= mask;
        g2 &= mask;
        g3 &= mask;
        let g4_masked = g4 & mask;
        let nmask = !mask;
        h0 = (h0 & nmask) | g0;
        h1 = (h1 & nmask) | g1;
        h2 = (h2 & nmask) | g2;
        h3 = (h3 & nmask) | g3;
        h4 = (h4 & nmask) | g4_masked;

        let f0 = (h0 | (h1 << 26)) as u64 + self.s[0] as u64;
        let f1 = ((h1 >> 6) | (h2 << 20)) as u64 + self.s[1] as u64 + (f0 >> 32);
        let f2 = ((h2 >> 12) | (h3 << 14)) as u64 + self.s[2] as u64 + (f1 >> 32);
        let f3 = ((h3 >> 18) | (h4 << 8)) as u64 + self.s[3] as u64 + (f2 >> 32);

        let mut tag = [0u8; 16];
        tag[0..4].copy_from_slice(&(f0 as u32).to_le_bytes());
        tag[4..8].copy_from_slice(&(f1 as u32).to_le_bytes());
        tag[8..12].copy_from_slice(&(f2 as u32).to_le_bytes());
        tag[12..16].copy_from_slice(&(f3 as u32).to_le_bytes());
        tag
    }
}

fn poly1305_aead_tag(otk: &[u8; 32], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let aad_pad = (16 - (aad.len() % 16)) % 16;
    let ct_pad = (16 - (ciphertext.len() % 16)) % 16;
    let mut mac_data = Vec::with_capacity(aad.len() + aad_pad + ciphertext.len() + ct_pad + 16);
    mac_data.extend_from_slice(aad);
    mac_data.extend_from_slice(&[0u8; 16][..aad_pad]);
    mac_data.extend_from_slice(ciphertext);
    mac_data.extend_from_slice(&[0u8; 16][..ct_pad]);
    mac_data.extend_from_slice(&(aad.len() as u64).to_le_bytes());
    mac_data.extend_from_slice(&(ciphertext.len() as u64).to_le_bytes());

    let mut mac = Poly1305::new(otk);
    mac.update(&mac_data);
    mac.finalize()
}

/// ChaCha20-Poly1305 (RFC 8439) encrypt: returns ciphertext || 16-byte tag.
pub fn chacha20_poly1305_encrypt(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Vec<u8> {
    let otk_block = chacha20_block(key, 0, nonce);
    let otk: [u8; 32] = otk_block[..32].try_into().unwrap();

    let mut ciphertext = plaintext.to_vec();
    chacha20_xor(key, 1, nonce, &mut ciphertext);
    let tag = poly1305_aead_tag(&otk, aad, &ciphertext);

    let mut out = ciphertext;
    out.extend_from_slice(&tag);
    out
}

/// ChaCha20-Poly1305 (RFC 8439) decrypt: expects ciphertext || 16-byte tag.
pub fn chacha20_poly1305_decrypt(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, &'static str> {
    if ciphertext_and_tag.len() < 16 {
        return Err("ciphertext too short for authentication tag");
    }
    let (ciphertext, tag) = ciphertext_and_tag.split_at(ciphertext_and_tag.len() - 16);
    let otk_block = chacha20_block(key, 0, nonce);
    let otk: [u8; 32] = otk_block[..32].try_into().unwrap();
    let expected_tag = poly1305_aead_tag(&otk, aad, ciphertext);
    if !ct_eq(&expected_tag, tag) {
        return Err("aead authentication tag mismatch");
    }
    let mut plaintext = ciphertext.to_vec();
    chacha20_xor(key, 1, nonce, &mut plaintext);
    Ok(plaintext)
}

/// XChaCha20-Poly1305 (24-byte nonce) encrypt: returns ciphertext || 16-byte tag.
pub fn xchacha20_poly1305_encrypt(
    key: &[u8; 32],
    nonce: &[u8; 24],
    aad: &[u8],
    plaintext: &[u8],
) -> Vec<u8> {
    let subkey = hchacha20(key, nonce[..16].try_into().unwrap());
    let mut subnonce = [0u8; 12];
    subnonce[4..12].copy_from_slice(&nonce[16..24]);
    chacha20_poly1305_encrypt(&subkey, &subnonce, aad, plaintext)
}

/// XChaCha20-Poly1305 (24-byte nonce) decrypt: expects ciphertext || 16-byte tag.
pub fn xchacha20_poly1305_decrypt(
    key: &[u8; 32],
    nonce: &[u8; 24],
    aad: &[u8],
    ciphertext_and_tag: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let subkey = hchacha20(key, nonce[..16].try_into().unwrap());
    let mut subnonce = [0u8; 12];
    subnonce[4..12].copy_from_slice(&nonce[16..24]);
    chacha20_poly1305_decrypt(&subkey, &subnonce, aad, ciphertext_and_tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{hex_decode, hex_encode};

    #[test]
    fn rfc8439_section_2_8_2_vector() {
        let key: [u8; 32] =
            hex_decode("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")
                .unwrap()
                .try_into()
                .unwrap();
        let nonce: [u8; 12] = hex_decode("070000004041424344454647")
            .unwrap()
            .try_into()
            .unwrap();
        let aad = hex_decode("50515253c0c1c2c3c4c5c6c7").unwrap();
        let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

        let ct_and_tag = chacha20_poly1305_encrypt(&key, &nonce, &aad, pt);
        let expected_ct = "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b6116";
        let expected_tag = "1ae10b594f09e26a7e902ecbd0600691";

        assert_eq!(hex_encode(&ct_and_tag[..pt.len()]), expected_ct);
        assert_eq!(hex_encode(&ct_and_tag[pt.len()..]), expected_tag);

        let dec = chacha20_poly1305_decrypt(&key, &nonce, &aad, &ct_and_tag).unwrap();
        assert_eq!(dec, pt);
    }

    #[test]
    fn xchacha20_poly1305_draft_vector() {
        let key: [u8; 32] =
            hex_decode("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")
                .unwrap()
                .try_into()
                .unwrap();
        let nonce: [u8; 24] = hex_decode("404142434445464748494a4b4c4d4e4f5051525354555657")
            .unwrap()
            .try_into()
            .unwrap();
        let aad = hex_decode("50515253c0c1c2c3c4c5c6c7").unwrap();
        let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

        let ct_and_tag = xchacha20_poly1305_encrypt(&key, &nonce, &aad, pt);
        let expected_ct = "bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b4522f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff921f9664c97637da9768812f615c68b13b52e";
        let expected_tag = "c0875924c1c7987947deafd8780acf49";

        assert_eq!(hex_encode(&ct_and_tag[..pt.len()]), expected_ct);
        assert_eq!(hex_encode(&ct_and_tag[pt.len()..]), expected_tag);

        let dec = xchacha20_poly1305_decrypt(&key, &nonce, &aad, &ct_and_tag).unwrap();
        assert_eq!(dec, pt);
    }
}
