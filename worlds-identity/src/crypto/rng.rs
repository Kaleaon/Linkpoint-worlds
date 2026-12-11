//! OS CSPRNG helper reading from `/dev/urandom`.

use std::fs::File;
use std::io::Read;

/// Fill `dest` with cryptographically secure random bytes from the OS CSPRNG.
pub fn fill_random(dest: &mut [u8]) -> Result<(), String> {
    let mut f =
        File::open("/dev/urandom").map_err(|e| format!("failed to open OS CSPRNG: {e}"))?;
    f.read_exact(dest)
        .map_err(|e| format!("failed to read OS CSPRNG: {e}"))
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    fill_random(&mut buf)?;
    Ok(buf)
}
