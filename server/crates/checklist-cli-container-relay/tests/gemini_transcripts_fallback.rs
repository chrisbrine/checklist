use checklist_cli_container_relay::{
    Refusal,
    gemini_transcripts::{TranscriptFile, select},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::File,
    io,
    path::PathBuf,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

struct TranscriptDir {
    dir: PathBuf,
    files: HashMap<(Uuid, TranscriptFile), PathBuf>,
}

impl TranscriptDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("cl-gemini-full-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            dir,
            files: HashMap::new(),
        }
    }

    fn write(&mut self, id: Uuid, kind: TranscriptFile, records: &[Value]) -> PathBuf {
        let logs = self.dir.join(id.to_string());
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join(kind.file_name());
        let body: String = records.iter().map(|value| format!("{value}\n")).collect();
        std::fs::write(&path, body).unwrap();
        self.files.insert((id, kind), path.clone());
        path
    }

    fn open(&self, id: Uuid, kind: TranscriptFile) -> io::Result<File> {
        let Some(path) = self.files.get(&(id, kind)) else {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        };
        File::open(path)
    }

    fn select_now(&self, held: &[Uuid], request: &Value) -> Result<Uuid, Refusal> {
        select(
            |id, kind| self.open(id, kind),
            held,
            request,
            Duration::ZERO,
        )
    }
}

impl Drop for TranscriptDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn truncated_call(tool: &str, prefix: &str) -> Value {
    json!({"name":"call_mcp_tool","args":{
        "ServerName":"\"checklist\"",
        "ToolName":format!("\"{tool}\""),
        "Arguments":format!("{prefix}\n<truncated 4096 bytes>")
    }})
}

fn full_call(tool: &str, arguments: Value) -> Value {
    json!({"name":"call_mcp_tool","args":{
        "ServerName":"checklist","ToolName":tool,"Arguments":arguments
    }})
}

fn write_pair(store: &mut TranscriptDir, id: Uuid, now: &str, field: &str, args: &Value) {
    let user = json!({"type":"USER_INPUT","step_index":0,"created_at":now,"content":"go"});
    let compact = json!({"type":"PLANNER_RESPONSE","step_index":1,"created_at":now,
        "truncated_fields":[field],"tool_calls":[truncated_call("work_submit", "{\"project_id\":\"p1\"")]});
    let full = json!({"type":"PLANNER_RESPONSE","step_index":1,"created_at":now,
        "tool_calls":[full_call("work_submit", args.clone())]});
    store.write(id, TranscriptFile::Compact, &[user.clone(), compact]);
    store.write(id, TranscriptFile::Full, &[user, full]);
}

#[test]
fn resolves_large_truncated_mcp_call_across_multiple_conversations() {
    let mut store = TranscriptDir::new();
    let held = [Uuid::new_v4(), Uuid::new_v4()];
    let now = now_rfc3339();
    let large_a = json!({"project_id":"p1","attempt_id":"a1","final_report":"A".repeat(4000)});
    let large_b = json!({"project_id":"p1","attempt_id":"a2","final_report":"B".repeat(4000)});

    write_pair(&mut store, held[0], &now, "tool_calls", &large_a);
    write_pair(&mut store, held[1], &now, "Arguments", &large_b);

    let req_a = json!({"params":{"name":"work_submit","arguments":large_a}});
    let req_b = json!({"params":{"name":"work_submit","arguments":large_b}});
    assert_eq!(store.select_now(&held, &req_a), Ok(held[0]));
    assert_eq!(store.select_now(&held, &req_b), Ok(held[1]));
}

