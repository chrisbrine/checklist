//! Pass 36 (CL-663): a worker finishes a ticket after losing its conversation context.
//!
//! A disposable PostgreSQL 19 board runs the production registry over loopback HTTPS with the
//! ObjectStack transfer edge. Enrolled container sessions use the installed MCP client
//! (`checklist-client` `Mcp`, TLS pinned to a one-off CA). The worker starts with only the
//! project reference, creates Ready work, claims it from one `my_work` read, checkpoints, asks
//! a blocking owner question, receives a change, loses all context twice and recovers each
//! time from one `work_resume` read, then supplies proof and reaches an independent pass.
//! The owner answers only on the signed owner route; no answer is written to the store
//! directly. Each run prints its call and decision log.

#[path = "pass36_worker_resume/agent.rs"]
mod agent;
#[path = "pass36_worker_resume/board.rs"]
mod board;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass36_worker_resume/owner.rs"]
mod owner;
#[path = "pass36_support/https.rs"]
mod pass36_https;
#[path = "pass36_worker_resume/proof.rs"]
mod proof;
#[path = "pass36_worker_resume/question.rs"]
mod question;
#[path = "pass36_worker_resume/resume.rs"]
mod resume;
#[path = "workflow_effort/s3_stub.rs"]
mod s3_stub;
#[path = "pass36_worker_resume/start.rs"]
mod start;

use resume::Expected;

#[tokio::test]
async fn worker_finishes_a_ticket_after_losing_context() {
    let board = board::Board::open().await;
    let caller = board.session("w36-worker").await;
    let mut worker = board.connect("worker", &caller);
    start::idle_startup(&mut worker).await;
    let created = start::create_ready(&mut worker).await;
    let (ticket, token) = start::claim_from_my_work(&mut worker, created).await;
    let request = question::ask(&mut worker, &ticket, &token).await;
    question::unanswered(&board, (&mut worker, &caller), &ticket, &request).await;
    let coordinator = board.session("w36-coordinator").await;
    let mut coordinator = board.connect("coordinator", &coordinator);
    let direction = question::change(&board, &mut coordinator, &ticket).await;
    question::answer(&board, &mut worker, &request).await;
    // Context loss: the conversation's connection, token, revisions and cursors are gone.
    drop(worker);
    let expected = Expected {
        ticket: &ticket,
        request: &request,
        direction: &direction,
        lost_token: &token,
    };
    resume::same_session(&board, &caller, &expected).await;
    let (mut fresh, fresh_caller, claim) = resume::fresh_session(&board, &expected).await;
    let submitted = proof::submit(&board, (&mut fresh, &fresh_caller), &ticket, &claim).await;
    proof::review(&board, &mut fresh, &ticket, &submitted).await;
    board.trace.print();
}
