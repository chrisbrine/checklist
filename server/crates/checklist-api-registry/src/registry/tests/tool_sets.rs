//! CL-638: the listed tools follow the caller's live grants, each listed tool names its
//! set first, Admin tools appear and work once granted, and a guessed method stays
//! refused while its grant is absent.
use super::{Fixture, JSON, PROJECT, WORKER};
use checklist_domain::catalog_rules::tool_set;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Capabilities of a routine worker; `project_list` also grants the operation reads.
const ROUTINE: [&str; 4] = [
    "project_list",
    "task_context",
    "session_inbox",
    "message_ack",
];
/// Admin capabilities and the tools that they list.
const ADMIN: [(&str, &str); 2] = [
    ("policy_get", "policy_get"),
    ("settings_read", "project_settings_get"),
];

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let token = fixture.agent(WORKER, "worker", &ROUTINE).await;
    let routine = listed(&fixture, &token).await;
    let missing: Vec<_> = [
        "task_context",
        "session_inbox",
        "message_ack",
        "operation_wait",
    ]
    .into_iter()
    .filter(|name| !routine.contains(*name))
    .collect();
    assert!(missing.is_empty(), "{missing:?} not listed: {routine:?}");
    assert_admin_refused(&fixture, &token, &routine).await;
    let mut capabilities = ROUTINE.to_vec();
    capabilities.extend(ADMIN.map(|(capability, _)| capability));
    grant(&fixture, &capabilities).await;
    assert_admin_granted(&fixture, &token, &routine).await;
    revoke_admin(&fixture).await;
    assert_eq!(listed(&fixture, &token).await, routine);
    assert_admin_refused(&fixture, &token, &routine).await;
}

/// After the grant the Admin tools are listed beside the routine ones and work.
async fn assert_admin_granted(fixture: &Fixture, token: &str, routine: &BTreeSet<String>) {
    let granted = listed(fixture, token).await;
    assert!(granted.is_superset(routine));
    for (_, name) in ADMIN {
        assert!(granted.contains(name), "{name} not listed after the grant");
        let reply = fixture
            .call(token, name, json!({"project_id":PROJECT}), JSON, "")
            .await;
        assert!(reply.get("error").is_none(), "{name}: {reply}");
    }
}

async fn assert_admin_refused(fixture: &Fixture, token: &str, listed: &BTreeSet<String>) {
    for (_, name) in ADMIN {
        assert!(!listed.contains(name), "{name} listed without its grant");
        let reply = fixture
            .call(token, name, json!({"project_id":PROJECT}), JSON, "")
            .await;
        assert_eq!(reply["error"]["code"], "FORBIDDEN", "{name}: {reply}");
    }
}

/// The listed tool names; every listed tool starts its description with its set label.
async fn listed(fixture: &Fixture, token: &str) -> BTreeSet<String> {
    let catalog = fixture
        .rpc(token, "tools/list", None, json!({}), (JSON, ""))
        .await;
    let tools = catalog["result"]["tools"].as_array().expect("tool list");
    tools
        .iter()
        .map(|tool| {
            let name = tool["name"].as_str().unwrap();
            let set = tool_set(name).unwrap_or_else(|| panic!("{name} has no set"));
            let description = tool["description"].as_str().unwrap_or_default();
            assert!(
                description.starts_with(&format!("{}: ", set.label())),
                "{name}: {description}"
            );
            name.to_owned()
        })
        .collect()
}

/// Replace the live capabilities of every layer of the worker's grant: the broker
/// attestation, the machine, workspace and session grants.
async fn grant(fixture: &Fixture, capabilities: &[&str]) {
    let capabilities: Value = json!(capabilities);
    let machine = format!("{WORKER}-machine");
    sqlx::query(
        "UPDATE checklist.project_grants SET capabilities=$3
         WHERE project_id=$1 AND issuer_id IN ($2,$4)",
    )
    .bind(PROJECT)
    .bind(WORKER)
    .bind(&capabilities)
    .bind(&machine)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.identity_workspace_capabilities SET capabilities=$2 WHERE workspace_id=$1",
    )
    .bind(format!("{WORKER}-workspace"))
    .bind(&capabilities)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.identity_broker_sessions
         SET attestation=jsonb_set(attestation,'{capabilities}',$2) WHERE session_id=$1",
    )
    .bind(WORKER)
    .bind(&capabilities)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

/// Withdraw the Admin capabilities from the session's project grant only, as a
/// revocation does; the other layers still allow them.
async fn revoke_admin(fixture: &Fixture) {
    sqlx::query(
        "UPDATE checklist.project_grants SET capabilities=$3 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(WORKER)
    .bind(json!(ROUTINE))
    .execute(&fixture.pool)
    .await
    .unwrap();
}
