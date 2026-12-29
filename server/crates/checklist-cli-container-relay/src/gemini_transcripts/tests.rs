use super::*;
use serde_json::json;
use std::path::PathBuf;

fn lazy() -> Value {
    json!({"name":"call_mcp_tool","args":{"ServerName":"\"checklist_workspace\"","ToolName":"\"service_info\"","Arguments":"null"}})
}
fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}
fn write_finished_transcript() -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("cl-gemini-budget-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("finished.jsonl");
    let line = json!({"type":"PLANNER_RESPONSE","created_at":now_rfc3339(),"tool_calls":[{"name":"service_info","args":{}}]});
    std::fs::write(
        &path,
        format!("{line}\n{}\n", json!({"type":"TOOL_RESULT"})),
    )
    .unwrap();
    (dir, path)
}
#[test]
fn checks_exact_tool_server_and_structured_arguments() {
    let empty = json!({});
    let check = |call: &Value, arguments: &Value, full: bool| {
        call_matches(
            call,
            &CallTarget {
                name: "service_info",
                arguments,
                empty: &empty,
            },
            full,
        )
    };
    let mut call = lazy();
    assert!(check(&call, &empty, false));
    call["args"]["Arguments"] = json!("{\"ticket\":\"CL-572\"}");
    assert!(!check(&call, &empty, false) && check(&call, &json!({"ticket":"CL-572"}), false));
    call["args"]["ServerName"] = json!("\"checklist-other\"");
    assert!(!check(&call, &json!({"ticket":"CL-572"}), false));
    assert!(check(&json!({"name":"service_info"}), &empty, false));
    let full = json!({"name":"call_mcp_tool","args":{"ServerName":"checklist","ToolName":"service_info","Arguments":{"ticket":"CL-673"}}});
    assert!(
        !check(&full, &json!({"ticket":"CL-673"}), false)
            && check(&full, &json!({"ticket":"CL-673"}), true)
    );
}
#[test]
fn final_rescan_enforces_the_proof_budget_deadline() {
    let (dir, finished) = write_finished_transcript();
    let held: [Uuid; 12] = std::array::from_fn(|_| Uuid::new_v4());
    let req = json!({"params":{"name":"service_info","arguments":{}}});
    let (budget, calls, started) = (
        Duration::from_millis(60),
        std::cell::Cell::new(0usize),
        Instant::now(),
    );
    let res = select(
        |id, file| {
            let n = calls.get();
            calls.set(n + 1);
            if n >= held.len() {
                thread::sleep(Duration::from_millis(5));
            }
            if id == held[0] && file == TranscriptFile::Compact {
                File::open(&finished)
            } else {
                Err(io::Error::from(io::ErrorKind::NotFound))
            }
        },
        &held,
        &req,
        budget,
    );
    let elapsed = started.elapsed();
    assert_eq!(res, Err(Refusal::AmbiguousSession));
    assert!(calls.get() > held.len() && calls.get() < held.len() * 2);
    assert!(
        elapsed <= budget + Duration::from_millis(15),
        "elapsed {elapsed:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn transcript_parse_aborts_when_live_deadline_expires_mid_scan() {
    let planner = format!(
        "{}\n",
        json!({"type":"PLANNER_RESPONSE","created_at":now_rfc3339(),"tool_calls":[{"name":"service_info","args":{}}]})
    );
    let filler = "{\"type\":\"TOOL_RESULT\",\"payload\":\"padding-padding-padding-padding\"}\n";
    let small = format!("{planner}{filler}{filler}{filler}");
    let mut checked = 0usize;
    let mid = latest_planner_with(small.trim_end_matches('\n').as_bytes(), || {
        checked += 1;
        if checked >= 3 {
            Err(Refusal::AmbiguousSession)
        } else {
            Ok(())
        }
    });
    assert!(matches!(mid, Err(Refusal::AmbiguousSession)) && checked == 3);
    let mut large = String::with_capacity(planner.len() + filler.len() * 60_000);
    large.push_str(&planner);
    for _ in 0..60_000 {
        large.push_str(filler);
    }
    let deadline = Instant::now() + Duration::from_millis(2);
    assert!(matches!(
        latest_planner(large.as_bytes(), Some(deadline)),
        Err(Refusal::AmbiguousSession)
    ));
    assert!(Instant::now() >= deadline);
}
#[test]
fn poll_cache_skips_rereading_unchanged_file_and_rereads_on_append() {
    use std::io::Write;
    let ((dir, path), id, empty) = (
        write_finished_transcript(),
        Uuid::new_v4(),
        Value::Object(Default::default()),
    );
    let target = CallTarget {
        name: "service_info",
        arguments: &empty,
        empty: &empty,
    };
    let (mut cache, open) = (BTreeMap::new(), |_, _| File::open(&path));
    assert!(
        !poll::scan_held(&[id], &open, &target, None, &mut cache).unwrap()[0]
            .1
            .in_flight
    );
    assert!(
        !poll::scan_held(&[id], &open, &target, None, &mut cache).unwrap()[0]
            .1
            .in_flight
    );
    let line = json!({"type":"PLANNER_RESPONSE","created_at":now_rfc3339(),"tool_calls":[{"name":"service_info","args":{}}]});
    let mut w = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(w, "{line}").unwrap();
    w.sync_all().unwrap();
    assert!(
        poll::scan_held(&[id], &open, &target, None, &mut cache).unwrap()[0]
            .1
            .in_flight
    );
    std::fs::remove_dir_all(dir).unwrap();
}
