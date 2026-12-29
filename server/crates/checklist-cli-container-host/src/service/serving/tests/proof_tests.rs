//! CL-820: a Claude call whose transcript line comes late, on the real host and its front end.

use super::*;
use crate::{conversation::Patience, journal::taken};
use tokio::io::DuplexStream;

const CALLER: &str = "11111111-2222-4333-8444-555555555555";
const OTHER: &str = "66666666-7777-4888-8999-aaaaaaaaaaaa";

/// A fixture whose provider process has a home folder and two recent transcripts.
fn claude_fixture() -> (Fixture, PathBuf) {
    let fixture = Fixture::new();
    fs::write(fixture.dir.join("proc/40/environ"), b"HOME=/home/agent\0").unwrap();
    let folder = fixture
        .dir
        .join("root/home/agent/.claude/projects/-approved");
    fs::create_dir_all(&folder).unwrap();
    for conversation in [CALLER, OTHER] {
        append(&folder, conversation, "toolu_earlier", "Bash");
    }
    (fixture, folder)
}

/// Add the line that Claude Code writes for a tool call.
fn append(folder: &Path, conversation: &str, id: &str, tool: &str) {
    use std::io::Write;
    let line =
        json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":tool}]}});
    let path = folder.join(format!("{conversation}.jsonl"));
    let mut file = File::options()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{line}").unwrap();
}

fn call(id: u64, tool_use: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
        "name":"service_info","arguments":{},"_meta":{"claudecode/toolUseId":tool_use}}})
}

/// Run `check` with the transcript folder and the host of one admitted Claude channel.
async fn with_host(check: impl AsyncFnOnce(&Path, &Sessions<'_>)) {
    let (fixture, folder) = claude_fixture();
    let serving = fixture.channel(APPROVED, false, false);
    let (issuers, registry) = (Issuers::new(&fixture.dir), Registry::default());
    let supervisor = Supervisor::new(|| Ok(()), RECHECK_BOUND, true);
    let host = sessions(&serving, (&issuers, &registry), supervisor, || false);
    check(&folder, &host).await;
}

/// Run `check` with the host of an admitted Claude channel whose calls wait for `refused`.
async fn with_brief_host<T>(
    refused: Duration,
    check: impl AsyncFnOnce(&mut Sessions<'_>) -> T,
) -> T {
    let (fixture, _folder) = claude_fixture();
    let serving = fixture.channel(APPROVED, false, false);
    let (issuers, registry) = (Issuers::new(&fixture.dir), Registry::default());
    let supervisor = Supervisor::new(|| Ok(()), RECHECK_BOUND, true);
    let mut host = sessions(&serving, (&issuers, &registry), supervisor, || false);
    Arc::get_mut(&mut host.claude).unwrap().patience = Patience {
        pinned: Duration::from_millis(100),
        refused,
    };
    check(&mut host).await
}

async fn assert_pending_twice(host: &Sessions<'_>, first: &Value, second: &Value) {
    for _ in 0..2 {
        assert_eq!(host.conversation(first).await, Err(Refusal::ProofPending));
        assert_eq!(host.conversation(second).await, Err(Refusal::ProofPending));
        assert!(host.waits_for_proof(first) && host.waits_for_proof(second));
    }
}

#[tokio::test]
async fn a_call_is_proved_by_its_own_line_when_that_line_comes_later() {
    with_host(async |folder, host| {
        let (first, second) = (call(1, "toolu_first"), call(2, "toolu_second"));
        assert!(!host.waits_for_proof(&first));
        assert_pending_twice(host, &first, &second).await;
        append(folder, OTHER, "toolu_second", "mcp__checklist__task_list");
        let other = ConversationTarget::root(OTHER.parse().unwrap());
        assert_eq!(host.conversation(&second).await, Ok(other));
        assert!(!host.waits_for_proof(&second));
        assert_eq!(host.conversation(&first).await, Err(Refusal::ProofPending));
        append(
            folder,
            CALLER,
            "toolu_first",
            "mcp__checklist__attachment_add",
        );
        let caller = ConversationTarget::root(CALLER.parse().unwrap());
        assert_eq!(host.conversation(&first).await, Ok(caller));
    })
    .await;
}

async fn fill_waiting_queue(host: &Sessions<'_>) {
    let waiting = |id: u64| call(id, &format!("toolu_waiting_{id}"));
    for id in 0..256 {
        assert_eq!(
            host.conversation(&waiting(id)).await,
            Err(Refusal::ProofPending),
            "{id}"
        );
    }
    for id in 256..600 {
        let req = waiting(id);
        assert_eq!(
            host.conversation(&req).await,
            Err(Refusal::NoSessionId),
            "{id}"
        );
        assert!(!host.waits_for_proof(&req));
    }
}

#[tokio::test]
async fn a_channel_keeps_a_bounded_number_of_waiting_calls() {
    with_host(async |folder, host| {
        fill_waiting_queue(host).await;
        let waiting = |id: u64| call(id, &format!("toolu_waiting_{id}"));
        append(folder, OTHER, "toolu_ready", "mcp__checklist__task_list");
        let other = ConversationTarget::root(OTHER.parse().unwrap());
        assert_eq!(
            host.conversation(&call(1, "toolu_ready")).await,
            Ok(other.clone())
        );
        append(
            folder,
            OTHER,
            "toolu_waiting_7",
            "mcp__checklist__task_list",
        );
        assert_eq!(host.conversation(&waiting(7)).await, Ok(other));
        assert_eq!(
            host.conversation(&waiting(600)).await,
            Err(Refusal::ProofPending)
        );
    })
    .await;
}

async fn assert_no_wait_bad_calls(host: &Sessions<'_>) {
    for request in [call(1, "../bad"), call(2, ""), json!({"params":{}})] {
        assert_eq!(host.conversation(&request).await, Err(Refusal::NoSessionId));
        assert!(!host.waits_for_proof(&request));
    }
}

#[tokio::test]
async fn a_call_that_names_no_tool_use_never_waits() {
    with_host(async |_, host| assert_no_wait_bad_calls(host).await).await;
}

/// Through the front end and the broker: the call that waits holds up no other request, its
/// refusal names the code, that the call was not sent and the next step, and no mark leaves.
#[tokio::test]
async fn a_waiting_call_holds_up_nothing_and_its_refusal_says_what_to_do() {
    let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}});
    let calls = [call(1, "toolu_never"), list];
    let seen = with_brief_host(Duration::from_millis(500), async |host| {
        exchange(host, &calls).await
    })
    .await;
    assert_eq!((&seen[0]["id"], &seen[1]["id"]), (&json!(2), &json!(1)));
    let error = &seen[1]["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "NO_SESSION_ID");
    let message = seen[1]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(message.starts_with("NO_SESSION_ID: Checklist did not send this call, because "));
    assert!(message.contains("Send the same call again"), "{message}");
    assert!(
        seen[1]
            .get(checklist_client::commands::mcp::PROOF_PENDING)
            .is_none()
    );
}

