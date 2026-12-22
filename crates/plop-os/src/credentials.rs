//! Secrets in Windows Credential Manager.

use std::ffi::OsStr;
use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use zeroize::Zeroizing;

use crate::wide;

/// Stores a secret under `target`, replacing any earlier one. It stays on this PC: Windows doesn't
/// carry it along with a roaming profile.
pub fn save_credential(target: &str, secret: &[u8]) -> io::Result<()> {
    let mut target = wide(OsStr::new(target));
    let mut secret = Zeroizing::new(secret.to_vec());
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: u32::try_from(secret.len()).map_err(io::Error::other)?,
        CredentialBlob: secret.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..CREDENTIALW::default()
    };
    // SAFETY: the name ends in a zero, the size is the secret's own, and both outlive the call.
    match unsafe { CredWriteW(&credential, 0) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Reads the secret under `target`; `None` when there isn't one.
pub fn load_credential(target: &str) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    let target = wide(OsStr::new(target));
    let mut credential = null_mut();
    // SAFETY: the name ends in a zero, and `credential` receives a pointer to be freed below.
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
        return not_found_is(None);
    }
    // SAFETY: the call succeeded, so the credential and its secret are valid until freed. The
    // secret is erased before that, since Windows wouldn't.
    unsafe {
        let (data, size) = (
            (*credential).CredentialBlob,
            (*credential).CredentialBlobSize as usize,
        );
        let mut secret = Zeroizing::new(Vec::with_capacity(size));
        if size > 0 {
            secret.extend_from_slice(std::slice::from_raw_parts(data, size));
            zeroize::Zeroize::zeroize(std::slice::from_raw_parts_mut(data, size));
        }
        CredFree(credential.cast());
        Ok(Some(secret))
    }
}

/// Removes the secret under `target`; fine if there was none.
pub fn delete_credential(target: &str) -> io::Result<()> {
    let target = wide(OsStr::new(target));
    // SAFETY: the name ends in a zero.
    match unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } {
        0 => not_found_is(()),
        _ => Ok(()),
    }
}

fn not_found_is<T>(value: T) -> io::Result<T> {
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
        Ok(value)
    } else {
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_stored_replaced_and_removed() {
        let target = format!("plop-automated-test/{}", std::process::id());
        assert!(load_credential(&target).unwrap().is_none());
        for secret in [&b"first\0secret"[..], &b"second"[..]] {
            save_credential(&target, secret).unwrap();
            let loaded = load_credential(&target).unwrap();
            assert_eq!(loaded.unwrap().as_slice(), secret);
        }
        delete_credential(&target).unwrap();
        assert!(load_credential(&target).unwrap().is_none());
        delete_credential(&target).unwrap();
    }
}
