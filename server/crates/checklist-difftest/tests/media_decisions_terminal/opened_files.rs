//! CL-844: an agent's deletion, which goes step by step, of a round whose files were opened. A
//! lease keeps its file and no record. A reference from outside refuses at every step.

use crate::deletions::{Deletions, SLICE};
use crate::identity_fixture::PROJECT;
use crate::opened_round::{Lease, Opened, Stored, open_file, opened_round, use_file};
use crate::round_worker::delete;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// The removal takes batches of 64 records in the order of their IDs, which are random. With the ID
/// of the round behind them, these two are always in its first and in its last batch.
const FIRST: &str = "00000000-row-";
const LAST: &str = "zzzzzzzz-decision-";
const BATCH: i64 = 64;

/// A round of three batches with one file for each kind of lease, one of them on a ticket.
async fn opened(worker: &Deletions, title: &str) -> (Opened, Vec<Uuid>) {
    let db = worker.pool();
    let round = opened_round(&worker.h, title).await;
    sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
         SELECT $2||'-m-'||n,$1,1,'media_intake_row',$2,'{}'::jsonb FROM generate_series(1,130) n
         UNION ALL SELECT $3||$2,$1,1,'media_intake_row',$2,'{}'::jsonb
         UNION ALL SELECT $4||$2,$1,1,'media_owner_decision',$2,'{}'::jsonb",
    )
    .bind(PROJECT)
    .bind(round.id())
    .bind(FIRST)
    .bind(LAST)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,title,purged)
         VALUES($1,'kept-ticket','ID-90',1,'Keeps its files',true) ON CONFLICT DO NOTHING",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    let mut files = Vec::new();
    for (ticket, lease) in [
        (None, Lease::Ended),
        (None, Lease::Closed),
        (None, Lease::Running),
        (Some("kept-ticket"), Lease::Ended),
    ] {
        let id = Uuid::new_v4();
        let key = format!("projects/fixture/{id}/take.wav");
        let stored = Stored {
            id,
            bucket: "fixture",
            key: &key,
            size: 12,
            sha256: &[7; 32],
        };
        use_file(db, &round, ticket, &stored).await;
        open_file(db, id, &round.target, lease, None).await;
        files.push(id);
    }
    // An example of this round, whose lease names records of two batches, and one of another round
    // that was shown in this one.
    let [first, last] = [FIRST, LAST].map(|name| format!("{name}{}", round.id()));
    let own = json!({"display_round_id":round.id(),"decision_id":last});
    open_file(db, files[0], &first, Lease::Closed, Some(own)).await;
    let shown = json!({"display_round_id":round.id(),"source_round_id":"another-round"});
    open_file(db, files[0], "another-target", Lease::Closed, Some(shown)).await;
    (round, files)
}

#[checklist_test_pg::pg_test]
async fn a_round_with_opened_files_is_deleted_step_by_step() {
    let worker = Deletions::new(SLICE).await;
    let (round, files) = opened(&worker, "Opened files").await;
    succeeds(&worker, &round).await;
    let db = worker.pool();
    assert_eq!(left(db, round.id()).await, 0);
    let reasons = file_reasons(db, round.id()).await;
    let expected = [
        ("pending", "backup_required"),
        ("pending", "backup_required"),
        ("pending", "reader_hold"),
        ("retained", "kept_with_ticket"),
    ];
    for (file, (state, reason)) in files.iter().zip(expected) {
        let found = reasons.iter().find(|row| row.0 == *file).unwrap();
        assert_eq!((found.1.as_str(), found.2.as_str()), (state, reason));
    }
}

/// The refusal of the release before: the operation has failed at the last step, every record but
/// the round is gone, and the leases still name them.
#[checklist_test_pg::pg_test]
async fn a_deletion_stopped_at_the_last_step_finishes_with_one_command() {
    let worker = Deletions::new(SLICE).await;
    let (round, _) = opened(&worker, "Stopped at the end").await;
    block(&worker, "publish", TICKET, &round.target).await;
    let stopped = delete(&worker.h, &worker.services, &round.round).await;
    assert_eq!(worker.finish(stopped).await.0, "failed");
    unblock(&worker).await;
    let db = worker.pool();
    assert_eq!(phase(db, round.id()).await, "publish");
    assert_eq!(left(db, round.id()).await, 1);
    let named: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.storage_holds WHERE details->>'media_target_id'=$1",
    )
    .bind(&round.target)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(named, 4);

    succeeds(&worker, &round).await;
    assert_eq!(left(db, round.id()).await, 0);
}

