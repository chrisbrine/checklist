//! Exercise the published argument contract against the assembled MCP handlers.

use super::*;
use checklist_domain::catalog_rules::ignored_field;
use serde_json::Map;
use std::collections::{BTreeMap, BTreeSet};

mod catalog_probe;
mod exceptions;
mod inbox_paging;
mod live;
mod live_policy;
mod mutations;
mod operations;
mod samples;

use operations::imports;
pub(super) use operations::object_services;

const TICKET: &str = "schema-ticket";
const EPIC: &str = "schema-epic";
const TRIAGE: &str = "schema-triage";

pub(super) async fn run() {
    let Some(fixture) = Fixture::start_with_objects(false, true).await else {
        return;
    };
    let worker = fixture.agent(WORKER, "worker", &["full"]).await;
    // A second enrolled worker is the target of a handoff or delegation.
    let sender = fixture.agent(REVIEWER, "worker", &["full"]).await;
    let catalog = catalog(&fixture, &worker).await;
    assert_eq!(
        catalog.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        checklist_api_catalog::tools()
            .iter()
            .map(|tool| tool.name)
            .collect::<BTreeSet<_>>(),
        "the fixture must exercise the entire registry"
    );
    let mcp = Mcp {
        fixture: &fixture,
        worker: &worker,
        catalog,
        operations: operations::Operations::new(&fixture),
    };
    lists(&mcp).await;
    notes(&mcp).await;
    inbox_paging::check(&mcp, &sender).await;
    requests(&mcp).await;
    policy_revision_guards(&mcp).await;
    epic_cleanup(&mcp).await;
    imports(&mcp).await;
    catalog_probe::probe(&mcp).await;
    mutations::check(&mcp).await;
}

struct Mcp<'a> {
    fixture: &'a Fixture,
    worker: &'a str,
    catalog: BTreeMap<String, Value>,
    operations: operations::Operations,
}

impl Mcp<'_> {
    fn input(&self, tool: &str, fields: Value) -> Value {
        let schema = &self.catalog[tool]["inputSchema"];
        let mut fields = fields.as_object().unwrap().clone();
        for field in schema["required"].as_array().unwrap() {
            match field.as_str().unwrap() {
                "project_id" => {
                    fields.insert("project_id".into(), json!(PROJECT));
                }
                "command_id" => {}
                field => assert!(fields.contains_key(field), "{tool} requires {field}"),
            }
        }
        // Ignored compatibility arguments are unpublished (CL-638) but still accepted.
        let read_only = self.catalog[tool]["annotations"]["readOnlyHint"] == true;
        assert!(
            fields
                .keys()
                .all(|key| schema["properties"].get(key).is_some()
                    || ignored_field(tool, read_only, key)),
            "{tool}: {fields:?}"
        );
        Value::Object(fields)
    }

    async fn read(&self, tool: &str, fields: Value) -> Value {
        self.fixture
            .call(self.worker, tool, self.input(tool, fields), JSON, "")
            .await
    }

    async fn write(&self, tool: &str, fields: Value) -> Value {
        self.fixture
            .admitted_call(self.worker, tool, self.input(tool, fields), (JSON, ""))
            .await
            .0
    }
}

async fn catalog(fixture: &Fixture, worker: &str) -> BTreeMap<String, Value> {
    let reply = fixture
        .rpc(worker, "tools/list", None, Value::Null, (JSON, ""))
        .await;
    reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["name"].as_str().unwrap().to_owned(), row.clone()))
        .collect()
}

fn compat() -> Value {
    json!({"command_id":Uuid::new_v4(),"expected_revision":1})
}

fn extended(fields: Value, more: Value) -> Value {
    let mut fields: Map<String, Value> = fields.as_object().unwrap().clone();
    fields.extend(more.as_object().unwrap().clone());
    Value::Object(fields)
}

