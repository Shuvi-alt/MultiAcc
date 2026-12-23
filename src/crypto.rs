use std::ptr;
use std::slice;

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

struct LocalBlob(CRYPT_INTEGER_BLOB);

impl Drop for LocalBlob {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            // SAFETY: `pbData` was allocated by DPAPI (`CryptProtectData` / `CryptUnprotectData`)
            // and must be freed with `LocalFree` when no longer needed.
            let _ = unsafe { LocalFree(Some(HLOCAL(self.0.pbData.cast()))) };
            self.0.pbData = ptr::null_mut();
            self.0.cbData = 0;
        }
    }
}

fn input_blob(data: &[u8]) -> Result<CRYPT_INTEGER_BLOB, String> {
    let cb_data = u32::try_from(data.len()).map_err(|_| "Input exceeds DPAPI size limit.".to_string())?;
    let pb_data = if data.is_empty() {
        ptr::null_mut()
    } else {
        data.as_ptr().cast_mut()
    };
    Ok(CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: pb_data,
    })
}

fn copy_out_blob(blob: &CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if blob.cbData == 0 || blob.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: DPAPI initialized `pbData` with `cbData` readable bytes and `LocalBlob`
    // keeps the buffer alive until after this copy finishes.
    unsafe { slice::from_raw_parts(blob.pbData, blob.cbData as usize) }.to_vec()
}

pub fn encrypt(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let in_blob = input_blob(plaintext)?;
    let mut out = LocalBlob(CRYPT_INTEGER_BLOB::default());

    // SAFETY: `in_blob` points to `plaintext` for the duration of this call, and `out.0`
    // is a valid mutable `CRYPT_INTEGER_BLOB` whose buffer is freed by `LocalBlob::drop`.
    unsafe {
        CryptProtectData(
            &in_blob,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out.0,
        )
    }
    .map_err(|err| format!("DPAPI encryption failed: {err}"))?;

    Ok(copy_out_blob(&out.0))
}

pub fn decrypt(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    let in_blob = input_blob(ciphertext)?;
    let mut out = LocalBlob(CRYPT_INTEGER_BLOB::default());

    // SAFETY: `in_blob` points to `ciphertext` for the duration of this call, and `out.0`
    // is a valid mutable `CRYPT_INTEGER_BLOB` whose buffer is freed by `LocalBlob::drop`.
    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out.0,
        )
    }
    .map_err(|err| format!("DPAPI decryption failed: {err}"))?;

    Ok(copy_out_blob(&out.0))
}

#[cfg(test)]
mod tests {
    use super::{decrypt, encrypt};

    #[test]
    fn dpapi_round_trip_and_differs_from_plaintext() -> Result<(), String> {
        let secret = b"sample-local-dpapi-payload-12345";
        let encrypted = encrypt(secret)?;
        assert_ne!(encrypted.as_slice(), secret);

        let decrypted = decrypt(&encrypted)?;
        assert_eq!(decrypted.as_slice(), secret);
        Ok(())
    }
}