/// The host cannot read the provider's process. The call gets one line, and the reply does not say
/// that the proof is missing.
#[tokio::test]
async fn an_operating_error_during_the_proof_is_reported_once() {
    let (fixture, _folder) = claude_fixture();
    fs::remove_file(fixture.dir.join("proc/40/environ")).unwrap();
    let serving = fixture.channel(APPROVED, false, false);
    let (issuers, registry) = (Issuers::new(&fixture.dir), Registry::default());
    let supervisor = Supervisor::new(|| Ok(()), RECHECK_BOUND, true);
    let mut host = sessions(&serving, (&issuers, &registry), supervisor, || false);
    let reply = exchange(&mut host, &[call(1, "toolu_unread")])
        .await
        .remove(0);
    assert_eq!(
        reply["result"]["content"][0]["text"],
        "HOST_UNAVAILABLE: Checklist did not send this call, because it could not read the call's proof. Send it again."
    );
    let log = taken();
    assert_eq!(log.len(), 1, "{log:?}");
    let start = "call refused code=HOST_UNAVAILABLE provider=Claude container=synthetic waited_ms=";
    let reason = " reason=the line before says what failed";
    assert!(
        log[0].starts_with(start) && log[0].ends_with(reason),
        "{log:?}"
    );
}

/// Send 70 calls whose line never comes, and read their refusals.
///
/// Calls 1..=64 go in batches of 8 (below the shim's 16-request queue cap), each
/// synchronized with a `tools/list` reply so all 64 fill the waiting slots with no
/// load-sensitive sleeps before calls 65..=70 arrive.
async fn seventy_calls(mut client: DuplexStream, replies: DuplexStream) {
    let mut lines = BufReader::new(replies).lines();
    for batch in 0..8u64 {
        for offset in 1..=8u64 {
            let id = batch * 8 + offset;
            let frame = format!("{}\n", call(id, &format!("toolu_{id}")));
            client.write_all(frame.as_bytes()).await.unwrap();
        }
        let barrier = 1000 + batch;
        let list = json!({"jsonrpc":"2.0","id":barrier,"method":"tools/list","params":{}});
        client
            .write_all(format!("{list}\n").as_bytes())
            .await
            .unwrap();
        let reply = lines.next_line().await.unwrap().expect("a barrier reply");
        let parsed: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(parsed["id"], barrier, "{reply}");
    }
    for id in 65..=70 {
        let frame = format!("{}\n", call(id, &format!("toolu_{id}")));
        client.write_all(frame.as_bytes()).await.unwrap();
    }
    for _ in 1..=70 {
        let reply = lines.next_line().await.unwrap().expect("a reply line");
        assert!(reply.contains("NO_SESSION_ID: "), "{reply}");
    }
}

/// Of the 70 calls 64 wait, and the front end refuses the other 6 at once. The log has one line for
/// each refusal, with everything that finds the call.
#[tokio::test]
async fn every_refused_call_has_its_line_in_the_log() {
    let ((client, input), (output, replies)) = (duplex(64 * 1024), duplex(64 * 1024));
    let serve =
        async |host: &mut Sessions<'_>| serve_io(host, (ORIGIN, false), input, output).await;
    let ((), served) = tokio::join!(
        seventy_calls(client, replies),
        with_brief_host(Duration::from_secs(2), serve),
    );
    served.unwrap();
    let start = "conversation proof refused code=NO_SESSION_ID provider=Claude container=synthetic waited_ms=";
    let log = taken();
    assert_eq!(
        log.iter().filter(|line| line.starts_with(start)).count(),
        70,
        "{log:?}"
    );
    let count = |reason: &str| log.iter().filter(|line| line.ends_with(reason)).count();
    let no_room = " reason=the channel has no room for one more call that waits for its proof";
    let no_line =
        " reason=no single transcript holds the call, and no proved conversation can stand in";
    assert_eq!((count(no_room), count(no_line)), (6, 64));
}
