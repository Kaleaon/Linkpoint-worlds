//! Standard 24-word BIP-39 recovery phrase generation, validation, and
//! deterministic Root DID key derivation.
//!
//! - 256 bits of entropy + 8-bit SHA-256 checksum = 264 bits = 24 x 11-bit words.
//! - Master seed: `PBKDF2-HMAC-SHA512(phrase, "mnemonic" || optional_passphrase, 2048)`.
//! - Root DID Ed25519 seed: `HKDF-SHA256(salt="", ikm=master_seed, info="linkpoint-worlds/root-did/ed25519/v1")`.
//!
//! Error messages are strictly designed to explain the exact failure and next
//! step without ever echoing recovery words, phrases, or passphrases.

use crate::crypto::ed25519::Ed25519Keypair;
use crate::crypto::rng::random_bytes;
use crate::crypto::sha2::{hkdf_sha256, pbkdf2_hmac_sha512, sha256};
use crate::crypto::{hex_encode, zeroize_bytes};
use core::fmt;
use std::collections::HashMap;

/// Official SHA-256 digest of the canonical BIP-39 English 2048-word list
/// (LF-delimited, 2048 lines).
pub const OFFICIAL_BIP39_ENGLISH_SHA256: &str =
    "2f5eed53a4727b4bf8880d8f3f199efc90e58503646d9ff8eff3a2ed3b24dbda";

const ROOT_DID_HKDF_INFO: &[u8] = b"linkpoint-worlds/root-did/ed25519/v1";

/// A 2048-word BIP-39 compatible wordlist.
#[derive(Clone)]
pub struct Wordlist {
    words: Vec<String>,
    index: HashMap<String, u16>,
    is_official_english: bool,
}

impl Wordlist {
    /// Load and validate a 2048-word BIP-39 wordlist from newline-delimited text.
    /// Sets `is_official_english` if the canonical LF-joined text matches
    /// [`OFFICIAL_BIP39_ENGLISH_SHA256`].
    pub fn from_lines(text: &str) -> Result<Self, MnemonicError> {
        let words: Vec<String> = text
            .lines()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        if words.len() != 2048 {
            return Err(MnemonicError::InvalidWordlist { found: words.len() });
        }
        let mut index = HashMap::with_capacity(2048);
        for (i, w) in words.iter().enumerate() {
            if index.insert(w.clone(), i as u16).is_some() {
                return Err(MnemonicError::InvalidWordlist { found: words.len() });
            }
        }
        let canonical = format!("{}\n", words.join("\n"));
        let digest = hex_encode(&sha256(canonical.as_bytes()));
        let is_official_english = digest == OFFICIAL_BIP39_ENGLISH_SHA256;
        Ok(Self {
            words,
            index,
            is_official_english,
        })
    }

    /// Load the official BIP-39 English wordlist and verify its SHA-256 checksum.
    pub fn from_official_bip39_english(text: &str) -> Result<Self, MnemonicError> {
        let wl = Self::from_lines(text)?;
        if !wl.is_official_english {
            return Err(MnemonicError::UnverifiedOfficialWordlist);
        }
        Ok(wl)
    }

    /// Load the canonical 2048-word BIP-39 English wordlist embedded in this crate,
    /// verified against [`OFFICIAL_BIP39_ENGLISH_SHA256`].
    pub fn official_bip39_english() -> Self {
        Self::from_official_bip39_english(include_str!("bip39_english.txt"))
            .expect("embedded BIP-39 English wordlist must match OFFICIAL_BIP39_ENGLISH_SHA256")
    }

