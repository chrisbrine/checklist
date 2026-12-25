use std::sync::{Arc, Mutex};
use tokio::time::Instant;

/// Coordinates socket idle timing with the registry's receipt wait deadline.
#[derive(Clone, Default)]
pub struct ReceiptWaitDeadline(Arc<Mutex<ReceiptWaitState>>);

#[derive(Default)]
pub enum ReceiptWaitState {
    #[default]
    Idle,
    Waiting,
    Finished(Instant),
}

pub struct ActiveReceiptWait<'a> {
    tracker: &'a ReceiptWaitDeadline,
}

impl ReceiptWaitDeadline {
    pub fn begin(&self) -> ActiveReceiptWait<'_> {
        *self.0.lock().expect("receipt wait deadline") = ReceiptWaitState::Waiting;
        ActiveReceiptWait { tracker: self }
    }

    pub fn transport_state(&self) -> ReceiptWaitState {
        let mut state = self.0.lock().expect("receipt wait deadline");
        match *state {
            ReceiptWaitState::Waiting => ReceiptWaitState::Waiting,
            _ => std::mem::take(&mut *state),
        }
    }
}

impl Drop for ActiveReceiptWait<'_> {
    fn drop(&mut self) {
        *self.tracker.0.lock().expect("receipt wait deadline") =
            ReceiptWaitState::Finished(Instant::now());
    }
}
