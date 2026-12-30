//! Windows CNG signs with the current user's key handle. Only the public blob is exported.
use anyhow::{Result, ensure};
use checklist_domain::identity::{Digest, Envelope, PublicKey, Signature, encode_secret};
use std::ptr;
use windows_sys::Win32::Security::Cryptography::*;

struct Handle(usize);

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: owned provider or key, no other owner can free it.
            unsafe { NCryptFreeObject(self.0) };
        }
    }
}

fn status(code: i32) -> Result<()> {
    ensure!(code == 0, "CNG operation failed ({code:#x})");
    Ok(())
}

pub struct Device {
    key: Handle,
    _provider: Handle,
}

impl Device {
    pub fn open(label: &str, ephemeral: bool, existing: bool) -> Result<Self> {
        let mut provider = Handle(0);
        let mut key = Handle(0);
        let name: Vec<_> = label.encode_utf16().chain([0]).collect();
        let label = if ephemeral {
            ptr::null()
        } else {
            name.as_ptr()
        };
        // SAFETY: live handle slots and a NUL-terminated key name (or null for tests).
        unsafe {
            status(NCryptOpenStorageProvider(
                &mut provider.0,
                MS_KEY_STORAGE_PROVIDER,
                0,
            ))?;
            if existing {
                status(NCryptOpenKey(
                    provider.0,
                    &mut key.0,
                    label,
                    0,
                    NCRYPT_SILENT_FLAG,
                ))?;
            } else {
                status(NCryptCreatePersistedKey(
                    provider.0,
                    &mut key.0,
                    BCRYPT_ECDSA_P256_ALGORITHM,
                    label,
                    0,
                    0,
                ))?;
                status(NCryptFinalizeKey(key.0, 0))?;
            }
        }
        let device = Self {
            key,
            _provider: provider,
        };
        device.require_private()?;
        Ok(device)
    }

    fn require_private(&self) -> Result<()> {
        let mut flags = [0; 4];
        let mut written = 0;
        // SAFETY: the property buffer and byte count are valid for the call.
        status(unsafe {
            NCryptGetProperty(
                self.key.0,
                NCRYPT_EXPORT_POLICY_PROPERTY,
                flags.as_mut_ptr(),
                4,
                &mut written,
                0,
            )
        })?;
        ensure!(
            written == 4 && flags == [0; 4],
            "exportable CNG key refused"
        );
        Ok(())
    }

    pub fn public(&self) -> Result<PublicKey> {
        let mut blob = [0; 72];
        let mut written = 0;
        // SAFETY: only BCRYPT_ECCPUBLIC_BLOB is requested, limited to 72 bytes.
        status(unsafe {
            NCryptExportKey(
                self.key.0,
                0,
                BCRYPT_ECCPUBLIC_BLOB,
                ptr::null(),
                blob.as_mut_ptr(),
                72,
                &mut written,
                0,
            )
        })?;
        ensure!(
            written == 72 && &blob[..8] == b"ECS1\x20\0\0\0",
            "wrong CNG key type"
        );
        blob[7] = 4;
        Ok(PublicKey::from_sec1(&blob[7..])?)
    }

    pub fn sign(&self, envelope: &Envelope) -> Result<Signature> {
        let hash = Digest::canonical(envelope)?;
        let mut output = [0; 64];
        let mut written = 0;
        // SAFETY: P-256 uses no padding, a 32-byte digest and a fixed r || s output.
        status(unsafe {
            NCryptSignHash(
                self.key.0,
                ptr::null(),
                hash.as_bytes().as_ptr(),
                32,
                output.as_mut_ptr(),
                64,
                &mut written,
                0,
            )
        })?;
        ensure!(written == 64, "invalid CNG signature");
        Ok(Signature::parse(&encode_secret(&output))?)
    }

    #[cfg(test)]
    pub fn retire_test_key(mut self) {
        // SAFETY: only the test-created, uniquely named key is owned by this handle.
        status(unsafe { NCryptDeleteKey(self.key.0, 0) }).unwrap();
        self.key.0 = 0;
    }
}

#[test]
fn reopen_and_sign_with_persisted_cng_handle() {
    let name = format!("Checklist.testing.{}", uuid::Uuid::new_v4());
    let original = Device::open(&name, false, false).unwrap();
    let public = original.public().unwrap();
    let key = Device::open(&name, false, true).unwrap();
    let e = super::test_envelope();
    let result = key.sign(&e);
    drop(key);
    original.retire_test_key();
    public.verify(&e, &result.unwrap()).unwrap();
}