    /// Deterministic, zero-dependency 2048-word offline wordlist used when
    /// `bip39-english.txt` is not bundled on disk. Uses 64 distinct roots x 32
    /// distinct suffixes = 2048 unique, lowercase, pronounceable ASCII words.
    ///
    /// Production clients bundle the official BIP-39 English wordlist and load
    /// it with [`Wordlist::from_official_bip39_english`].
    pub fn embedded_offline() -> Self {
        const PREFIXES: [&str; 64] = [
            "amber", "anchor", "apple", "arch", "aspen", "atlas", "aurora", "autumn", "badge",
            "bamboo", "beacon", "birch", "breeze", "bridge", "brook", "canyon", "cedar", "cinder",
            "cliff", "cloud", "cobalt", "comet", "copper", "coral", "crane", "creek", "crest",
            "crown", "crystal", "dawn", "delta", "drift", "dune", "echo", "elm", "ember", "falcon",
            "fern", "fjord", "flame", "flint", "forest", "frost", "garden", "glacier", "grove",
            "harbor", "haven", "hazel", "horizon", "island", "ivory", "jasper", "juniper",
            "lagoon", "lantern", "larch", "laurel", "lotus", "maple", "meadow", "mesa", "mist",
            "nebula",
        ];
        const SUFFIXES: [&str; 32] = [
            "arc", "bay", "bell", "bend", "bloom", "brook", "cap", "cave", "cove", "crest", "dale",
            "dew", "edge", "fall", "field", "fin", "ford", "gate", "glen", "glow", "hill", "isle",
            "key", "lake", "leaf", "light", "line", "moor", "peak", "pine", "port", "ridge",
        ];

        let mut words = Vec::with_capacity(2048);
        let mut index = HashMap::with_capacity(2048);
        for p in PREFIXES {
            for s in SUFFIXES {
                let w = format!("{p}{s}");
                let idx = words.len() as u16;
                index.insert(w.clone(), idx);
                words.push(w);
            }
        }
        Self {
            words,
            index,
            is_official_english: false,
        }
    }

    pub fn is_official_english(&self) -> bool {
        self.is_official_english
    }

    pub fn word(&self, idx: u16) -> Option<&str> {
        self.words.get(idx as usize).map(|s| s.as_str())
    }

    pub fn index_of(&self, word: &str) -> Option<u16> {
        self.index.get(word).copied()
    }
}

/// Errors returned during recovery phrase entry or validation.
///
/// Every `Display` message explains the exact failure and actionable next step
/// without ever including the user's words, phrase, or passphrase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MnemonicError {
    InvalidWordCount { found: usize },
    UnknownWordAtPosition { position_1_based: usize },
    InvalidChecksum,
    InvalidWordlist { found: usize },
    UnverifiedOfficialWordlist,
    RngFailed,
}

impl fmt::Display for MnemonicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MnemonicError::InvalidWordCount { found } => write!(
                f,
                "Expected 24 recovery words, but found {found}. Check for missing, extra, or merged words and try again."
            ),
            MnemonicError::UnknownWordAtPosition { position_1_based } => write!(
                f,
                "Recovery word #{position_1_based} is not in the recovery wordlist. Check spelling at position {position_1_based} and try again."
            ),
            MnemonicError::InvalidChecksum => write!(
                f,
                "Recovery phrase checksum is invalid. One or more words may be mistyped or out of order; verify all 24 words and try again."
            ),
            MnemonicError::InvalidWordlist { found } => write!(
                f,
                "Recovery wordlist must contain exactly 2048 unique words, found {found}."
            ),
            MnemonicError::UnverifiedOfficialWordlist => write!(
                f,
                "Wordlist digest did not match the official BIP-39 English SHA-256 checksum."
            ),
            MnemonicError::RngFailed => write!(
                f,
                "Unable to read secure randomness from the operating system. Retry onboarding."
            ),
        }
    }
}

impl std::error::Error for MnemonicError {}

/// A validated 24-word recovery phrase backed by 256 bits of entropy.
///
/// `Debug` is redacted and internal entropy is zeroized on drop.
pub struct RecoveryPhrase {
    entropy: [u8; 32],
    words: Vec<String>,
}

