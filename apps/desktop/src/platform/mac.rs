//! Native P-256 handles. No private key representation crosses Security.framework.
use anyhow::{Context, Result, ensure};
use checklist_domain::identity::{Envelope, PublicKey, Signature, encode_secret};
use core_foundation::{
    base::{TCFType, ToVoid},
    boolean::CFBoolean,
    dictionary::CFMutableDictionary,
    number::CFNumber,
    string::{CFString, CFStringRef},
};
use security_framework::{
    access_control::{ProtectionMode, SecAccessControl},
    item::{ItemClass, ItemSearchOptions, KeyClass, Reference, SearchResult},
    key::{Algorithm, SecKey},
    os::macos::keychain::SecKeychain,
};
use security_framework_sys::{
    access_control::kSecAccessControlPrivateKeyUsage, item::*, key::SecKeyCreateRandomKey,
};
use std::ptr;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecAttrIsExtractable: CFStringRef;
}

pub struct Device(SecKey);

impl Device {
    pub fn open(label: &str, ephemeral: bool, existing: bool) -> Result<Self> {
        // Only the disposable smoke profile can request an ephemeral signer.
        if ephemeral {
            ensure!(!existing, "cannot reopen an ephemeral key");
            return Self::generate(label, false, false, None);
        }
        let key = if existing {
            Self::lookup(label, None)?
        } else {
            Self::generate(label, true, true, None)?
        };
        key.require_enclave()?;
        Ok(key)
    }

    fn require_enclave(&self) -> Result<()> {
        let attrs = self.0.attributes();
        // SAFETY: Security.framework owns the constant CFStrings and the
        // dictionary retains its token while CFEqual compares the values.
        let enclave = unsafe {
            attrs.find(kSecAttrTokenID.to_void()).is_some_and(|token| {
                core_foundation::base::CFEqual(*token, kSecAttrTokenIDSecureEnclave.to_void()) != 0
            })
        };
        ensure!(enclave, "device key is not backed by Secure Enclave");
        Ok(())
    }

    fn lookup(label: &str, keychain: Option<&SecKeychain>) -> Result<Self> {
        let mut query = ItemSearchOptions::new();
        query
            .class(ItemClass::key())
            .key_class(KeyClass::private())
            .label(label)
            .load_refs(true);
        if let Some(keychain) = keychain {
            query.keychains(std::slice::from_ref(keychain));
        }
        match query.search()?.pop() {
            Some(SearchResult::Ref(Reference::Key(key))) => Ok(Self(key)),
            _ => anyhow::bail!("missing device signing handle"),
        }
    }

    fn generate(
        label: &str,
        permanent: bool,
        enclave: bool,
        chain: Option<&SecKeychain>,
    ) -> Result<Self> {
        ensure!(
            enclave || !permanent || (cfg!(test) && chain.is_some()),
            "software signing is restricted to isolated tests"
        );
        let label = CFString::new(label);
        let bits = CFNumber::from(256);
        let persist = CFBoolean::from(permanent);
        let no = CFBoolean::false_value();
        let access;
        // SAFETY: the framework constants are immutable. Referenced CF objects
        // are retained by the dictionaries and outlive SecKeyCreateRandomKey.
        unsafe {
            let mut private = vec![
                (kSecAttrIsPermanent.to_void(), persist.to_void()),
                (kSecAttrLabel.to_void(), label.to_void()),
            ];
            let mut attrs = vec![
                (
                    kSecAttrKeyType.to_void(),
                    kSecAttrKeyTypeECSECPrimeRandom.to_void(),
                ),
                (kSecAttrKeySizeInBits.to_void(), bits.to_void()),
            ];
            if enclave {
                access = SecAccessControl::create_with_protection(
                    Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
                    kSecAccessControlPrivateKeyUsage,
                )?;
                private.push((kSecAttrAccessControl.to_void(), access.to_void()));
                attrs.push((
                    kSecAttrTokenID.to_void(),
                    kSecAttrTokenIDSecureEnclave.to_void(),
                ));
            } else {
                private.push((kSecAttrIsExtractable.to_void(), no.to_void()));
            }
            if let Some(chain) = chain {
                attrs.push((
                    kSecUseKeychain.to_void(),
                    chain.as_concrete_TypeRef().to_void(),
                ));
            }
            let params = CFMutableDictionary::from_CFType_pairs(&private);
            attrs.push((kSecPrivateKeyAttrs.to_void(), params.to_void()));
            let dict = CFMutableDictionary::from_CFType_pairs(&attrs);
            Self::create(&dict, enclave)
        }
    }

