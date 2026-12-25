//! Durable terminal-media warning and archive behavior, and round deletions and suggested answers
//! through the worker.
#[path = "media_decisions_terminal/deletion_previews.rs"]
mod deletion_previews;
#[path = "media_decisions_terminal/deletions.rs"]
mod deletions;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "media_decisions_terminal/only_candidate.rs"]
mod only_candidate;
#[path = "media_decisions_terminal/opened_files.rs"]
mod opened_files;
#[path = "media_decisions_terminal/opened_round.rs"]
mod opened_round;
#[path = "identity_support/owner_scope.rs"]
pub mod owner_scope;
#[path = "identity_support/permit.rs"]
pub mod permit;
#[path = "media_decisions_terminal/receipts.rs"]
mod receipts;
#[path = "media_decisions/round_fixture.rs"]
mod round_fixture;
#[path = "media_decisions_terminal/round_states.rs"]
mod round_states;
#[path = "media_decisions_terminal/round_steps.rs"]
mod round_steps;
#[path = "media_decisions_terminal/round_worker.rs"]
mod round_worker;
#[path = "media_decisions/terminal.rs"]
mod scenarios;
#[path = "media_decisions_terminal/settlement.rs"]
mod settlement;
#[path = "media_decisions_terminal/successor_edits.rs"]
mod successor_edits;
#[path = "media_decisions_terminal/successor_files.rs"]
mod successor_files;
#[path = "media_decisions_terminal/successor_state.rs"]
mod successor_state;
#[path = "media_decisions_terminal/successor_use.rs"]
mod successor_use;
#[path = "media_decisions_terminal/suggestions.rs"]
mod suggestions;
