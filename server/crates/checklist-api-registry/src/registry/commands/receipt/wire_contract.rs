use super::*;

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