async fn seed(mcp: &Mcp<'_>) {
    let db = &mcp.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.native_conversations
        (issuer_lineage_id,provider,native_conversation_id,session_id)
        SELECT machine_id,provider,native_conversation_id,id FROM checklist.sessions WHERE id=$1",
    )
    .bind(WORKER)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.projects SET next_triage_number=2 WHERE id=$1")
        .bind(PROJECT)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'schema-ready',1,'Ready','queued',0),($1,'schema-active',1,'Active','active',1)",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tags(project_id,id,revision,name,sort_order) VALUES($1,'schema-tag',1,'Fixture',0)")
        .bind(PROJECT)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,$2,'CORE-E0',1,'Schema fixture epic')",
    )
    .bind(PROJECT)
    .bind(EPIC)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
        VALUES($1,$2,'CORE-0',1,$3,'schema-ready','Schema fixture ticket','work','ready'),
              ($1,'schema-other-ticket','CORE-9',1,$3,'schema-ready','Another fixture ticket','work','ready')")
        .bind(PROJECT).bind(TICKET).bind(EPIC).execute(db).await.unwrap();
    sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,'CORE-T1',1,'Fixture triage')")
        .bind(PROJECT).bind(TRIAGE).execute(db).await.unwrap();
    sqlx::query("INSERT INTO checklist.triage_memberships (project_id,id,revision,triage_id,task_id,joined_at,actor)
        VALUES($1,'schema-member',1,$2,$3,statement_timestamp(),$4),
              ($1,'schema-other-member',1,$2,'schema-other-ticket',statement_timestamp(),$4)")
        .bind(PROJECT).bind(TRIAGE).bind(TICKET).bind(WORKER).execute(db).await.unwrap();
}

async fn lists(mcp: &Mcp<'_>) {
    seed(mcp).await;
    let base = mcp.read("task_list", json!({})).await;
    assert_eq!(base["tasks"].as_array().unwrap().len(), 2, "{base}");
    let mut fields = extended(
        compat(),
        json!({
            "archived":false,"epic_id":EPIC,"fields":["title"],"keys":["CORE-0","CORE-9"],
            "limit":1,"status_ids":["schema-ready"],"text":"fixture","triage_id":TRIAGE
        }),
    );
    let first = mcp.read("task_list", fields.clone()).await;
    assert!(first["next_cursor"].is_string(), "{first}");
    fields["cursor"] = first["next_cursor"].clone();
    let full = mcp.read("task_list", fields).await;
    assert!(full["tasks"][0]["title"].is_string(), "{full}");
    assert_ne!(full["tasks"][0]["id"], first["tasks"][0]["id"]);
    for tool in ["task_list", "triage_list"] {
        let reply = mcp
            .read(tool, json!({"fields":["unknown_projection_field"]}))
            .await;
        let error = &reply["error"];
        assert_eq!(error["code"], "INVALID_INPUT", "{tool}: {reply}");
        let valid = error["details"]["valid_fields"].as_array().unwrap();
        let fields: Vec<_> = valid.iter().map(|item| item.as_str().unwrap()).collect();
        assert!(fields.len() > 1 && fields.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            error["message"],
            format!("Unknown field name. Valid fields: {}.", fields.join(", "))
        );
    }
}

async fn notes(mcp: &Mcp<'_>) {
    let args = json!({"task_id":TICKET,"body":"A schema fixture note"});
    let sent = mcp.write("message_send", args.clone()).await;
    assert_eq!(sent["command_outcome"], "succeeded", "{sent}");
    let rich = extended(
        args.clone(),
        json!({
            "audience":"all","expected_revision":1,
            "content":{"schema_version":1,"blocks":[{"block_id":"fixture","type":"chart",
                "fallback":"A schema fixture note","chart_kind":"line","x_label":"Frame","y_label":"Count",
                "series":[{"label":"Fixture","points":[{"x":1,"y":2}]}]}]}
        }),
    );
    let sent = mcp.write("message_send", rich).await;
    assert_eq!(sent["command_outcome"], "succeeded", "{sent}");
    for fields in [
        args.clone(),
        extended(args, json!({"expected_revision":1,"selections":[]})),
    ] {
        let prepared = mcp.write("message_mentions_prepare", fields).await;
        assert_eq!(prepared["command_outcome"], "succeeded", "{prepared}");
        assert_eq!(prepared["data"]["state"], "untagged");
    }
}

