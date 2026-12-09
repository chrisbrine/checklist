use crate::ReceiptBody;
use checklist_store_events::EventDraft;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemovalScope {
    Store,
    Project,
}

impl RemovalScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Store => "store",
            Self::Project => "project",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Terminal {
    Success(ReceiptBody),
    Failure {
        code: String,
        body: Option<ReceiptBody>,
    },
}

pub enum CommandOutcome {
    Complete(Terminal),
    /// Persist authorized maintenance after the caller rolls back the failed domain work.
    RejectAfterMaintenance {
        code: String,
        body: Option<ReceiptBody>,
    },
    Queue {
        intent: ReceiptBody,
    },
}

/// A callback holds only database locks. Do external preparation before
/// calling the store, and admit external effects through the queue fence.
pub struct TransactionWork<T> {
    pub outcome: T,
    pub events: Vec<EventDraft>,
    pub wake_jobs: bool,
    pub protected_refcount: i32,
}

impl<T> TransactionWork<T> {
    pub fn new(outcome: T) -> Self {
        Self {
            outcome,
            events: Vec::new(),
            wake_jobs: false,
            protected_refcount: 0,
        }
    }
}
