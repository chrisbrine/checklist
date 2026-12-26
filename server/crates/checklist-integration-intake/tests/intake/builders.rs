//! Intake-specific test builders (re-exporting shared manifest/config/item helpers).

use checklist_integration_core::{CredentialKind, ExternalAttachmentRef};
use checklist_integration_edge::EdgeCredentialInput;

pub(crate) use crate::common::{fake_manifest, make_github_item, valid_fake_config};

pub(crate) fn att_ref(name: &str, url: &str, bytes: Option<u64>) -> ExternalAttachmentRef {
    ExternalAttachmentRef {
        external_attachment_id: Some(format!("att-{name}")),
        filename: name.into(),
        media_type: Some("image/png".into()),
        declared_bytes: bytes,
        download_url: url.into(),
        requires_provider_auth: false,
        skip_reason: None,
    }
}

pub(crate) fn fake_edge_credential(conn_id: &str) -> EdgeCredentialInput {
    EdgeCredentialInput::Ciphertext {
        connection_id: conn_id.into(),
        credential_kind: CredentialKind::FineGrainedPat,
        ciphertext_b64: "ZmFrZQ==".into(),
        key_version: 1,
        host: "github.com".into(),
        account_hint: None,
        expires_at: None,
    }
}
