//! CL-570: worker text search through the real MCP `task_list` route on a board of 200
//! briefs of about 4 KB with typographic characters throughout: exact totals for
//! typographic, ligature, no-break-space and long queries, exact keys against substring
//! text, filters, page coverage, and `CURSOR_RESET` when the scope changes.

pub(crate) use checklist_difftest_support::identity as fixtures;
#[path = "matcher.rs"]
mod matcher;

use checklist_domain::identity::{Origin, Permission};
use checklist_store_identity::Credentials;
use fixtures::{
    Fixture, Key, MACHINE_ID, OTHER_PROJECT, PROJECT, machine_approval, native_binding,
};
use serde_json::{Value, json};

const FILLER: &str = "A fairly typical ticket brief \u{2013} with no hit \u{d7} here. ";

/// One enrolled container worker and the registry router on loopback.
struct Board {
    fixture: Fixture,
    worker: Credentials,
    url: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Board {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Board {
    async fn open() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let (key, mut binding) = (Key::new(), native_binding());
        binding.provider = "codex".into();
        binding.binding_scope = "codex_container".into();
        binding.roles = ["worker".into()].into();
        binding.capabilities = ["full".into()].into();
        let mut approval = machine_approval(Permission::Write);
        approval.providers = [binding.provider.clone()].into();
        let workspace = &mut approval.workspaces[0];
        workspace.binding_scope.clone_from(&binding.binding_scope);
        workspace.capabilities.clone_from(&binding.capabilities);
        let machine = fixture
            .enroll_approved_machine(MACHINE_ID, &key, approval)
            .await;
        let worker = fixture.agent(&key, &machine, &binding).await;
        let registry = fixture.registry(Origin::parse("https://identity.example").unwrap());
        let routes = registry.routers();
        let budget = checklist_api_registry::registry::BOUNDED_RAW_BYTES;
        let app = registry
            .protect_mcp(routes.mcp)
            .layer(axum::Extension(std::sync::Arc::new(
                tokio::sync::Semaphore::new(budget),
            )));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let board = Self {
            fixture,
            worker,
            url,
            server,
        };
        seed(&board.fixture.pool).await;
        board
    }

    /// One `task_list` call in `PROJECT` returning keys only.
    async fn list(&self, mut args: Value) -> Value {
        const VERSION: &str = checklist_client::commands::mcp::PROTOCOL;
        args["project_id"] = json!(PROJECT);
        args["fields"] = json!(["key"]);
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"task_list","arguments":args,"_meta":{
                "io.modelcontextprotocol/protocolVersion":VERSION,
                "io.modelcontextprotocol/clientInfo":{"name":"container","version":"1"},
                "io.modelcontextprotocol/clientCapabilities":{}}}});
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(&self.url)
            .bearer_auth(&self.worker.access_token)
            .header("Mcp-Protocol-Version", VERSION)
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", "task_list")
            .header("Accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(call.to_string())
            .send()
            .await
            .unwrap();
        let reply: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        reply["result"]["structuredContent"].to_owned()
    }
}

