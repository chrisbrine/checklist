use checklist_client::commands::{Digest, Installation, encode_secret, validate_origin};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use std::io;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

fn refused(code: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, code)
}

pub struct MachineProof<'a> {
    pub origin: &'a str,
    pub installation: Installation,
    pub machine_id: &'a str,
    pub machine_generation: &'a str,
}

/// The broker provisions this signer from the same machine key it uses for enrollment.
pub struct SourceSigner {
    origin: String,
    installation: Installation,
    machine_id: String,
    machine_generation: String,
    key: EcdsaKeyPair,
}

impl SourceSigner {
    pub fn new(machine: MachineProof<'_>, pkcs8: &[u8]) -> io::Result<Self> {
        let key = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            pkcs8,
            &SystemRandom::new(),
        )
        .map_err(|_| refused("SOURCE_ATTESTATION_REFUSED"))?;
        Ok(Self {
            key,
            origin: machine.origin.into(),
            installation: machine.installation,
            machine_id: machine.machine_id.into(),
            machine_generation: machine.machine_generation.into(),
        })
    }

    pub fn registration(
        &self,
        project: &str,
        command: Uuid,
        proof: &str,
        report: Value,
    ) -> io::Result<Value> {
        let expiry = OffsetDateTime::now_utc() + Duration::seconds(30);
        let (hour, minute, second) = expiry.to_hms();
        let expires_at = format!("{}T{hour:02}:{minute:02}:{second:02}Z", expiry.date());
        registration_args(
            MachineProof {
                origin: &self.origin,
                installation: self.installation,
                machine_id: &self.machine_id,
                machine_generation: &self.machine_generation,
            },
            Registration {
                project,
                command_id: command,
                admission: proof,
                expires_at: &expires_at,
                report,
            },
            |message| {
                self.key
                    .sign(&SystemRandom::new(), message)
                    .map(|signature| encode_secret(signature.as_ref()))
                    .map_err(|_| refused("SOURCE_ATTESTATION_REFUSED"))
            },
        )
    }
}

struct Registration<'a> {
    project: &'a str,
    command_id: Uuid,
    admission: &'a str,
    expires_at: &'a str,
    report: Value,
}

/// Use the admission for this exact agent command. The callback is the
/// enrolled machine's P-256 fixed-width signer, held by the 6A broker.
fn registration_args(
    machine: MachineProof<'_>,
    registration: Registration<'_>,
    sign: impl FnOnce(&[u8]) -> io::Result<String>,
) -> io::Result<Value> {
    let Registration {
        project,
        command_id,
        admission,
        expires_at,
        report,
    } = registration;
    validate_origin(machine.origin).map_err(io::Error::other)?;
    let nonce = admission
        .strip_prefix("v1.")
        .filter(|nonce| {
            nonce.len() == 43
                && nonce
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
        .ok_or_else(|| refused("COMMAND_ADMISSION_REQUIRED"))?;
    if command_id.is_nil()
        || expires_at.len() != 20
        || !expires_at.ends_with('Z')
        || !report.is_object()
    {
        return Err(refused("SOURCE_ATTESTATION_REFUSED"));
    }
    let payload_sha256 = Digest::canonical(&report).map_err(io::Error::other)?;
    let envelope = json!({
        "v":1,"purpose":"source_capture","server_id":machine.installation.server_id,
        "incarnation":machine.installation.incarnation,"origin":machine.origin,
        "issuer_id":machine.machine_id,"issuer_generation":machine.machine_generation,
        "challenge_id":command_id,"challenge_nonce":nonce,"expires_at":expires_at,
        "method":"source_capture_register","project_id":project,"command_id":command_id,"payload_sha256":payload_sha256
    });
    let message = serde_jcs::to_vec(&envelope).map_err(io::Error::other)?;
    Ok(json!({"report":report,"expires_at":expires_at,"signature":sign(&message)?}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::format_description::well_known::Rfc3339;

    #[test]
    fn source_registration_binds_report_to_machine_and_admission() {
        let machine = MachineProof {
            origin: "https://identity.example",
            installation: Installation {
                server_id: Uuid::new_v4(),
                incarnation: Uuid::new_v4(),
            },
            machine_id: "synthetic-machine",
            machine_generation: "3",
        };
        let document =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        let signer = SourceSigner::new(machine, document.as_ref()).unwrap();
        let command = Uuid::new_v4();
        let nonce = encode_secret(&[1; 32]);
        let proof = format!("v1.{nonce}");
        let report = json!({"task_id":"synthetic-ticket","attempt_id":"synthetic-attempt"});
        let signed = signer
            .registration("synthetic-project", command, &proof, report.clone())
            .unwrap();
        let expiry = signed["expires_at"].as_str().unwrap();
        assert_eq!(expiry.len(), 20);
        assert!(OffsetDateTime::parse(expiry, &Rfc3339).unwrap() > OffsetDateTime::now_utc());
        assert_eq!(signed["report"], report);
        assert!(
            signed["signature"]
                .as_str()
                .is_some_and(|wire| wire.len() == 86)
        );

        registration_args(
            MachineProof {
                origin: &signer.origin,
                installation: signer.installation,
                machine_id: &signer.machine_id,
                machine_generation: &signer.machine_generation,
            },
            Registration {
                project: "synthetic-project",
                command_id: command,
                admission: &proof,
                expires_at: expiry,
                report: report.clone(),
            },
            |envelope| {
                let data: Value = serde_json::from_slice(envelope).unwrap();
                assert_eq!(data, json!({
                    "v":1,"purpose":"source_capture","origin":"https://identity.example",
                    "server_id":signer.installation.server_id,"incarnation":signer.installation.incarnation,
                    "issuer_id":"synthetic-machine","issuer_generation":"3",
                    "challenge_id":command,"command_id":command,"challenge_nonce":nonce,
                    "expires_at":expiry,"method":"source_capture_register","project_id":"synthetic-project",
                    "payload_sha256":Digest::canonical(&report).unwrap(),
                }));
                Ok("synthetic-signature".into())
            },
        ).unwrap();
    }
}