#[test]
fn full_open_refusal_and_trailing_result_on_full_log_are_handled_cleanly() {
    let mut store = TranscriptDir::new();
    let held = [Uuid::new_v4(), Uuid::new_v4()];
    let now = now_rfc3339();
    let args = json!({"project_id":"p1","attempt_id":"a1","final_report":"Z".repeat(4000)});
    store.write(
        held[0],
        TranscriptFile::Compact,
        &[
            json!({"type":"PLANNER_RESPONSE","step_index":3,"created_at":now,
            "truncated_fields":["tool_calls"],
            "tool_calls":[truncated_call("work_submit", "{\"project_id\":\"p1\"")]}),
        ],
    );
    store.write(
        held[0],
        TranscriptFile::Full,
        &[
            json!({"type":"PLANNER_RESPONSE","step_index":3,"created_at":now,
                "tool_calls":[full_call("work_submit", args.clone())]}),
            json!({"type":"TOOL_RESULT","step_index":4,"created_at":now}),
        ],
    );
    let req = json!({"params":{"name":"work_submit","arguments":args}});
    let refused = select(
        |id, kind| match kind {
            TranscriptFile::Full => Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            TranscriptFile::Compact => store.open(id, kind),
        },
        &held,
        &req,
        Duration::ZERO,
    );
    assert_eq!(refused, Err(Refusal::AmbiguousSession));
    assert_eq!(store.select_now(&held, &req), Ok(held[0]));
}

#[test]
fn rejects_ambiguous_truncated_matches_and_unmarked_records() {
    let mut store = TranscriptDir::new();
    let held = [Uuid::new_v4(), Uuid::new_v4()];
    let now = now_rfc3339();
    let args = json!({"project_id":"p1","verdict":"pass","final_report":"R".repeat(4000)});
    let compact = json!({"type":"PLANNER_RESPONSE","step_index":4,"created_at":now,
        "truncated_fields":["tool_calls"],
        "tool_calls":[truncated_call("review_record", "{\"project_id\":\"p1\"")]});
    let full = json!({"type":"PLANNER_RESPONSE","step_index":4,"created_at":now,
        "tool_calls":[full_call("review_record", args.clone())]});
    for id in held {
        store.write(id, TranscriptFile::Compact, std::slice::from_ref(&compact));
        store.write(id, TranscriptFile::Full, std::slice::from_ref(&full));
    }
    let req = json!({"params":{"name":"review_record","arguments":args}});
    assert_eq!(
        store.select_now(&held, &req),
        Err(Refusal::AmbiguousSession)
    );

    let unmarked = json!({"type":"PLANNER_RESPONSE","step_index":4,"created_at":now,
        "truncated_fields":["thinking"],
        "tool_calls":[truncated_call("review_record", "{\"project_id\":\"p1\"")]});
    store.write(held[0], TranscriptFile::Compact, &[unmarked]);
    store.write(
        held[1],
        TranscriptFile::Compact,
        &[json!({"type":"USER_INPUT"})],
    );
    let full_opens = std::cell::Cell::new(0usize);
    let result = select(
        |id, kind| {
            if kind == TranscriptFile::Full {
                full_opens.set(full_opens.get() + 1);
            }
            store.open(id, kind)
        },
        &held,
        &req,
        Duration::ZERO,
    );
    assert_eq!(result, Err(Refusal::AmbiguousSession));
    assert_eq!(full_opens.get(), 0);
}

