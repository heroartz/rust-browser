//! Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) helper exclusively
//! for encrypting Velo's own locally imported CSV password entries in `velo.db`
//! under the current Windows user's login credentials.

use crate::{PlatformError, PlatformResult};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows_core::PCWSTR;

/// Encrypts `plaintext` with Windows DPAPI scoped to the current Windows user.
pub fn protect_secret(plaintext: &[u8]) -> PlatformResult<Vec<u8>> {
    if plaintext.is_empty() {
        return Ok(Vec::new());
    }

    let mut input_buf = plaintext.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input_buf.len() as u32,
        pbData: input_buf.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    // SAFETY: `in_blob` points to valid memory for the duration of the Win32 call.
    // On success, `out_blob.pbData` is allocated by Windows and freed via `LocalFree`.
    unsafe {
        CryptProtectData(
            &raw const in_blob,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut out_blob,
        )
        .map_err(|source| PlatformError::Win32 {
            operation: "CryptProtectData",
            source,
        })?;

        let result = if out_blob.pbData.is_null() || out_blob.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec()
        };

        if !out_blob.pbData.is_null() {
            let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
        }

        // Zero temporary plaintext buffer before dropping.
        for b in &mut input_buf {
            *b = 0;
        }

        Ok(result)
    }
}

/// Decrypts a DPAPI blob previously produced by [`protect_secret`] for this user.
pub fn unprotect_secret(ciphertext: &[u8]) -> PlatformResult<Vec<u8>> {
    if ciphertext.is_empty() {
        return Ok(Vec::new());
    }

    let mut input_buf = ciphertext.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input_buf.len() as u32,
        pbData: input_buf.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    // SAFETY: `in_blob` points to valid memory and `out_blob` is released with `LocalFree`.
    unsafe {
        CryptUnprotectData(
            &raw const in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut out_blob,
        )
        .map_err(|source| PlatformError::Win32 {
            operation: "CryptUnprotectData",
            source,
        })?;

        let result = if out_blob.pbData.is_null() || out_blob.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec()
        };

        if !out_blob.pbData.is_null() {
            let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trip_preserves_secret() {
        let secret = b"velo-dpapi-roundtrip-check";
        let encrypted = protect_secret(secret).expect("CryptProtectData should succeed");
        assert_ne!(encrypted.as_slice(), secret);
        let decrypted = unprotect_secret(&encrypted).expect("CryptUnprotectData should succeed");
        assert_eq!(decrypted.as_slice(), secret);
    }
}
