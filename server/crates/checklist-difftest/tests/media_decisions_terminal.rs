//! Durable terminal-media warning and archive behavior, and round deletions and suggested answers
//! through the worker.
#[path = "media_decisions_terminal/deletions.rs"]
mod deletions;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "media_decisions_terminal/only_candidate.rs"]
mod only_candidate;
#[path = "media_decisions_terminal/receipts.rs"]
mod receipts;
#[path = "media_decisions/round_fixture.rs"]
mod round_fixture;
#[path = "media_decisions/terminal.rs"]
mod scenarios;
#[path = "media_decisions_terminal/settlement.rs"]
mod settlement;
#[path = "media_decisions_terminal/suggestions.rs"]
mod suggestions;
