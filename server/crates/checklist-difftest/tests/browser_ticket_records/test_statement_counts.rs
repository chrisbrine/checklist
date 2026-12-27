//! Fixed SQL statement-count ceiling proofs for CL-921 (`SubmissionDetail` with 1 vs 200 files,
//! and bounded statement counts across all 11 reads regardless of page size).

use crate::{
    fixtures::PROJECT,
    pg_counter::Measured,
    reader::{self, LOGIN, ORIGIN, Reader},
    seed_records,
};
use checklist_domain::{browser_selector, identity::BrowserCapability};
use checklist_store_core::DraftReadiness;
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserReadSpec, BrowserRequest,
        browser_protocol::{ReadKind, ReadPath, ReadQuery},
    },
};

pub(crate) async fn run() {
    let m = Measured::new().await;
    seed_records::seed_full(&m.f).await;
    seed_records::seed_bulk_submission(&m.f, "ticket-one", "manifest-1", 1).await;
    seed_records::seed_bulk_submission(&m.f, "ticket-one", "manifest-200", 200).await;
    let full = reader::enroll_all(&m.f).await;

    assert_submission_detail_o1_statement_count(&m, &full).await;
    assert_all_eleven_within_statement_ceilings(&m, &full).await;
}

fn browser_req(reader: &Reader) -> BrowserRequest {
    BrowserRequest {
        access: reader.credentials.access_token.clone(),
        login: LOGIN.to_owned(),
        origin: ORIGIN.to_owned(),
        session: reader.session.clone(),
    }
}

async fn measure_read(
    m: &Measured,
    reader: &Reader,
    spec: (ReadKind, BrowserCapability, &str, Option<&str>),
    raw_query: Option<&str>,
) -> usize {
    let (kind, capability, object, item) = spec;
    let key = CursorKey::new(1, [77; 32]);
    let sel = browser_selector::encode(PROJECT).unwrap();
    let query = ReadQuery::parse(kind, raw_query).unwrap();
    let readiness: DraftReadiness = |_, _, _, _| Box::pin(async { Ok(true) });
    let make = || BrowserReadSpec {
        path: ReadPath {
            kind,
            project: Some(&sel),
            object: Some(object),
            item,
        },
        query: &query,
        capability,
        validator: None,
        draft_readiness: readiness,
    };
    let access = m.f.service.project_access();
    // Warm prepared statements on the single pooled connection, then measure cleanly.
    access
        .browser_rich(browser_req(reader), &key, make())
        .await
        .unwrap();
    m.reset();
    access
        .browser_rich(browser_req(reader), &key, make())
        .await
        .unwrap();
    m.statements()
}

async fn assert_submission_detail_o1_statement_count(m: &Measured, full: &Reader) {
    let cap = BrowserCapability::TicketDetailRead;
    let stmts_1 = measure_read(
        m,
        full,
        (
            ReadKind::SubmissionDetail,
            cap,
            "ticket-one",
            Some("manifest-1"),
        ),
        None,
    )
    .await;
    let stmts_200 = measure_read(
        m,
        full,
        (
            ReadKind::SubmissionDetail,
            cap,
            "ticket-one",
            Some("manifest-200"),
        ),
        None,
    )
    .await;
    assert_eq!(
        stmts_200, stmts_1,
        "200-file submission ({stmts_200}) must execute exact same statement count as 1-file ({stmts_1})"
    );
    assert!(
        stmts_200 <= 16,
        "SubmissionDetail exceeded fixed ceiling (<= 16): got {stmts_200}"
    );
}

struct CeilingCase {
    label: &'static str,
    kind: ReadKind,
    cap: BrowserCapability,
    object: &'static str,
    item: Option<&'static str>,
    ceiling: usize,
}

const fn case(
    label: &'static str,
    kind: ReadKind,
    cap: BrowserCapability,
    object: &'static str,
    item: Option<&'static str>,
    ceiling: usize,
) -> CeilingCase {
    CeilingCase {
        label,
        kind,
        cap,
        object,
        item,
        ceiling,
    }
}

const CEILING_CASES: &[CeilingCase] = {
    use BrowserCapability::{TicketDetailRead as D, TicketsRead as T};
    use ReadKind::*;
    &[
        case("TriageStays", TriageStays, T, "triage", None, 14),
        case("TriageBatches", TriageBatches, D, "triage", None, 14),
        case("BatchDetail", BatchDetail, D, "batch-1", None, 15),
        case("TicketRequests", TicketRequests, D, "ticket-one", None, 14),
        case("TicketHealth", TicketHealth, D, "ticket-one", None, 15),
        case("EarlierFiles", EarlierFiles, D, "ticket-one", None, 14),
        case("TicketSources", TicketSources, D, "ticket-one", None, 14),
        case("Submissions", Submissions, D, "ticket-one", None, 14),
        case(
            "SubmissionDetail",
            SubmissionDetail,
            D,
            "ticket-one",
            Some("manifest"),
            16,
        ),
        case("Note", Note, D, "owner-note", None, 14),
        case("NoteDeliveries", NoteDeliveries, D, "owner-note", None, 14),
    ]
};

async fn assert_all_eleven_within_statement_ceilings(m: &Measured, full: &Reader) {
    for c in CEILING_CASES {
        let count = measure_read(m, full, (c.kind, c.cap, c.object, c.item), None).await;
        assert!(
            count <= c.ceiling,
            "{}: expected <= {} statements, got {count}",
            c.label,
            c.ceiling
        );
    }
}