impl Drop for RecoveryPhrase {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.entropy);
        for w in &mut self.words {
            // SAFETY: replacing ASCII bytes with zeroes before drop.
            unsafe {
                zeroize_bytes(w.as_bytes_mut());
            }
        }
    }
}

impl fmt::Debug for RecoveryPhrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecoveryPhrase")
            .field("word_count", &self.words.len())
            .field("words", &"<redacted>")
            .finish()
    }
}

impl RecoveryPhrase {
    /// Generate a fresh 24-word recovery phrase from 256 bits of OS CSPRNG entropy.
    pub fn generate(wordlist: &Wordlist) -> Result<Self, MnemonicError> {
        let entropy = random_bytes::<32>().map_err(|_| MnemonicError::RngFailed)?;
        Ok(Self::from_entropy(entropy, wordlist))
    }

    /// Deterministically construct a 24-word recovery phrase from 256 bits of entropy.
    pub fn from_entropy(entropy: [u8; 32], wordlist: &Wordlist) -> Self {
        let checksum = sha256(&entropy)[0];
        let mut bits = [0u8; 33];
        bits[..32].copy_from_slice(&entropy);
        bits[32] = checksum;

        let mut words = Vec::with_capacity(24);
        for i in 0..24 {
            let bit_offset = i * 11;
            let idx = extract_11_bits(&bits, bit_offset);
            words.push(wordlist.word(idx).expect("index < 2048").to_string());
        }
        Self { entropy, words }
    }

    /// Parse and validate a 24-word recovery phrase string (whitespace-separated).
    pub fn parse(phrase: &str, wordlist: &Wordlist) -> Result<Self, MnemonicError> {
        let raw_words: Vec<String> = phrase
            .split_whitespace()
            .map(|w| w.to_ascii_lowercase())
            .collect();
        if raw_words.len() != 24 {
            return Err(MnemonicError::InvalidWordCount {
                found: raw_words.len(),
            });
        }

        let mut indices = [0u16; 24];
        for (i, w) in raw_words.iter().enumerate() {
            match wordlist.index_of(w) {
                Some(idx) => indices[i] = idx,
                None => {
                    return Err(MnemonicError::UnknownWordAtPosition {
                        position_1_based: i + 1,
                    });
                }
            }
        }

        let mut bits = [0u8; 33];
        for (i, &idx) in indices.iter().enumerate() {
            write_11_bits(&mut bits, i * 11, idx);
        }

        let mut entropy = [0u8; 32];
        entropy.copy_from_slice(&bits[..32]);
        let expected_checksum = sha256(&entropy)[0];
        if bits[32] != expected_checksum {
            zeroize_bytes(&mut entropy);
            return Err(MnemonicError::InvalidChecksum);
        }

        Ok(Self {
            entropy,
            words: raw_words,
        })
    }

    /// Access the 256-bit raw entropy backing this recovery phrase.
    pub fn entropy(&self) -> &[u8; 32] {
        &self.entropy
    }

    /// Access the 24 words (for initial user backup display or verification challenge).
    pub fn words(&self) -> &[String] {
        &self.words
    }

    /// Format the 24 words separated by single spaces.
    pub fn to_phrase_string(&self) -> String {
        self.words.join(" ")
    }

    /// Derive the 64-byte BIP-39 master seed using PBKDF2-HMAC-SHA512 (2048 rounds).
    pub fn to_bip39_seed(&self, optional_passphrase: &str) -> [u8; 64] {
        let phrase = self.to_phrase_string();
        let salt = format!("mnemonic{optional_passphrase}");
        pbkdf2_hmac_sha512(phrase.as_bytes(), salt.as_bytes(), 2048)
    }

