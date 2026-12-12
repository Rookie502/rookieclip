use std::ffi::{c_char, CString};
use std::io;

use sha2::{Digest, Sha256};

use crate::storage::{History, StoredIdentity};
use crate::Result;

use super::{identity_host, protocol_error, Identity};

unsafe extern "C" {
    fn rc_keychain_save(account: *const c_char, key: *const u8, len: usize) -> i32;
    fn rc_keychain_load(
        account: *const c_char,
        key: *mut u8,
        capacity: usize,
        written: *mut usize,
    ) -> i32;
    fn rc_keychain_delete(account: *const c_char);
}

pub fn load_identity(history: &History) -> Result<Identity> {
    if identity_host::configured() {
        return identity_host::load(history, false);
    }
    load_local_identity(history)
}

pub fn authorize_identity(history: &History) -> Result<()> {
    if identity_host::configured() {
        identity_host::load(history, true)?;
    }
    Ok(())
}

pub fn check_hosted_identity(history: &History) -> Result<()> {
    identity_host::check(history)
}

fn load_local_identity(history: &History) -> Result<Identity> {
    let stored = match history.transport_identity()? {
        Some(stored) => stored,
        None => {
            let (certificate, key) = Identity::generate()?;
            let account = account_for(&certificate);
            keychain_result(unsafe {
                rc_keychain_save(account.as_ptr(), key.as_ptr(), key.len())
            })?;
            let candidate = StoredIdentity {
                certificate,
                protected_key: account.as_bytes().to_vec(),
            };
            let saved = history.save_transport_identity(&candidate);
            if saved.is_err() {
                unsafe { rc_keychain_delete(account.as_ptr()) };
            }
            saved?;
            let stored = history
                .transport_identity()?
                .ok_or_else(|| protocol_error("local TLS identity was not saved"))?;
            if stored.certificate != candidate.certificate {
                unsafe { rc_keychain_delete(account.as_ptr()) };
            }
            stored
        }
    };
    let account = account_for(&stored.certificate);
    if stored.protected_key != account.as_bytes() {
        return Err(protocol_error("invalid macOS TLS identity reference"));
    }
    let key = read_key(&account).map_err(keychain_error)?;
    Identity::from_der(stored.certificate, key)
}

pub(super) fn account_for(certificate: &[u8]) -> CString {
    CString::new(format!("{:x}", Sha256::digest(certificate))).expect("hex digest is a C string")
}

pub(super) fn read_key(account: &std::ffi::CStr) -> std::result::Result<Vec<u8>, i32> {
    let mut key = vec![0; 4096];
    let mut written = 0;
    let status =
        unsafe { rc_keychain_load(account.as_ptr(), key.as_mut_ptr(), key.len(), &mut written) };
    if status != 0 {
        return Err(status);
    }
    key.truncate(written);
    Ok(key)
}

pub(super) fn store_key(account: &std::ffi::CStr, key: &[u8]) -> std::result::Result<(), i32> {
    let status = unsafe { rc_keychain_save(account.as_ptr(), key.as_ptr(), key.len()) };
    if status != 0 {
        return Err(status);
    }
    Ok(())
}

fn keychain_result(status: i32) -> Result<()> {
    if status != 0 {
        return Err(keychain_error(status));
    }
    Ok(())
}

fn keychain_error(status: i32) -> crate::Error {
    io::Error::other(format!("macOS TLS identity Keychain error ({status})")).into()
}
