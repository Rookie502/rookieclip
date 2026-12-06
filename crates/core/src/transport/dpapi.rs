use std::io;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

use crate::Result;

pub(super) fn protect(key: &[u8]) -> Result<Vec<u8>> {
    transform(key, |input, output| unsafe {
        CryptProtectData(
            input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            output,
        )
    })
}

pub(super) fn unprotect(key: &[u8]) -> Result<Vec<u8>> {
    transform(key, |input, output| unsafe {
        CryptUnprotectData(
            input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            output,
        )
    })
}

fn transform(
    key: &[u8],
    operation: impl FnOnce(&CRYPT_INTEGER_BLOB, &mut CRYPT_INTEGER_BLOB) -> windows::core::Result<()>,
) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(key.len()).map_err(io::Error::other)?,
        pbData: key.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    operation(&input, &mut output)?;
    if output.pbData.is_null() {
        return Err(io::Error::other("DPAPI returned no data").into());
    }
    // DPAPI owns the allocation until it is released with LocalFree.
    let buffer = unsafe { std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize) };
    let key = buffer.to_vec();
    buffer.fill(0);
    let _ = unsafe { LocalFree(Some(HLOCAL(output.pbData.cast()))) };
    Ok(key)
}