    /// Deterministically derive the Root DID Ed25519 keypair from this recovery phrase.
    pub fn derive_root_keypair(&self, optional_passphrase: &str) -> Ed25519Keypair {
        let mut bip39_seed = self.to_bip39_seed(optional_passphrase);
        let mut root_seed = hkdf_sha256(&[], &bip39_seed, ROOT_DID_HKDF_INFO);
        let kp = Ed25519Keypair::from_seed(root_seed);
        zeroize_bytes(&mut bip39_seed);
        zeroize_bytes(&mut root_seed);
        kp
    }
}

fn extract_11_bits(bytes: &[u8; 33], bit_offset: usize) -> u16 {
    let mut val = 0u16;
    for b in 0..11 {
        let pos = bit_offset + b;
        let byte = bytes[pos / 8];
        let bit = (byte >> (7 - (pos % 8))) & 1;
        val = (val << 1) | (bit as u16);
    }
    val
}

fn write_11_bits(bytes: &mut [u8; 33], bit_offset: usize, val: u16) {
    for b in 0..11 {
        let pos = bit_offset + b;
        let bit = ((val >> (10 - b)) & 1) as u8;
        if bit == 1 {
            bytes[pos / 8] |= 1 << (7 - (pos % 8));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_deterministic_root_did() {
        let wl = Wordlist::embedded_offline();
        let entropy = [0x5au8; 32];
        let phrase = RecoveryPhrase::from_entropy(entropy, &wl);
        assert_eq!(phrase.words().len(), 24);

        let text = phrase.to_phrase_string();
        let parsed = RecoveryPhrase::parse(&text, &wl).unwrap();
        let kp1 = phrase.derive_root_keypair("");
        let kp2 = parsed.derive_root_keypair("");
        assert_eq!(kp1.public_key(), kp2.public_key());
        assert_eq!(kp1.to_did_key(), kp2.to_did_key());
    }

    #[test]
    fn error_messages_are_actionable_and_never_leak_words() {
        let wl = Wordlist::embedded_offline();
        let entropy = [0x11u8; 32];
        let phrase = RecoveryPhrase::from_entropy(entropy, &wl);
        let words = phrase.words().to_vec();

        // 1. Wrong word count
        let short = words[..23].join(" ");
        let err = RecoveryPhrase::parse(&short, &wl).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Expected 24 recovery words, but found 23"));
        for w in &words {
            assert!(!msg.contains(w));
        }

        // 2. Unknown word at position 7
        let mut bad_word = words.clone();
        bad_word[6] = "supersecrettypo".to_string();
        let err = RecoveryPhrase::parse(&bad_word.join(" "), &wl).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("#7"));
        assert!(!msg.contains("supersecrettypo"));

        // 3. Invalid checksum (swap last word to a different valid word)
        let mut bad_cs = words.clone();
        bad_cs[23] = if bad_cs[23] == wl.word(0).unwrap() {
            wl.word(1).unwrap().to_string()
        } else {
            wl.word(0).unwrap().to_string()
        };
        let err = RecoveryPhrase::parse(&bad_cs.join(" "), &wl).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("checksum is invalid"));
        for w in &bad_cs {
            assert!(!msg.contains(w));
        }
    }

    #[test]
    fn official_bip39_english_wordlist_verified_and_roundtrips() {
        let wl = Wordlist::official_bip39_english();
        assert!(wl.is_official_english());
        assert_eq!(wl.word(0), Some("abandon"));
        assert_eq!(wl.word(2047), Some("zoo"));

        let entropy = [0u8; 32];
        let phrase = RecoveryPhrase::from_entropy(entropy, &wl);
        assert_eq!(
            phrase.to_phrase_string(),
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art"
        );
        assert_eq!(phrase.entropy(), &entropy);
        let parsed = RecoveryPhrase::parse(&phrase.to_phrase_string(), &wl).unwrap();
        assert_eq!(parsed.entropy(), &entropy);
        assert_eq!(
            phrase.derive_root_keypair("").to_did_key(),
            parsed.derive_root_keypair("").to_did_key()
        );
    }
}