const TICKET: (&str, &str) = (
    "ticket",
    "INSERT INTO checklist.tickets(project_id,id,key,revision,title,purged)
     VALUES(NEW.project_id,'blocker','ID-900',1,TG_ARGV[1],true);",
);
const HOLD: (&str, &str) = (
    "storage_hold",
    "INSERT INTO checklist.storage_holds(id,project_id,revision,kind,state,owner_reference_id)
     VALUES('blocker',NEW.project_id,1,'check','active',TG_ARGV[1]);",
);

const OPENS: &str = "INSERT INTO checklist.storage_holds(id,project_id,object_id,revision,kind,state,expires_at,details)
     VALUES('blocker',NEW.project_id,TG_ARGV[1]::uuid,1,'reader','active',clock_timestamp()+interval '10 minutes',
        '{\"media_target_id\":\"fixture\"}');";
const ENDS: &str = "UPDATE checklist.storage_holds SET expires_at=clock_timestamp()
     WHERE object_id=TG_ARGV[1]::uuid;";

/// Between the plan and the fence that compares the files with it, which is one worker turn.
#[checklist_test_pg::pg_test]
async fn a_lease_that_opens_or_ends_after_the_plan_blocks_nothing() {
    let worker = Deletions::new(SLICE).await;
    // The first file has an ended lease, and the third one a running lease.
    for (change, file, reason) in [(OPENS, 0, "reader_hold"), (ENDS, 2, "backup_required")] {
        let (round, files) = opened(&worker, reason).await;
        let file = files[file];
        block(&worker, "visibility", ("lease", change), &file.to_string()).await;
        succeeds(&worker, &round).await;
        let runs = lease_runs(worker.pool(), file).await;
        assert_eq!(runs, reason == "reader_hold", "changed in the window");
        unblock(&worker).await;
        let rows = file_reasons(worker.pool(), round.id()).await;
        let row = rows.iter().find(|row| row.0 == file).unwrap();
        assert_eq!(row.1, "pending");
        assert_ne!(row.2, reason, "the plan is from before the change");
    }
}

async fn lease_runs(db: &PgPool, file: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.storage_holds WHERE object_id=$1 AND state='active'
            AND expires_at>clock_timestamp())",
    )
    .bind(file)
    .fetch_one(db)
    .await
    .unwrap()
}

/// Something from outside that names one record of the round from the step `at` on, the code of
/// the refusal, and how the round is left.
struct Stop {
    at: &'static str,
    blocker: (&'static str, &'static str),
    names: &'static str,
    code: &'static str,
    left: Left,
}

/// Nothing has happened. Or the round is hidden, and each record, all but the last batch, or none
/// but the round itself is there.
#[derive(Clone, Copy, PartialEq)]
enum Left {
    Untouched,
    Hidden,
    LastBatch,
    Round,
}

#[checklist_test_pg::pg_test]
async fn a_reference_from_outside_refuses_at_every_step_and_is_named() {
    let worker = Deletions::new(SLICE).await;
    let named = "MEDIA_ROUND_REFERENCED";
    let changed = "MEDIA_CONTEXT_CHANGED";
    for (at, blocker, names, code, left) in [
        ("records", TICKET, LAST, named, Left::Untouched),
        ("visibility", HOLD, FIRST, changed, Left::Untouched),
        ("strip", TICKET, FIRST, named, Left::Hidden),
        ("remove", HOLD, FIRST, named, Left::Hidden),
        ("remove", TICKET, LAST, named, Left::LastBatch),
        ("publish", HOLD, LAST, named, Left::Round),
    ] {
        let stop = Stop {
            at,
            blocker,
            names,
            code,
            left,
        };
        refuses_at(&worker, &stop).await;
    }
}

async fn refuses_at(worker: &Deletions, stop: &Stop) {
    let (at, kind) = (stop.at, stop.blocker.0);
    let (round, _) = opened(worker, at).await;
    let before = left(worker.pool(), round.id()).await;
    let named = format!("{}{}", stop.names, round.id());
    block(worker, at, stop.blocker, &named).await;
    let first = refused(worker, &round).await;
    assert_eq!(first, (stop.code.into(), kind.into()), "{at}");
    let state = match stop.left {
        Left::Untouched => "canceled",
        _ => "deleting",
    };
    let now = worker.round_state(&round.round).await;
    assert_eq!(now.as_deref(), Some(state), "{at}");
    // The round itself is not in a batch.
    let expected = match stop.left {
        Left::Untouched | Left::Hidden => before,
        Left::LastBatch => before - (before - 2) / BATCH * BATCH,
        Left::Round => 1,
    };
    let after = left(worker.pool(), round.id()).await;
    assert_eq!(after, expected, "{at}");
    goes_on_when_it_has_gone(worker, &round, kind).await;
}

