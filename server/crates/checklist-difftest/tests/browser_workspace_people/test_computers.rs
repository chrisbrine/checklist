use crate::{
    fixtures::{Fixture, PROJECT, sign_command},
    helpers::{
        assert_status_code, browser_json, enroll_agent_pair, find_row, get_browser, owner_json,
        selector, start_people_fixture,
    },
    net::Http,
    reader::Reader,
    seed_people::{MACHINE_REPORTED, MACHINE_VERIFIED},
};
use axum::http::StatusCode;
use checklist_domain::identity::{MachineHost, MachinePlatform};
use checklist_store_identity::host_report::report_machine_host;
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use uuid::Uuid;

fn display_selector(kind: &str, id: &str) -> String {
    use std::fmt::Write;
    let input = format!("checklist:people:{kind}:{id}");
    let mut hex = String::new();
    for byte in digest(&SHA256, input.as_bytes()).as_ref() {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

async fn owner_associate(f: &Fixture) -> MachineHost {
    let computer_id = sqlx::query_scalar(
        "SELECT physical_host_id FROM checklist.identity_machines WHERE issuer_id=$1",
    )
    .bind(MACHINE_REPORTED)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let host = MachineHost {
        computer_id,
        name: "Owner desk".into(),
        platform: MachinePlatform::Linux,
    };
    let args = json!({"issuer_id":MACHINE_VERIFIED, "host":host});
    let signed = sign_command(f, "POST /v1/auth/issuers/{issuer_id}/host", None, &args).await;
    f.service
        .associate_host(
            &f.owner.access_token,
            signed.mutation(),
            MACHINE_VERIFIED,
            host.clone(),
        )
        .await
        .unwrap();
    host
}

async fn report_name(f: &Fixture, host: &mut MachineHost, name: &str) {
    host.name = name.to_owned();
    let mut tx = f.pool.begin().await.unwrap();
    report_machine_host(&mut tx, MACHINE_REPORTED, 1, host)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

fn assert_display_only(reply: &Value, computer: Uuid) {
    let serialized = reply.to_string();
    for hidden in [MACHINE_VERIFIED, MACHINE_REPORTED, &computer.to_string()] {
        assert!(
            !serialized.contains(hidden),
            "private computer identity leaked"
        );
    }
}

async fn shared_computer(
    f: &Fixture,
    http: &Http,
    reader: &Reader,
    host: &MachineHost,
    source: &str,
) -> String {
    let path = format!(
        "/v1/agents/roster?view=work&project_id={}",
        selector(PROJECT)
    );
    let (browser, _) = browser_json(http, reader, &path).await;
    assert_eq!(browser, owner_json(http, f, &path).await.0);
    assert_display_only(&browser, host.computer_id);
    let rows = browser["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["id"], "unknown");
    let row = &rows[0];
    assert_eq!(row["label"], host.name);
    assert_eq!(row["name_source"], source);
    assert_eq!(row["session_count"], "3");
    let nested = row["sessions"].as_array().unwrap();
    assert_eq!(nested.len(), 3);
    for session in ["sess-working", "sess-recent", "sess-orch"] {
        assert_eq!(find_row(nested, session)["machine_id"], row["id"]);
    }
    row["id"].as_str().unwrap().to_owned()
}

async fn check_expansion(f: &Fixture, http: &Http, reader: &Reader, computer: Uuid, id: &str) {
    let project = selector(PROJECT);
    let path = format!("/v1/agents?project_id={project}&view=work&machine_id={id}");
    let (browser, _) = browser_json(http, reader, &path).await;
    assert_eq!(browser, owner_json(http, f, &path).await.0);
    assert_display_only(&browser, computer);
    let rows = browser["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for session in ["sess-working", "sess-recent", "sess-orch", "sess-quiet"] {
        assert_eq!(find_row(rows, session)["machine_id"], id);
    }
    let first = browser_json(http, reader, &format!("{path}&limit=1"))
        .await
        .0;
    let token = first["data"]["next_cursor"].as_str().unwrap();
    let link = format!("{path}&limit=1&cursor={token}");
    let second = browser_json(http, reader, &link).await.0;
    assert_eq!(second["data"]["rows"][0], rows[1]);
    let other = link.replace(id, "unknown");
    assert_status_code(
        get_browser(http, reader, &other).await,
        StatusCode::CONFLICT,
        Some("CURSOR_RESET"),
        "cross-computer cursor",
    )
    .await;
    let raw = path.replace(id, MACHINE_VERIFIED);
    assert_eq!(
        browser_json(http, reader, &raw).await.0["data"]["rows"],
        json!([])
    );
}

#[checklist_test_pg::pg_test]
async fn two_issuers_one_computer_and_current_name_provenance() {
    let (f, http, _running) = start_people_fixture().await;
    let (reader, _) = enroll_agent_pair(&f, 97).await;
    let project = selector(PROJECT);
    let legacy = format!("/v1/agents/roster?project_id={project}");
    let (plain, _) = browser_json(&http, &reader, &legacy).await;
    let original = plain["data"]["rows"].as_array().unwrap();
    assert_eq!(
        find_row(original, MACHINE_VERIFIED)["label"],
        "Verified Mac"
    );
    let (work, _) = browser_json(&http, &reader, &format!("{legacy}&view=work")).await;
    assert_eq!(
        work["data"]["rows"][1]["id"],
        display_selector("legacy", MACHINE_VERIFIED)
    );
    let mut host = owner_associate(&f).await;
    let id = shared_computer(&f, &http, &reader, &host, "verified").await;
    assert_eq!(id, display_selector("host", &host.computer_id.to_string()));
    assert_eq!(work["data"]["rows"][0]["id"], id);
    check_expansion(&f, &http, &reader, host.computer_id, &id).await;
    for name in ["Machine desk", "Owner desk"] {
        report_name(&f, &mut host, name).await;
        assert_eq!(
            shared_computer(&f, &http, &reader, &host, "reported").await,
            id
        );
    }
}