#[test]
fn exact_line_binding_prevents_matching_older_same_second_planner_line() {
    let mut store = TranscriptDir::new();
    let held = [Uuid::new_v4(), Uuid::new_v4()];
    let now = now_rfc3339();
    let wanted = json!({"project_id":"p1","attempt_id":"want","report":"W".repeat(4000)});
    let other = json!({"project_id":"p1","attempt_id":"other","report":"O".repeat(4000)});

    let old_c = json!({"type":"PLANNER_RESPONSE","created_at":now,"truncated_fields":["tool_calls"],
        "tool_calls":[truncated_call("work_submit", "{\"project_id\":\"p1\",\"attempt_id\":\"want\"")]});
    let new_c = json!({"type":"PLANNER_RESPONSE","created_at":now,"truncated_fields":["tool_calls"],
        "tool_calls":[truncated_call("work_submit", "{\"project_id\":\"p1\",\"attempt_id\":\"other\"")]});
    let old_f = json!({"type":"PLANNER_RESPONSE","created_at":now,
        "tool_calls":[full_call("work_submit", wanted.clone())]});
    let new_f = json!({"type":"PLANNER_RESPONSE","created_at":now,
        "tool_calls":[full_call("work_submit", other)]});
    store.write(
        held[0],
        TranscriptFile::Compact,
        &[old_c.clone(), json!({"type":"TOOL_RESULT"}), new_c],
    );
    store.write(
        held[0],
        TranscriptFile::Full,
        &[old_f.clone(), json!({"type":"TOOL_RESULT"}), new_f],
    );
    store.write(held[1], TranscriptFile::Compact, &[old_c]);
    store.write(held[1], TranscriptFile::Full, &[old_f]);

    let req = json!({"params":{"name":"work_submit","arguments":wanted}});
    assert_eq!(store.select_now(&held, &req), Ok(held[1]));
}

#[test]
fn fallback_enforces_full_transcript_recency_and_step_index_binding() {
    let mut store = TranscriptDir::new();
    let held = [Uuid::new_v4(), Uuid::new_v4()];
    let now = now_rfc3339();
    let args = json!({"project_id":"p1","attempt_id":"a1","report":"X".repeat(4000)});

    store.write(
        held[0],
        TranscriptFile::Compact,
        &[
            json!({"type":"PLANNER_RESPONSE","step_index":9,"created_at":now,
            "truncated_fields":["tool_calls"],
            "tool_calls":[truncated_call("work_submit", "{\"project_id\":\"p1\"")]}),
        ],
    );
    let full_path = store.write(
        held[0],
        TranscriptFile::Full,
        &[
            json!({"type":"PLANNER_RESPONSE","step_index":8,"created_at":now,
            "tool_calls":[full_call("work_submit", args.clone())]}),
        ],
    );
    let req = json!({"params":{"name":"work_submit","arguments":args}});
    assert_eq!(
        store.select_now(&held, &req),
        Err(Refusal::AmbiguousSession)
    );

    store.write(
        held[0],
        TranscriptFile::Full,
        &[
            json!({"type":"PLANNER_RESPONSE","step_index":9,"created_at":now,
            "tool_calls":[full_call("work_submit", args)]}),
        ],
    );
    std::fs::OpenOptions::new()
        .write(true)
        .open(&full_path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(121))
        .unwrap();
    assert_eq!(
        store.select_now(&held, &req),
        Err(Refusal::AmbiguousSession)
    );

    std::fs::OpenOptions::new()
        .write(true)
        .open(&full_path)
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();
    assert_eq!(store.select_now(&held, &req), Ok(held[0]));
}

#[test]
fn step_index_scan_resolves_shifted_lines_and_direct_truncated_calls() {
    let mut store = TranscriptDir::new();
    let held = [Uuid::new_v4(), Uuid::new_v4()];
    let now = now_rfc3339();
    let args = json!({"project_id":"p1","final_report":"E".repeat(4000)});

    store.write(
        held[0],
        TranscriptFile::Compact,
        &[json!({"type":"PLANNER_RESPONSE","step_index":12,"created_at":now,
            "truncated_fields":["tool_calls"],
            "tool_calls":[{"name":"work_submit","args":{"final_report":"...\n<truncated 4000 bytes>"}}]})],
    );
    store.write(
        held[0],
        TranscriptFile::Full,
        &[
            json!({"type":"USER_INPUT","step_index":11,"created_at":now,"content":"prelude"}),
            json!({"type":"PLANNER_RESPONSE","step_index":12,"created_at":now,
                "tool_calls":[{"name":"work_submit","args":args.clone()}]}),
            json!({"type":"TOOL_RESULT","step_index":13,"created_at":now}),
        ],
    );
    let req = json!({"params":{"name":"work_submit","arguments":args}});
    assert_eq!(store.select_now(&held, &req), Ok(held[0]));
}
