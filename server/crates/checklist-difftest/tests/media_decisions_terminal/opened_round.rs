//! A round like the real ones: several takes, an agent's suggestion, an intake, and files that
//! were opened (CL-844).

use crate::identity_fixture::{OWNER_ID, PROJECT};
use crate::round_fixture::{RoundFixture, success};
use crate::round_worker::{SLICE, send, services};
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// The statements that open and close a media original in production.
const OPEN: &str =
    include_str!("../../../checklist-store-media-intake/src/engine/grant_original.sql");
const CLOSE: &str = include_str!("../../../checklist-object-operations/src/reads/close_reader.sql");

/// How the lease on an opened file stands when the round is deleted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Lease {
    Ended,
    Closed,
    /// Its transfer grant has ended, and the lease itself goes on.
    Running,
}

/// Where a file lies, and its bytes.
pub(crate) struct Stored<'a> {
    pub(crate) id: Uuid,
    pub(crate) bucket: &'a str,
    pub(crate) key: &'a str,
    pub(crate) size: i64,
    pub(crate) sha256: &'a [u8],
}

/// A closed round with `takes` and the draft target of its first item.
pub(crate) struct Opened {
    pub(crate) round: Value,
    pub(crate) target: String,
}

impl Opened {
    pub(crate) fn id(&self) -> &str {
        self.round["id"].as_str().unwrap()
    }
}

/// Two items with several takes, the agent's suggestion for both, then the owner cancels. The
/// project lets its agents delete.
pub(crate) async fn opened_round(h: &RoundFixture, title: &str) -> Opened {
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let round = json!({"type_id":"fixture-text","title":title});
    let id = h.author(A::RoundCreate, &round).await["id"].clone();
    for takes in [["First", "Second", "Third"].as_slice(), &["Only"]] {
        let take = |text: &&str| json!({"slots":[{"slot_id":"text","text":text}]});
        let candidates: Vec<Value> = takes.iter().map(take).collect();
        let item = json!({"round_id":id,"title":title,"candidates":candidates});
        h.author(A::ItemCreate, &item).await;
    }
    let read = h.header(&id, true).await;
    let rows = read["items"].as_array().unwrap();
    let entry = |row: &Value| {
        json!({"item_id":row["item_id"],"expected_revision":row["expected_revision"],
        "target_id":row["target_id"],"review_basis_signature":row["review_basis_signature"],
        "winner_id":row["candidate_ids"][0]})
    };
    let args = json!({"round_id":id,"expected_revision":read["revision"],
        "observed_context_token":read["observed_context_token"],"disposition":"accepted",
        "items":rows.iter().map(entry).collect::<Vec<_>>()});
    let decisions = &services(h, SLICE).decisions;
    success(send(h, decisions, M::Suggest, &args).await).unwrap();
    let target = rows[0]["target_id"].as_str().unwrap().to_owned();
    let revision = &h.header(&id, false).await["revision"];
    let cancel = json!({"round_id":id,"reason":"Fixture closed","expected_revision":revision});
    let round = h.author(A::RoundCancel, &cancel).await;
    Opened { round, target }
}

/// Use a file in the round, as its upload, its intake and its target leave it. A file of no
/// ticket has `ticket` NULL.
pub(crate) async fn use_file(
    db: &PgPool,
    round: &Opened,
    ticket: Option<&str>,
    stored: &Stored<'_>,
) {
    sqlx::query(
        "WITH file AS (
            INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
                object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
            VALUES($1,$1,$2,$3,'media',1,1,$4,$5,'take.wav',$6,$7,'available',now(),now()) RETURNING id
         ), captured AS (
            INSERT INTO checklist.media_records(id,project_id,revision,family,round_id,details)
            SELECT id::text||'-row',$2,1,'media_intake_row',$8,jsonb_build_object('object_id',id) FROM file
         )
         INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,
            ticket_id,active)
         SELECT file.id,used.kind,used.id,used.representation,$2,$3,used.active FROM file CROSS JOIN LATERAL (VALUES
            ('object_series',file.id::text,'current',true),
            ('media_intake_row',file.id::text||'-row','original',false),
            ('media_item_target',$9::text,'original',true)
         ) used(kind,id,representation,active)",
    )
    .bind(stored.id)
    .bind(PROJECT)
    .bind(ticket)
    .bind(stored.bucket)
    .bind(stored.key)
    .bind(stored.size)
    .bind(stored.sha256)
    .bind(round.id())
    .bind(&round.target)
    .execute(db)
    .await
    .unwrap();
}

/// Open a file for `target` and bring its lease into the state `lease`. An approved example also
/// names the records that it was shown with.
pub(crate) async fn open_file(
    db: &PgPool,
    file: Uuid,
    target: &str,
    lease: Lease,
    example: Option<Value>,
) -> String {
    let hold = Uuid::new_v4().to_string();
    let mut details = json!({"media_target_id":target,"object_version":1,"sha256":"0".repeat(64)});
    if let Some(example) = example {
        details["media_example"] = example;
    }
    let grant = Uuid::new_v4();
    sqlx::query(OPEN)
        .bind(&hold)
        .bind(PROJECT)
        .bind(file)
        .bind("fixture-reader")
        .bind(60_f64)
        .bind(details)
        .bind(grant)
        .bind([7_u8; 32].as_slice())
        .bind(1_i64)
        .bind(json!({"fixture":true}))
        .bind(12_i64)
        .bind(OWNER_ID)
        .bind(1_i64)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.transfer_grants SET created_at=created_at-interval '1 hour',
            expires_at=expires_at-interval '1 hour' WHERE id=$1",
    )
    .bind(grant)
    .execute(db)
    .await
    .unwrap();
    match lease {
        Lease::Ended => end_lease(db, &hold).await,
        Lease::Closed => {
            let close = sqlx::query(CLOSE).bind(&hold).bind("released");
            close.execute(db).await.unwrap();
        }
        Lease::Running => {}
    }
    hold
}

pub(crate) async fn end_lease(db: &PgPool, hold: &str) {
    sqlx::query("UPDATE checklist.storage_holds SET expires_at=clock_timestamp() WHERE id=$1")
        .bind(hold)
        .execute(db)
        .await
        .unwrap();
}