    fn create(
        dict: &CFMutableDictionary<*const std::ffi::c_void, *const std::ffi::c_void>,
        enclave: bool,
    ) -> Result<Self> {
        // SAFETY: the borrowed dictionary retains its values for the call.
        // Security.framework transfers ownership of its key or error result.
        unsafe {
            let mut error = ptr::null_mut();
            let key = SecKeyCreateRandomKey(dict.as_concrete_TypeRef(), &mut error);
            if !error.is_null() {
                let error = core_foundation::error::CFError::wrap_under_create_rule(error);
                return Err(creation_error(enclave, error.code()));
            }
            ensure!(!key.is_null(), "no signing handle");
            Ok(Self(SecKey::wrap_under_create_rule(key)))
        }
    }

    pub fn public(&self) -> Result<PublicKey> {
        let key = self.0.public_key().context("missing public key")?;
        let bytes = key
            .external_representation()
            .context("missing SEC1 representation")?;
        Ok(PublicKey::from_sec1(bytes.bytes())?)
    }

    pub fn sign(&self, envelope: &Envelope) -> Result<Signature> {
        let bytes = self
            .0
            .create_signature(
                Algorithm::ECDSASignatureMessageX962SHA256,
                &envelope.message()?,
            )
            .map_err(|_| anyhow::anyhow!("device signing failed"))?;
        fixed_signature(&bytes)
    }
}

fn creation_error(enclave: bool, code: isize) -> anyhow::Error {
    if enclave && matches!(code, -4 | -25291) {
        return anyhow::anyhow!("Secure Enclave unavailable, cannot pair this Mac");
    }
    anyhow::anyhow!("device key creation failed ({code})")
}

#[test]
fn unavailable_enclave_blocks_pairing_without_software_fallback() {
    for code in [-4, -25291] {
        assert!(
            creation_error(true, code)
                .to_string()
                .contains("cannot pair")
        );
    }
    assert!(Device::generate("refused", true, false, None).is_err());
}

// Security.framework emits an X9.62 DER sequence. The wire uses fixed-width r || s.
fn fixed_signature(bytes: &[u8]) -> Result<Signature> {
    let [0x30, total, rest @ ..] = bytes else {
        anyhow::bail!("invalid ECDSA sequence")
    };
    ensure!(*total as usize == rest.len(), "invalid ECDSA length");
    let mut rest = rest;
    let mut fixed = [0u8; 64];
    for scalar in fixed.as_chunks_mut::<32>().0 {
        let [2, len, body @ ..] = rest else {
            anyhow::bail!("missing ECDSA scalar")
        };
        let (value, tail) = body
            .split_at_checked(*len as usize)
            .context("short scalar")?;
        ensure!(!value.is_empty() && value[0] < 128, "invalid scalar");
        let value = value.strip_prefix(&[0]).unwrap_or(value);
        ensure!(value.len() <= 32, "long scalar");
        scalar[32 - value.len()..].copy_from_slice(value);
        rest = tail;
    }
    ensure!(rest.is_empty(), "unexpected signature data");
    Ok(Signature::parse(&encode_secret(&fixed))?)
}

#[test]
fn reopen_and_sign_with_private_keychain_handle() {
    use security_framework::os::macos::keychain::CreateOptions;
    let name = uuid::Uuid::new_v4().to_string();
    let path = std::env::temp_dir().join(format!("{name}.keychain"));
    let chain = CreateOptions::new()
        .password(&uuid::Uuid::new_v4().to_string())
        .prompt_user(false)
        .create(path)
        .unwrap();
    let public = Device::generate(&name, true, false, Some(&chain))
        .unwrap()
        .public()
        .unwrap();
    let key = Device::lookup(&name, Some(&chain)).unwrap();
    assert!(key.require_enclave().is_err());
    let e = super::test_envelope();
    public.verify(&e, &key.sign(&e).unwrap()).unwrap();
}
