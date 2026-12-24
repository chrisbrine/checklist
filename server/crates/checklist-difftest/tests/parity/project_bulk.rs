#[path = "project_bulk_remap.rs"]
mod remap;

use super::tickets;
use crate::{
    assembly::{Assembly, binding, json_response, response_json, send, sign},
    identity_fixture::PROJECT,
};
use checklist_client::commands::mcp::Mcp;
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled bulk commands and a materialized receipt"
)]
async fn full_bulk_undo_replays_the_offloaded_receipt() {
    let swift = crate::assembly::reference::paired("scale-history");
    for (brief_bytes, include_snapshots) in [(512, true), (11_000, false)] {
        check_full_bulk_undo(brief_bytes, include_snapshots, swift.as_ref()).await;
    }
}

async fn check_full_bulk_undo(brief_bytes: i32, include_snapshots: bool, swift: Option<&Value>) {
    let server = Assembly::start().await;
    tickets::seed_project(&server).await;
    let worker = if include_snapshots {
        None
    } else {
        let caps = ["task_bulk_edit", "task_bulk_undo", "project_list"];
        let (key, machine) = server.machine(&caps).await;
        let id = binding("worker", "bulk-mcp", &caps);
        Some(server.enroll(&machine, &key, &id).await)
    };
    let caller = worker.as_ref().unwrap_or(&server.db.owner);
    let (ids, edit) =
        change_bulk_tags(&server, worker.as_ref(), brief_bytes, include_snapshots).await;
    let original = edit["command_id"].as_str().unwrap();
    check_offloaded_receipt(&server, caller, original, &edit, include_snapshots).await;
    let undone = undo_bulk_tags(&server, caller, worker.is_none(), original, &ids).await;
    if let Some(swift) = swift {
        assert_eq!(edit["data"]["affected_count"], swift["bulk-200"][1]);
        assert_eq!(json!(undone), swift["undo-200"][1]);
    }
}

async fn change_bulk_tags(
    server: &Assembly,
    worker: Option<&Credentials>,
    brief_bytes: i32,
    include_snapshots: bool,
) -> (Vec<String>, Value) {
    let tag_args = json!({"name":"Synthetic batch marker"});
    let created = server
        .owner_command("tag_create", Some(PROJECT), &tag_args)
        .await;
    let (_, tag) = response_json(created, StatusCode::OK).await;
    let tag = tag["data"]["id"].as_str().unwrap();
    let ids: Vec<String> = sqlx::query_scalar(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,readiness,kind,priority)
         SELECT $1,id,id,1,'epic','queued','Bulk member',repeat('x',$2),'ready','question','normal'
         FROM generate_series(1,200) AS n CROSS JOIN LATERAL (SELECT 'bulk-' || n::text AS id) AS numbered
         RETURNING id::text",
    )
    .bind(PROJECT)
    .bind(brief_bytes)
    .fetch_all(&server.db.pool)
    .await
    .unwrap();
    let args =
        json!({"tasks":bulk_tasks(&ids, 1),"changes":{"kind":"tags","add":[tag]},"preview":false});
    let edit = if let Some(worker) = worker {
        mcp_bulk(server, worker, "task_bulk_edit", args).await
    } else {
        let reply = server
            .owner_command("task_bulk_edit", Some(PROJECT), &args)
            .await;
        let (st, edit) = server
            .terminal(&server.db.owner, Some(PROJECT), reply)
            .await;
        assert_eq!(st, StatusCode::OK, "{}", edit["error"]["code"]);
        edit
    };
    assert_eq!(edit["data"]["affected_count"], 200);
    assert_eq!(
        edit["data"]["rows"][0].get("before").is_some(),
        include_snapshots
    );
    (ids, edit)
}

async fn mcp_bulk(server: &Assembly, worker: &Credentials, name: &str, mut args: Value) -> Value {
    args["project_id"] = json!(PROJECT);
    let mut mcp = Mcp::new(server.session(worker));
    let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
    let reply = mcp.exchange(req).await;
    assert_eq!(reply["result"]["isError"], false, "{name}: {reply}");
    reply["result"]["structuredContent"].clone()
}

fn bulk_tasks(ids: &[String], revision: i64) -> Vec<Value> {
    ids.iter()
        .map(|id| json!({"task_id":id,"expected_revision":revision}))
        .collect()
}

async fn check_offloaded_receipt(
    server: &Assembly,
    caller: &Credentials,
    original: &str,
    edit: &Value,
    include_snapshots: bool,
) {
    let url = format!("/v1/commands/{original}");
    let req = server.get_query(&url, caller, &[("project_id", PROJECT)]);
    let (_, observed) = json_response(req, StatusCode::OK).await;
    if include_snapshots {
        assert_eq!(observed["data"], edit["data"]);
    } else {
        assert!(observed["data"]["rows"][0].get("before").is_some());
        let args = json!({"command_id":original});
        let replay = mcp_bulk(server, caller, "command_status", args).await;
        assert_eq!(replay["data"], edit["data"]);
    }
    let saved: bool = sqlx::query_scalar(
        "SELECT payload_id IS NOT NULL FROM checklist.commands WHERE command_id=$1 AND project_id=$2",
    )
    .bind(original)
    .bind(PROJECT)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert!(saved, "receipt must reach durable payload path");
}

async fn undo_bulk_tags(
    server: &Assembly,
    caller: &Credentials,
    owner: bool,
    original: &str,
    ids: &[String],
) -> i64 {
    let (p, args) = (
        Some(PROJECT),
        json!({"tasks":bulk_tasks(ids, 2),"original_command_id":original,"preview":false}),
    );
    let admission = server.mint(caller).await;
    let proof = if owner {
        Some(
            server
                .owner_headers("task_bulk_undo", p, &args, &admission)
                .await,
        )
    } else {
        None
    };
    let command = || {
        let req = server.command("task_bulk_undo", p, &args, caller, &admission);
        match &proof {
            Some(pr) => sign(req, caller, pr, &server.db.owner_key),
            None => req,
        }
    };
    let (status, first) = server.terminal(caller, p, send(command()).await).await;
    assert_eq!(status, StatusCode::OK, "{}", first["error"]["code"]);
    assert_eq!(first["data"]["affected_count"], 200);
    let (status, replay) = server.terminal(caller, p, send(command()).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first, replay);
    let undone: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND id=ANY($2)
           AND revision=3 AND NOT EXISTS (SELECT FROM checklist.ticket_tags tt
               WHERE tt.project_id=checklist.tickets.project_id AND tt.ticket_id=checklist.tickets.id)",
    )
    .bind(PROJECT)
    .bind(ids)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(undone, 200);
    undone
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled status remap and operation receipts across audit pages"
)]
async fn large_status_remap_matches_every_ticket_revision_and_publishes_ordered_audit() {
    remap::run().await;
}
