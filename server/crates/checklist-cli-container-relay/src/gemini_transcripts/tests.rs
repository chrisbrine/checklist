use super::*;
use serde_json::json;
use std::path::PathBuf;

fn lazy() -> Value {
    json!({"name":"call_mcp_tool","args":{
        "ServerName":"\"checklist_workspace\"","ToolName":"\"service_info\"","Arguments":"null"
    }})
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
    std::fs::write(
        &path,
        format!(
            "{}\n{}\n",
            json!({"type":"PLANNER_RESPONSE","created_at":now_rfc3339(),"tool_calls":[{"name":"service_info","args":{}}]}),
            json!({"type":"TOOL_RESULT"})
        ),
    )
    .unwrap();
    (dir, path)
}

#[test]
fn checks_exact_tool_server_and_structured_arguments() {
    let empty = json!({});
    let check = |call: &Value, args: &Value, full: bool| {
        call_matches(
            call,
            &CallTarget {
                name: "service_info",
                arguments: args,
                empty: &empty,
            },
            full,
        )
    };
    let mut call = lazy();
    assert!(check(&call, &empty, false));
    call["args"]["Arguments"] = json!("{\"ticket\":\"CL-572\"}");
    assert!(!check(&call, &empty, false));
    assert!(check(&call, &json!({"ticket":"CL-572"}), false));
    call["args"]["ServerName"] = json!("\"checklist-other\"");
    assert!(!check(&call, &json!({"ticket":"CL-572"}), false));
    assert!(check(&json!({"name":"service_info"}), &empty, false));
    let full = json!({"name":"call_mcp_tool","args":{
        "ServerName":"checklist","ToolName":"service_info","Arguments":{"ticket":"CL-673"}
    }});
    assert!(!check(&full, &json!({"ticket":"CL-673"}), false));
    assert!(check(&full, &json!({"ticket":"CL-673"}), true));
}

#[test]
fn final_rescan_enforces_the_proof_budget_deadline() {
    let (dir, finished) = write_finished_transcript();
    let held: [Uuid; 12] = std::array::from_fn(|_| Uuid::new_v4());
    let request = json!({"params":{"name":"service_info","arguments":{}}});
    let budget = Duration::from_millis(60);
    let calls = std::cell::Cell::new(0usize);
    let started = Instant::now();
    let result = select(
        |id, file| {
            let count = calls.get();
            calls.set(count + 1);
            if count >= held.len() {
                thread::sleep(Duration::from_millis(5));
            }
            if id == held[0] && file == TranscriptFile::Compact {
                File::open(&finished)
            } else {
                Err(io::Error::from(io::ErrorKind::NotFound))
            }
        },
        &held,
        &request,
        budget,
    );
    let elapsed = started.elapsed();
    assert_eq!(result, Err(Refusal::AmbiguousSession));
    assert!(calls.get() > held.len(), "final rescan must have started");
    assert!(
        calls.get() < held.len() * 2,
        "final rescan must stop once the deadline elapses"
    );
    assert!(
        elapsed <= budget + Duration::from_millis(15),
        "elapsed {elapsed:?} ran past bounded final rescan"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn transcript_parse_aborts_when_live_deadline_expires_mid_scan() {
    let planner_line = format!(
        "{}\n",
        json!({"type":"PLANNER_RESPONSE","created_at":now_rfc3339(),"tool_calls":[{"name":"service_info","args":{}}]})
    );
    let filler = "{\"type\":\"TOOL_RESULT\",\"payload\":\"padding-padding-padding-padding\"}\n";

    // Deterministic mid-scan cutoff: processes two non-empty lines before aborting prior to PLANNER_RESPONSE.
    let small = format!("{planner_line}{filler}{filler}{filler}");
    let mut checked = 0usize;
    let mid_abort = latest_planner_with(small.trim_end_matches('\n').as_bytes(), || {
        checked += 1;
        if checked >= 3 {
            return Err(Refusal::AmbiguousSession);
        }
        Ok(())
    });
    assert!(matches!(mid_abort, Err(Refusal::AmbiguousSession)));
    assert_eq!(checked, 3);

    // Live in-memory deadline: starts with 2 ms of budget (enough for hundreds of lines, not 60k).
    let mut large = String::with_capacity(planner_line.len() + filler.len() * 60_000);
    large.push_str(&planner_line);
    for _ in 0..60_000 {
        large.push_str(filler);
    }
    let started = Instant::now();
    let deadline = started + Duration::from_millis(2);
    let result = latest_planner(large.as_bytes(), Some(deadline));
    assert!(matches!(result, Err(Refusal::AmbiguousSession)));
    assert!(Instant::now() >= deadline);
}
