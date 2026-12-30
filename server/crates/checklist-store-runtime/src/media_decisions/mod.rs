//! Media decision service composition.

mod service;

pub use checklist_store_media_decisions::{
    Fault, METHODS, Method, TerminalMediaNotes, check_deletion_projection, project_deletion_result,
    recheck_round_item, target_candidates, ticket_terminated,
};
pub use service::{DeletionProgress, DeletionRun, MediaDecisions, PreparedDeletion};

impl crate::Store {
    /// Dispatch one terminal media trigger or warning page; true when claimed.
    pub async fn terminal_media_turn(&self, owner: uuid::Uuid) -> Result<bool, crate::Error> {
        self.terminal_media_turn_with(owner, &crate::communication::TerminalNotes)
            .await
    }

    pub async fn terminal_media_turn_with(
        &self,
        owner: uuid::Uuid,
        notes: &impl TerminalMediaNotes,
    ) -> Result<bool, crate::Error> {
        checklist_store_media_service::media_decisions::warning_dispatch::terminal_media_turn_with(
            &self.primary,
            &self.admission,
            owner,
            notes,
        )
        .await
    }
}
