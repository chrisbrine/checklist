use super::*;

#[test]
fn accepted_operation_wire_samples() {
    for (contract, state) in [
        ("work-authority-operation", OperationState::Queued),
        ("batch-review-operation", OperationState::Running),
    ] {
        let (mut receipt, _, _) = queued_receipt(2);
        receipt.command_id = uuid::Uuid::new_v4().to_string();
        let ReceiptOutcome::Operation(operation) = &mut receipt.outcome else {
            unreachable!("test operation")
        };
        operation.id = uuid::Uuid::new_v4();
        operation.state = state;
        let (status, data) = wire_receipt(receipt, true, None, None);
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(data["operation_id"], data["data"]["id"]);
        assert_eq!(data["data"]["revision"], 2);
        println!(
            "CHECKLIST_SCHEMA_SAMPLE {}",
            json!({"contract":contract,"data":data})
        );
    }
}

pub(super) fn queued_receipt(revision: i64) -> BoundReceipt {
    let receipt = Receipt {
        command_id: COMMAND_ID.into(),
        outcome: ReceiptOutcome::Operation(Operation {
            id: uuid::Uuid::nil(),
            revision,
            state: OperationState::Queued,
            outcome_unknown: false,
            recoverable: false,
        }),
    };
    (receipt, None, None)
}