async fn requests(mcp: &Mcp<'_>) {
    for maximal in [false, true] {
        let mut fields =
            json!({"task_id":TICKET,"questions":[{"id":"q","prompt":"How does this look?"}]});
        if maximal {
            fields = extended(
                fields,
                json!({
                    "expected_revision":1,"title":"Fixture question","explanation":"Exercise flat fields",
                    "blocking":false,"file_requests":[]
                }),
            );
        }
        let created = mcp.write("human_request_create", fields).await;
        assert_eq!(created["command_outcome"], "succeeded", "{created}");
        let request = created["data"]["id"].clone();
        let mut fields =
            json!({"request_id":request,"expected_revision":1,"patch":{"title":"Revised fixture"}});
        if maximal {
            fields["reason"] = json!("Test reason");
        }
        let revised = mcp.write("human_request_revise", fields).await;
        assert_eq!(revised["command_outcome"], "succeeded", "{revised}");
        let mut fields =
            json!({"request_id":request,"expected_revision":revised["data"]["revision"]});
        if maximal {
            fields["snoozed"] = json!(true);
        }
        let snoozed = mcp.write("human_request_snooze", fields).await;
        assert_eq!(snoozed["command_outcome"], "succeeded", "{snoozed}");
        let mut fields =
            json!({"request_id":request,"expected_revision":snoozed["data"]["revision"]});
        if maximal {
            fields["reason"] = json!("Cancel fixture");
        }
        let canceled = mcp.write("human_request_cancel", fields).await;
        assert_eq!(canceled["command_outcome"], "succeeded", "{canceled}");
    }
}

async fn policy_revision_guards(mcp: &Mcp<'_>) {
    let stale = json!({"policy":{"required_gates":["review"]},"expected_revision":2});
    for reply in [
        mcp.read("policy_preview", stale.clone()).await,
        mcp.write("policy_propose", stale).await,
    ] {
        assert_eq!(reply["error"]["code"], "REVISION_CONFLICT", "{reply}");
    }
    for fields in [
        json!({"policy":{"required_gates":["review"]}}),
        json!({"policy":{"required_gates":["review"]},"expected_revision":1,"mode":"future_attempts"}),
    ] {
        let preview = mcp.read("policy_preview", fields.clone()).await;
        assert!(preview["digest"].is_string(), "{preview}");
        let proposed = mcp.write("policy_propose", fields).await;
        assert_eq!(proposed["command_outcome"], "succeeded", "{proposed}");
    }
}

async fn epic_cleanup(mcp: &Mcp<'_>) {
    for fields in [
        json!({"name":"Minimal fixture epic"}),
        json!({"name":"Maximal fixture epic","brief":"Fixture","description":"Fixture","expected_revision":1}),
    ] {
        let created = mcp.write("epic_create", fields).await;
        assert_eq!(created["command_outcome"], "succeeded", "{created}");
    }
    for fields in [
        json!({"task_id":TICKET}),
        extended(json!({"task_id":TICKET}), compat()),
    ] {
        let jobs = mcp.read("cleanup_job_list", fields.clone()).await;
        assert!(jobs.get("error").is_none(), "{jobs}");
        let admission = mcp.write("attachment_cleanup_preview", fields).await;
        let preview = mcp.operations.finish(mcp, &admission).await;
        assert_eq!(
            preview["command_outcome"], "succeeded",
            "{admission} → {preview}"
        );
        assert!(
            preview["data"]["cleanup_preview_id"].is_string(),
            "{preview}"
        );
    }
}
