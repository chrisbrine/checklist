//! Authentication checks, command proofs, receipts and durable operations.

mod authority;
mod commands;
mod operation_binding;
mod operations;
mod proof;

pub(crate) use authority::{CommandScope, DesignatedProject, check_caller, designated_request_method};
pub use authority::{Access, Authorize, Caller, IssuerKind, Scope};
pub use commands::{
    Command, CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Terminal,
    TransactionWork,
};
pub(crate) use operations::restore_operations;
pub use operations::{Interruption, Operation, OperationRun, OperationState};
pub use proof::{Admission, AdmissionKey, CommandDigest, CommandId};
