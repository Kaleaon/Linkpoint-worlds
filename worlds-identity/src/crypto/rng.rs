//! OS CSPRNG helper (`/dev/urandom` on Unix, `BCryptGenRandom` on Windows).

/// Fill `dest` with cryptographically secure random bytes from the OS CSPRNG.
#[cfg(not(windows))]
pub fn fill_random(dest: &mut [u8]) -> Result<(), String> {
    use std::fs::File;
    use std::io::Read;

    if dest.is_empty() {
        return Ok(());
    }
    let mut f = File::open("/dev/urandom").map_err(|e| format!("failed to open OS CSPRNG: {e}"))?;
    f.read_exact(dest)
        .map_err(|e| format!("failed to read OS CSPRNG: {e}"))
}

/// Fill `dest` with cryptographically secure random bytes from the Windows CNG CSPRNG.
#[cfg(windows)]
pub fn fill_random(dest: &mut [u8]) -> Result<(), String> {
    use core::ffi::c_void;
    use core::ptr;

    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }

    for chunk in dest.chunks_mut(u32::MAX as usize) {
        let len = chunk.len() as u32;
        // SAFETY: `chunk.as_mut_ptr()` is valid for `len` writable bytes and
        // `h_algorithm` is permitted to be NULL when `BCRYPT_USE_SYSTEM_PREFERRED_RNG` is set.
        let status = unsafe {
            BCryptGenRandom(
                ptr::null_mut(),
                chunk.as_mut_ptr(),
                len,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(format!(
                "failed to read OS CSPRNG (BCryptGenRandom NTSTATUS 0x{:08x})",
                status as u32
            ));
        }
    }
    Ok(())
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    fill_random(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_random_produces_non_zero_unique_bytes() {
        fill_random(&mut []).unwrap();
        let a = random_bytes::<32>().unwrap();
        let b = random_bytes::<32>().unwrap();
        assert_ne!(a, [0u8; 32]);
        assert_ne!(b, [0u8; 32]);
        assert_ne!(a, b);
    }
}