/// The next command finds `blocker` there from the start and names it as well. Without it, one
/// more command deletes the round.
async fn goes_on_when_it_has_gone(worker: &Deletions, round: &Opened, blocker: &str) {
    let again = refused(worker, round).await;
    assert_eq!(again, ("MEDIA_ROUND_REFERENCED".into(), blocker.into()));
    unblock(worker).await;
    succeeds(worker, round).await;
    assert_eq!(left(worker.pool(), round.id()).await, 0);
}

/// Delete the round with one command of the agent.
async fn succeeds(worker: &Deletions, round: &Opened) {
    let operation = delete(&worker.h, &worker.services, &round.round).await;
    let ended = worker.finish(operation).await;
    let refused = refusal(worker, operation).await;
    assert_eq!(ended, ("succeeded".into(), None), "{refused:?}");
}

/// Delete the round, which `blocker` refuses. The code and the type of the record that it names.
async fn refused(worker: &Deletions, round: &Opened) -> (String, String) {
    let operation = delete(&worker.h, &worker.services, &round.round).await;
    let (state, code) = worker.finish(operation).await;
    assert_eq!(state, "failed");
    let details = refusal(worker, operation).await.unwrap();
    assert_eq!(details["record_id"], "blocker", "{details}");
    let kind = details["record_type"].as_str().unwrap().to_owned();
    (code.unwrap(), kind)
}

/// Let `blocker` name `target` in the transaction that brings a deletion to the step `at`.
async fn block(worker: &Deletions, at: &str, (_, insert): (&str, &str), target: &str) {
    let trigger = format!(
        "CREATE FUNCTION checklist.fixture_block() RETURNS trigger LANGUAGE plpgsql AS $block$
         BEGIN
            IF NEW.summary->>'phase'=TG_ARGV[0] AND OLD.summary->>'phase' IS DISTINCT FROM TG_ARGV[0]
            THEN {insert} END IF;
            RETURN NULL;
         END $block$;
         CREATE TRIGGER fixture_block AFTER UPDATE ON checklist.storage_jobs
            FOR EACH ROW EXECUTE FUNCTION checklist.fixture_block('{at}','{target}');"
    );
    let trigger = sqlx::raw_sql(sqlx::AssertSqlSafe(trigger));
    trigger.execute(worker.pool()).await.unwrap();
}

async fn unblock(worker: &Deletions) {
    sqlx::raw_sql(
        "DROP TRIGGER fixture_block ON checklist.storage_jobs;
         DROP FUNCTION checklist.fixture_block();
         DELETE FROM checklist.tickets WHERE id='blocker';
         DELETE FROM checklist.storage_holds WHERE id='blocker';",
    )
    .execute(worker.pool())
    .await
    .unwrap();
}

/// The details of the error receipt of an operation.
pub(crate) async fn refusal(worker: &Deletions, operation: Uuid) -> Option<Value> {
    sqlx::query_scalar(
        "SELECT c.result::jsonb FROM checklist.operations o
         JOIN checklist.commands c ON (c.principal,c.command_id)=(o.principal,o.error_command_id)
         WHERE o.id=$1",
    )
    .bind(operation)
    .fetch_optional(worker.pool())
    .await
    .unwrap()
    .flatten()
}

/// How many records of the round are left, without its content-free marker. A stripped record has
/// lost its link to the round and is known by its state.
async fn left(db: &PgPool, round: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records m WHERE project_id=$1
            AND state IS DISTINCT FROM 'tombstone' AND (state='deleting' OR id=$2 OR round_id=$2 OR item_id IN (
                SELECT id FROM checklist.media_records WHERE project_id=$1 AND round_id=$2))",
    )
    .bind(PROJECT)
    .bind(round)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn phase(db: &PgPool, round: &str) -> String {
    sqlx::query_scalar(
        "SELECT summary->>'phase' FROM checklist.storage_jobs WHERE project_id=$1
            AND media_round_id=$2 AND state='deleting'",
    )
    .bind(PROJECT)
    .bind(round)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn file_reasons(db: &PgPool, round: &str) -> Vec<(Uuid, String, String)> {
    sqlx::query_as(
        "SELECT i.object_id,i.state,i.reason FROM checklist.storage_job_items i
         JOIN checklist.storage_jobs j ON j.id=i.job_id
         WHERE j.project_id=$1 AND j.media_round_id=$2 AND i.section='files'",
    )
    .bind(PROJECT)
    .bind(round)
    .fetch_all(db)
    .await
    .unwrap()
}
