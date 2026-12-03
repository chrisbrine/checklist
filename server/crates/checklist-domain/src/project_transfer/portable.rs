use serde_json::Value;

pub const HISTORICAL: &str = "historical_unverified";

/// Keep source attribution and ordinary records. Drop structured capabilities
/// and native bindings before either archiving an import or exporting history.
pub fn project_history(value: Value) -> Value {
    redact(value, false)
}

pub(super) fn record_history(family: &str, value: Value) -> Value {
    redact(value, proof_context(family))
}

fn redact(value: Value, proof: bool) -> Value {
    match value {
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|item| redact(item, proof)).collect())
        }
        Value::Object(fields) => {
            let proof = proof
                || fields.contains_key("signed_envelope")
                || fields.contains_key("challenge_id") && fields.contains_key("device_id");
            let archived_proof = fields
                .get("source_family")
                .and_then(Value::as_str)
                .is_some_and(proof_context);
            Value::Object(
                fields
                    .into_iter()
                    .filter(|(key, value)| portable_field(key, value, proof))
                    .map(|(key, value)| {
                        let child_proof =
                            proof || proof_context(&key) || archived_proof && key == "payload";
                        (key, redact(value, child_proof))
                    })
                    .collect(),
            )
        }
        other => other,
    }
}

fn field_name(key: &str) -> String {
    key.to_ascii_lowercase().replace('-', "_")
}

fn proof_context(key: &str) -> bool {
    matches!(
        field_name(key).as_str(),
        "owner_proof"
            | "owner_proofs"
            | "auth"
            | "authentication"
            | "auth_tokens"
            | "issuer_keys"
            | "project_grants"
            | "workspace_grants"
            | "transfer_grants"
            | "command_signature"
            | "owner_command"
            | "signed_command"
            | "signature_proof"
    )
}

fn portable_field(key: &str, value: &Value, proof: bool) -> bool {
    let key = field_name(key);
    if key.contains("token")
        || key.contains("secret")
        || key.contains("credential")
        || key.ends_with("_verifier")
        || key.contains("authorization_generation")
        || key.starts_with("native_")
        || key.ends_with("_private_key")
        || key.ends_with("_root_path")
        || key.ends_with("_password")
        || key.ends_with("_endpoint")
        || key.ends_with("_socket")
        || key.ends_with("_socket_path")
    {
        return false;
    }
    match key.as_str() {
        "path" | "preview_path" | "icon_path" | "snapshot_path" | "output_path"
        | "working_directory" | "original" | "evidence" => {
            value.as_str().is_none_or(super::relative_file)
        }
        "signature" => !proof,
        _ => !protected_field(&key) && !runtime_field(&key),
    }
}

fn protected_field(key: &str) -> bool {
    matches!(
        key,
        "owner_proof_id"
            | "proof_id"
            | "private_key"
            | "api_key"
            | "password"
            | "private_seed"
            | "owner_transport_key"
            | "recovery_seed"
            | "authorization"
            | "owner_signature"
            | "proof_signature"
            | "auth_signature"
            | "command_signature"
            | "signed_url"
            | "upload_url"
            | "download_url"
            | "socket"
            | "socket_path"
            | "endpoint"
            | "url_handle"
            | "locator"
            | "bucket"
            | "object_id"
            | "object_key"
            | "provider_version"
            | "trash_key"
            | "trash_provider_version"
            | "staged_upload"
            | "staged_uploads"
            | "staging_key"
            | "canonical_path"
            | "declared_path"
            | "absolute_path"
            | "local_path"
            | "selected_path"
            | "root_path"
            | "source_root"
            | "root_ref"
            | "workspace_path"
            | "root_fingerprint"
            | "binding_scope"
            | "callback_url"
            | "callback_destination"
            | "webhook_url"
    )
}

fn runtime_field(key: &str) -> bool {
    matches!(
        key,
        "authority_epoch"
            | "epoch"
            | "grant_generation"
            | "route_generation"
            | "incarnation"
            | "store_incarnation"
            | "session_generation"
            | "sender_generation"
            | "target_generation"
            | "execution_domain"
            | "author_execution_domain"
            | "target_domain"
            | "assistant_grants"
            | "assistant_relay_grants"
            | "sender_authorization_scope"
            | "signed_envelope"
            | "owner_signing_key"
            | "participant_authorization_generations"
            | "recipient_generation"
            | "requester_generation"
            | "provider_effect_id"
            | "visibility_key"
            | "storage_order"
            | "seq"
            | "payload_id"
            | "form_payload_id"
    )
}
