use super::*;
use serde_json::json;

const PRINCIPAL: &str = "owner";
const ORIGINAL: &str = "00000000-0000-4000-8000-000000000100";

fn fixture(disposition: &str, result: Value) -> (Line, Value) {
    let operation_id = stable_uuid(PRINCIPAL, ORIGINAL);
    let slot = error_slot_id(PRINCIPAL, operation_id);
    let intent = "ab".repeat(32);
    let receipt = Line {
        key: vec![json!(PRINCIPAL), json!(slot)],
        revision: Value::Null,
        disposition: disposition.into(),
        source_ordinal: json!("1"),
        source_epic_payload: Value::Null,
        body: json!({"result": result, "legacy_digest": error_slot_digest(&intent)}),
    };
    let operation = json!({
        "operation_id": operation_id.to_string(), "principal": PRINCIPAL,
        "command_id": ORIGINAL, "error_result_command_id": slot, "digest": intent,
        "state": "failed",
    });
    (receipt, operation)
}

fn proves(row: &Line, operation: &Value) -> bool {
    let Ok(receipt) = ReceiptFields::read(row) else {
        return false;
    };
    proves_error_identity(
        &receipt,
        ORIGINAL,
        stable_uuid(PRINCIPAL, ORIGINAL),
        operation,
    )
}

#[test]
fn retained_operation_errors_require_every_legacy_link() {
    let (row, operation) = fixture(
        "retained",
        json!({"command_id": ORIGINAL, "error": {"code": "NOT_FOUND"}}),
    );
    assert!(proves(&row, &operation));
    for key in [
        "operation_id",
        "principal",
        "command_id",
        "error_result_command_id",
        "digest",
    ] {
        let mut changed = operation.clone();
        changed[key] = json!("different");
        assert!(!proves(&row, &changed), "{key}");
    }
    let mut wrong_slot = fixture("retained", row.body["result"].clone()).0;
    wrong_slot.key[1] = json!(ORIGINAL);
    let mut matching_link = operation.clone();
    matching_link["error_result_command_id"] = json!(ORIGINAL);
    assert!(!proves(&wrong_slot, &matching_link));
    let mut wrong_digest = fixture("retained", row.body["result"].clone()).0;
    wrong_digest.body["legacy_digest"] = json!("cd".repeat(32));
    assert!(!proves(&wrong_digest, &operation));
    let mut success = fixture("retained", row.body["result"].clone()).0;
    success.body["result"] = json!({"command_id": ORIGINAL, "data": {}});
    assert!(!proves(&success, &operation));
    let wrong_reported = fixture(
        "retained",
        json!({"command_id": PRINCIPAL, "error": {"code": "NOT_FOUND"}}),
    )
    .0;
    assert!(!proves(&wrong_reported, &operation));
}

#[test]
fn error_proof_refuses_a_bare_command_even_when_its_slot_and_digest_match() {
    let original = ORIGINAL.replace('-', "");
    let id = stable_uuid(PRINCIPAL, &original);
    let slot = error_slot_id(PRINCIPAL, id);
    let (mut row, mut operation) = fixture(
        "retained",
        json!({"command_id": original, "error": {"code": "NOT_FOUND"}}),
    );
    row.key[1] = json!(slot);
    operation["operation_id"] = json!(id);
    operation["command_id"] = json!(original);
    operation["error_result_command_id"] = json!(slot);
    let receipt = ReceiptFields::read(&row).unwrap();
    assert!(!proves_error_identity(&receipt, &original, id, &operation));
}

#[test]
fn operation_slot_preserves_the_original_failure_or_prune() {
    let (row, operation) = fixture(
        "retained",
        json!({"command_id": ORIGINAL, "error": {"code": "NOT_FOUND", "details": {"reason": "fixture"}}}),
    );
    for state in ["failed", "queued", "running", "succeeded"] {
        let mut operation = operation.clone();
        operation["state"] = json!(state);
        assert!(proves(&row, &operation));
    }
    let receipt =
        super::super::saved_source_receipt(ReceiptFields::read(&row).unwrap(), Uuid::nil());
    assert!(valid_error_result(&receipt, ORIGINAL));
    assert!(!valid_error_result(&receipt, PRINCIPAL));
    assert_eq!(receipt.result.as_ref(), Some(&row.body["result"]));

    for (result, valid) in [
        (json!({"pruned":true}), true),
        (json!({"attachment_read_expired":true}), false),
    ] {
        let (row, _) = fixture("tombstoned", result);
        let receipt =
            super::super::saved_source_receipt(ReceiptFields::read(&row).unwrap(), Uuid::nil());
        assert_eq!(valid_error_result(&receipt, ORIGINAL), valid);
        assert!(receipt.result.is_none());
    }
}
