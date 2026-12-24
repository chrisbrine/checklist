use super::*;
use serde_json::json;
use std::{fs::File, os::unix::fs::symlink, path::PathBuf, thread, time::SystemTime};

struct Fixture {
    dir: PathBuf,
    held: [Uuid; 2],
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("cl-gemini-proof-{}", Uuid::new_v4()));
        for path in ["fd", "conversations", "brain"] {
            fs::create_dir_all(dir.join(path)).unwrap();
        }
        Self {
            dir,
            held: std::array::from_fn(|_| Uuid::new_v4()),
        }
    }

    fn hold(&self, index: usize, fd: usize) {
        let path = self
            .dir
            .join(format!("conversations/{}.db", self.held[index]));
        File::create(&path).unwrap();
        symlink(path, self.dir.join("fd").join(fd.to_string())).unwrap();
    }

    fn both() -> Self {
        let fixture = Self::new();
        fixture.hold(0, 7);
        fixture.hold(1, 9);
        fixture
    }

    fn descriptors(&self) -> Vec<Uuid> {
        let dir = format!("{}/conversations/", self.dir.display());
        held_conversations(
            Path::new("/"),
            &dir,
            fs::read_dir(self.dir.join("fd")).unwrap(),
        )
        .unwrap()
    }

    fn select(&self, budget: Duration) -> Result<Uuid, Refusal> {
        let brain = format!("{}/brain/", self.dir.display());
        let request = json!({"params":{"name":"service_info","arguments":{}}});
        select(
            Path::new("/"),
            &brain,
            &self.descriptors(),
            &request,
            budget,
        )
    }

    fn write(&self, index: usize, records: &[Value]) -> PathBuf {
        let logs = self
            .dir
            .join(format!("brain/{}/.system_generated/logs", self.held[index]));
        fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript.jsonl");
        let lines: String = records.iter().map(|value| format!("{value}\n")).collect();
        fs::write(&path, lines).unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).unwrap();
    }
}

fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let days = (secs / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    let rem = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn planner(call: Value) -> Value {
    json!({"type":"PLANNER_RESPONSE","created_at":now_rfc3339(),"tool_calls":[call]})
}

fn eager() -> Value {
    json!({"name":"service_info","args":{}})
}

fn lazy() -> Value {
    json!({"name":"call_mcp_tool","args":{
        "ServerName":"\"checklist_workspace\"","ToolName":"\"service_info\"","Arguments":"null"
    }})
}

fn result() -> Value {
    json!({"type":"TOOL_RESULT"})
}

#[test]
fn counts_distinct_verified_dbs_and_skips_transcripts_for_one() {
    let fixture = Fixture::new();
    let budget = Duration::ZERO;
    assert_eq!(fixture.select(budget), Err(Refusal::NoSessionId));
    fixture.hold(0, 7);
    fixture.hold(0, 9);
    assert_eq!(fixture.select(budget), Ok(fixture.held[0]));
    fixture.hold(1, 11);
    assert_eq!(fixture.descriptors().len(), 2);
    assert_eq!(fixture.select(budget), Err(Refusal::AmbiguousSession));
}

#[test]
fn pending_child_beats_finished_parent_and_parent_waiting_on_invoke_subagent() {
    let fixture = Fixture::both();
    fixture.write(0, &[planner(eager()), result()]);
    fixture.write(1, &[planner(lazy())]);
    assert_eq!(fixture.select(Duration::ZERO), Ok(fixture.held[1]));
    fixture.write(
        0,
        &[
            planner(eager()),
            result(),
            planner(json!({"name":"invoke_subagent"})),
        ],
    );
    assert_eq!(fixture.select(Duration::ZERO), Ok(fixture.held[1]));
}

#[test]
fn two_pending_exact_calls_are_ambiguous() {
    let fixture = Fixture::both();
    fixture.write(0, &[planner(eager())]);
    fixture.write(1, &[planner(lazy())]);
    assert_eq!(
        fixture.select(Duration::ZERO),
        Err(Refusal::AmbiguousSession)
    );
}

#[test]
fn finished_matches_require_recency_and_uniqueness() {
    let fixture = Fixture::both();
    let old_time = SystemTime::now() - Duration::from_secs(5);
    let set_time = |path, time| File::open(path).unwrap().set_modified(time).unwrap();
    set_time(fixture.write(0, &[planner(eager()), result()]), old_time);
    assert_eq!(fixture.select(Duration::ZERO), Ok(fixture.held[0]));
    fixture.write(1, &[planner(lazy()), result()]);
    assert_eq!(
        fixture.select(Duration::ZERO),
        Err(Refusal::AmbiguousSession)
    );
    let mut old_planner = planner(lazy());
    old_planner["created_at"] = json!("2020-01-01T00:00:00Z");
    fixture.write(1, &[old_planner, result()]);
    assert_eq!(fixture.select(Duration::ZERO), Ok(fixture.held[0]));
}

fn select_with_delayed_child(
    fixture: &Fixture,
    budget: Duration,
    records: &[Value],
) -> Result<Uuid, Refusal> {
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(10));
            fixture.write(1, records);
        });
        fixture.select(budget)
    })
}