/// One titled ticket in both projects (only `PROJECT` counts) and 200 filler briefs.
async fn seed(pool: &sqlx::PgPool) {
    let projects = [PROJECT, OTHER_PROJECT];
    for sql in [
        "INSERT INTO checklist.project_work_fences SELECT unnest($1::text[]) ON CONFLICT DO NOTHING",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         SELECT p,'fixture-epic','ID-E1',1,'Fixture' FROM unnest($1::text[]) p ON CONFLICT DO NOTHING",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT p,s,1,s,s,o FROM unnest($1::text[]) p,
           unnest(ARRAY['queued','done']) WITH ORDINALITY AS st(s,o) ON CONFLICT DO NOTHING",
    ] {
        sqlx::query(sql).bind(&projects[..]).execute(pool).await.unwrap();
    }
    let typographic = "Don\u{2019}t lose the en\u{2013}dash \u{fb01}le; keep a\u{a0}b \
        and one two three four five six seven eight nine ten.";
    for (sql, text) in [
        ("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,
            readiness,kind,details)
          SELECT p,'typographic','typographic',1,'fixture-epic','queued',
            'Pass 30 \u{b7} Find the right project',$2,'ready','question','{}' FROM unnest($1::text[]) p",
         typographic),
        ("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,
            readiness,kind,details)
          SELECT $1[1],'other-'||i,'FX-'||i,1,'fixture-epic',
            CASE WHEN i%4=0 THEN 'done' ELSE 'queued' END,'30xx test',repeat($2,80),'ready','question','{}'
          FROM generate_series(1,200) i", FILLER),
    ] {
        sqlx::query(sql).bind(&projects[..]).bind(text).execute(pool).await.unwrap();
    }
}

fn keys(page: &Value) -> Vec<String> {
    let tasks = page["tasks"].as_array().unwrap_or_else(|| panic!("{page}"));
    tasks
        .iter()
        .map(|task| task["key"].as_str().unwrap().to_owned())
        .collect()
}

#[checklist_test_pg::pg_test]
async fn worker_search_on_typographic_board_is_exact_scoped_and_paged() {
    let board = Board::open().await;
    for (text, total) in [
        ("pass 30 \u{b7} find", 1),
        ("DON\u{2019}T", 1),
        ("en\u{2013}dash", 1),
        ("FILE", 1),
        ("a b and one", 1),
        ("one two three four five six seven eight nine ten", 1),
        ("\u{d7} here. A fairly", 200),
        ("zzqx \u{2013} nomatch", 0),
        ("lose the en\u{2014}dash", 0),
    ] {
        let page = board.list(json!({"text":text,"limit":50})).await;
        assert_eq!(page["total"], total, "{text}: {page}");
    }
    let exact = board.list(json!({"keys":["fx-7"]})).await;
    assert_eq!(keys(&exact), ["FX-7"]);
    let substring = board.list(json!({"text":"FX-7"})).await;
    assert_eq!(substring["total"], 11, "FX-7 and FX-70..79: {substring}");
    let both = json!({"keys":["FX-4","FX-5"],"text":"\u{d7} here","status_ids":["done"]});
    assert_eq!(keys(&board.list(both).await), ["FX-4"]);
    pages_cover_matches_and_reset_on_changed_scope(&board).await;
}

async fn pages_cover_matches_and_reset_on_changed_scope(board: &Board) {
    let query = json!({"text":"\u{d7} here","limit":30});
    let whole = board.list(json!({"text":"\u{d7} here","limit":200})).await;
    let mut seen = Vec::new();
    let mut next = board.list(query.clone()).await;
    let first_cursor = next["next_cursor"].as_str().unwrap().to_owned();
    loop {
        assert_eq!(next["total"], 200, "{next}");
        seen.extend(keys(&next));
        let Some(cursor) = next["next_cursor"].as_str() else {
            break;
        };
        let mut args = query.clone();
        args["cursor"] = json!(cursor);
        next = board.list(args).await;
    }
    assert_eq!(seen, keys(&whole));
    let unique: std::collections::BTreeSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), 200);
    for mut changed in [
        json!({"text":"\u{d7} her","limit":30}),
        json!({"text":"\u{d7} here","limit":31}),
        json!({"text":"\u{d7} here","limit":30,"status_ids":["done"]}),
        json!({"text":"\u{d7} here","limit":30,"archived":true}),
        json!({"text":"\u{d7} here","limit":30,"keys":["FX-1"]}),
        json!({"text":"\u{d7} here","limit":30,"epic_id":"fixture-epic"}),
    ] {
        changed["cursor"] = json!(first_cursor);
        let reset = board.list(changed).await;
        assert_eq!(reset["error"]["code"], "CURSOR_RESET", "{reset}");
    }
}
