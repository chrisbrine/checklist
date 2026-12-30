//! Tests for per-run cap carry-over, `all_open` vs `only_new`, and dry-run preview (§4.4).

use std::collections::BTreeMap;

use checklist_integration_core::{
    CredentialKind, ExternalScope, ExternalVisibility, FakeItemRecord, LinkFilterConfig, StartMode,
};
use time::{Duration, OffsetDateTime};

use super::builders::{fake_edge_credential, make_github_item, valid_fake_config};
use super::driver::{IntakeLinkRequest, IntakeTestService, PreviewLinkRequest};
use super::fixture::IntakeFixture;

#[checklist_test_pg::integration_test]
async fn per_run_cap_carries_over_across_checks_without_loss() {
    let fx = IntakeFixture::open().await;
    let conn_id = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let link_id = fx
        .seed_link(
            &conn_id,
            ("github", "github.com", "acme/cap"),
            StartMode::AllOpen,
            2,
        )
        .await;
    let service = build_cap_service(&fx, &conn_id);
    assert_cap_carry_over_sequence(&fx, &service, &link_id).await;
    fx.teardown().await;
}

fn build_cap_service(fx: &IntakeFixture, conn_id: &str) -> IntakeTestService {
    let base = OffsetDateTime::now_utc() - Duration::hours(1);
    let records: Vec<_> = (1..=5)
        .map(|i| FakeItemRecord {
            item: make_github_item(
                "acme/cap",
                &i.to_string(),
                &format!("Cap item {i}"),
                "Body",
                base + Duration::minutes(i),
            ),
            is_pull_request: false,
            deleted_or_transferred: false,
        })
        .collect();
    let mut cfg = valid_fake_config("tok", "github.com", "acme/cap", records, BTreeMap::new());
    cfg.scope_etags
        .insert("acme/cap".into(), "\"etag-v1\"".into());
    fx.build_github_service(conn_id, cfg)
}

async fn assert_cap_carry_over_sequence(
    fx: &IntakeFixture,
    service: &IntakeTestService,
    link_id: &str,
) {
    for (corr, expected) in [
        ("r1", (2, 3, false)),
        ("r2", (2, 1, false)),
        ("r3", (1, 0, true)),
        ("r4", (0, 0, false)),
    ] {
        let rep = service
            .intake_link(&IntakeLinkRequest::new(link_id, corr))
            .await
            .unwrap();
        assert_eq!((rep.new, rep.carried_over, rep.cursor_advanced), expected);
    }
    assert_eq!(
        fx.count_table("SELECT count(*) FROM checklist.tickets WHERE project_id = 'proj-intake'")
            .await,
        5
    );
}

#[checklist_test_pg::integration_test]
async fn start_mode_only_new_and_dry_run_preview_create_zero_containers() {
    let fx = IntakeFixture::open().await;
    let conn_id = fx
        .seed_connection("github", "github.com", CredentialKind::FineGrainedPat)
        .await;
    let now = OffsetDateTime::now_utc();
    let service = build_only_new_service(&fx, &conn_id, now);
    assert_preview_counts_zero_rows(&fx, &service, &conn_id, now).await;

    let link_id = fx
        .seed_link(
            &conn_id,
            ("github", "github.com", "acme/new"),
            StartMode::OnlyNew,
            25,
        )
        .await;
    let rep = service
        .intake_link(&IntakeLinkRequest::new(&link_id, "run-only"))
        .await
        .unwrap();
    assert_eq!((rep.new, rep.skipped), (1, 1));
    assert_eq!(rep.created[0].external_id, "2");
    assert!(fx.store.get_link(&link_id).await.unwrap().start_mode_locked);
    fx.teardown().await;
}

fn build_only_new_service(
    fx: &IntakeFixture,
    conn_id: &str,
    now: OffsetDateTime,
) -> IntakeTestService {
    let cfg = valid_fake_config(
        "tok",
        "github.com",
        "acme/new",
        vec![
            FakeItemRecord {
                item: make_github_item(
                    "acme/new",
                    "1",
                    "Pre-existing",
                    "Old",
                    now - Duration::hours(2),
                ),
                is_pull_request: false,
                deleted_or_transferred: false,
            },
            FakeItemRecord {
                item: make_github_item(
                    "acme/new",
                    "2",
                    "Brand new",
                    "New",
                    now + Duration::minutes(5),
                ),
                is_pull_request: false,
                deleted_or_transferred: false,
            },
        ],
        BTreeMap::new(),
    );
    fx.build_github_service(conn_id, cfg)
}

async fn assert_preview_counts_zero_rows(
    fx: &IntakeFixture,
    service: &IntakeTestService,
    conn_id: &str,
    now: OffsetDateTime,
) {
    let all_open = service
        .preview_link_intake(&make_preview_req(conn_id, StartMode::AllOpen, now))
        .await
        .unwrap();
    assert_eq!(
        (
            all_open.matching_count,
            all_open.is_lower_bound,
            all_open.already_imported
        ),
        (2, false, 0)
    );
    let only_new = service
        .preview_link_intake(&make_preview_req(conn_id, StartMode::OnlyNew, now))
        .await
        .unwrap();
    assert_eq!(only_new.matching_count, 1);
    let total_rows = fx
        .count_table("SELECT count(*) FROM checklist.tickets WHERE project_id = 'proj-intake'")
        .await
        + fx.count_table("SELECT count(*) FROM checklist.triages WHERE project_id = 'proj-intake'")
            .await
        + fx.count_table(
            "SELECT count(*) FROM checklist.external_items WHERE project_id = 'proj-intake'",
        )
        .await;
    assert_eq!(total_rows, 0);
}

fn make_preview_req(
    conn_id: &str,
    start_mode: StartMode,
    now: OffsetDateTime,
) -> PreviewLinkRequest {
    PreviewLinkRequest {
        provider_id: "github".into(),
        scope: ExternalScope {
            canonical_id: "acme/new".into(),
            display_name: "acme/new".into(),
            visibility: ExternalVisibility::Private,
            host: "github.com".into(),
            metadata: BTreeMap::new(),
        },
        credential: fake_edge_credential(conn_id),
        filters: LinkFilterConfig::default(),
        start_mode,
        initial_cutoff_at: Some(now),
        correlation_id: "prev".into(),
        observed_at: now,
        max_pages: 5,
    }
}
