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
        if existing {
            return Self::lookup(label, None);
        }
        if ephemeral {
            return Self::generate(label, false, false, None);
        }
        // Refuse access errors instead of silently replacing a protected device.
        match Self::generate(label, true, true, None) {
            Err(error) if error.downcast_ref::<Unavailable>().is_some() => {
                Self::generate(label, true, false, None)
            }
            result => result,
        }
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
                if enclave && matches!(error.code(), -4 | -25291) {
                    return Err(Unavailable.into());
                }
                anyhow::bail!("device key creation failed ({})", error.code());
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

#[derive(Debug)]
struct Unavailable;
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secure Enclave unavailable")
    }
}
impl std::error::Error for Unavailable {}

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
    let e = super::test_envelope();
    public.verify(&e, &key.sign(&e).unwrap()).unwrap();
}