#[test]
fn ignores_stale_pending_and_waits_for_child_log_flush() {
    let fixture = Fixture::both();
    let stale = fixture.write(0, &[planner(eager())]);
    File::open(stale)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(121))
        .unwrap();
    assert_eq!(
        fixture.select(Duration::ZERO),
        Err(Refusal::AmbiguousSession)
    );
    assert_eq!(
        select_with_delayed_child(&fixture, Duration::from_secs(1), &[planner(lazy())]),
        Ok(fixture.held[1])
    );
}

fn partial_batch(call: Value) -> [Value; 2] {
    [
        json!({"type":"PLANNER_RESPONSE","created_at":now_rfc3339(),"tool_calls":[call, {"name":"other_tool"}]}),
        result(),
    ]
}

#[test]
fn partial_batch_loses_to_pending_and_two_partial_batches_are_ambiguous() {
    let fixture = Fixture::both();
    fixture.write(0, &partial_batch(eager()));
    fixture.write(1, &[planner(lazy())]);
    assert_eq!(fixture.select(Duration::ZERO), Ok(fixture.held[1]));
    let child = fixture.write(1, &partial_batch(lazy()));
    File::open(child)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(5))
        .unwrap();
    assert_eq!(
        fixture.select(Duration::ZERO),
        Err(Refusal::AmbiguousSession)
    );
}

#[test]
fn partial_child_batch_matches_when_parent_is_invoking_subagent() {
    let fixture = Fixture::both();
    fixture.write(0, &[planner(json!({"name":"invoke_subagent"}))]);
    fixture.write(1, &partial_batch(lazy()));
    assert_eq!(fixture.select(Duration::ZERO), Ok(fixture.held[1]));
}

#[test]
fn missing_or_malformed_planner_timestamps_cannot_prove_a_match() {
    let fixture = Fixture::both();
    let missing = json!({"type":"PLANNER_RESPONSE","tool_calls":[lazy()]});
    let malformed =
        json!({"type":"PLANNER_RESPONSE","created_at":"not-a-time","tool_calls":[lazy()]});
    let legacy = json!({"type":"PLANNER_RESPONSE","timestamp":now_rfc3339(),"tool_calls":[lazy()]});
    fixture.write(0, &[missing]);
    assert_eq!(
        fixture.select(Duration::ZERO),
        Err(Refusal::AmbiguousSession)
    );
    fixture.write(0, &[malformed, result()]);
    assert_eq!(
        fixture.select(Duration::ZERO),
        Err(Refusal::AmbiguousSession)
    );
    fixture.write(1, &[legacy]);
    assert_eq!(fixture.select(Duration::ZERO), Ok(fixture.held[1]));
}

fn select_after_final_settle(
    fixture: &Fixture,
    records: &[Value],
) -> (Result<Uuid, Refusal>, bool) {
    use checklist_cli_container_relay::gemini_transcripts::{
        TranscriptFile, select as select_transcript,
    };
    use std::cell::Cell;

    let logs = fixture
        .dir
        .join(format!("brain/{}/.system_generated/logs", fixture.held[1]));
    fs::create_dir_all(&logs).unwrap();
    let child_path = logs.join(TranscriptFile::Compact.file_name());
    let child_lines: String = records.iter().map(|value| format!("{value}\n")).collect();
    let brain = format!("{}/brain/", fixture.dir.display());
    let held = fixture.descriptors();
    let request = json!({"params":{"name":"service_info","arguments":{}}});
    // Budget 198 ms gives reserve = 99 ms and a 99 ms settle window (one 50 ms
    // POLL sleep plus a 49 ms final settle sleep). Writing `held[1]` once
    // `scan >= 2` and `elapsed >= 60 ms` keeps it absent through scan 2 on normal
    // timing (so skipping the final settle rescan fails) while leaving a 39 ms
    // buffer before `remaining <= reserve` under heavy load.
    let budget = Duration::from_millis(198);
    let settle = Duration::from_millis(60);
    let started = std::time::Instant::now();
    let child_scans = Cell::new(0usize);
    let wrote_child = Cell::new(false);
    let result = select_transcript(
        |id, file| {
            let is_child = id == fixture.held[1] && file == TranscriptFile::Compact;
            let scan = child_scans.get() + usize::from(is_child);
            child_scans.set(scan);
            if is_child && !wrote_child.get() && scan >= 2 && started.elapsed() >= settle {
                fs::write(&child_path, &child_lines).unwrap();
                wrote_child.set(true);
            }
            contained::open_regular(
                Path::new("/"),
                &format!("{brain}{id}/.system_generated/logs/{}", file.file_name()),
            )
        },
        &held,
        &request,
        budget,
    );
    (result, wrote_child.get())
}

#[test]
fn final_settle_sleep_rescans_before_selecting_finished_match() {
    let finished_tie = Fixture::both();
    finished_tie.write(0, &[planner(eager()), result()]);
    let (outcome, wrote) = select_after_final_settle(&finished_tie, &[planner(lazy()), result()]);
    assert!(
        wrote,
        "final rescan must run before selecting finished match"
    );
    assert_eq!(outcome, Err(Refusal::AmbiguousSession));
    let pending_child = Fixture::both();
    pending_child.write(0, &[planner(eager()), result()]);
    let (outcome, wrote) = select_after_final_settle(&pending_child, &[planner(lazy())]);
    assert!(
        wrote,
        "final rescan must run before selecting finished match"
    );
    assert_eq!(outcome, Ok(pending_child.held[1]));
}
