//! CL-820: the refusals of the front end itself. Each names its code, says what was sent and gives
//! the next step, its structured advice says the same, and the host gets a report.

use super::{timed_out, unavailable};
use crate::shim::{
    container::{run_on, socket_pairs},
    container_tests::next,
};
use checklist_client::commands::mcp::{
    channel::{read_value, write_frame},
    tool_error,
};
use serde_json::{Value, json};
use std::io;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex},
    net::UnixStream,
};

fn read(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"task_get","arguments":{}}})
}

#[test]
fn a_refusal_of_the_front_end_names_its_code_and_the_next_step() {
    let lost = io::Error::other("fixture");
    for reply in [timed_out(&read(1)), unavailable(&read(1), &lost)] {
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.starts_with("CHECKLIST_UNAVAILABLE: Checklist "),
            "{text}"
        );
        assert!(
            text.contains(" did not send this call ") || text.contains(" sent no write for it")
        );
        assert!(text.ends_with(". Send it again."), "{text}");
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["error"]["code"], "CHECKLIST_UNAVAILABLE");
        assert_eq!(data["write_outcome"], "rejected_before_execution");
        let retry = &data["recovery"]["retry"];
        assert_eq!(retry["retryable"], true);
        let advice = retry["advice"].as_str().unwrap();
        assert!(
            advice.contains("Send the identical call again."),
            "{advice}"
        );
    }
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    let error = &timed_out(&list)["error"];
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .starts_with("CHECKLIST_UNAVAILABLE: ")
    );
}

/// Answer two calls with a refusal, and leave at the third.
async fn broker(socket: UnixStream) {
    let mut socket = BufReader::new(socket);
    read_value(&mut socket).await.unwrap();
    let ready = json!({"ready":true});
    write_frame(&mut socket, &ready).await.unwrap();
    let channel = "HOST_UNAVAILABLE: Checklist did not send this call.";
    let server = "The private text of a server";
    for (code, text) in [
        ("HOST_UNAVAILABLE", channel),
        ("CHECKLIST_UNAVAILABLE", server),
    ] {
        let id = read_value(&mut socket).await.unwrap()["id"].clone();
        let refusal = tool_error(id, code, text, None);
        write_frame(&mut socket, &refusal).await.unwrap();
    }
    assert_eq!(read_value(&mut socket).await.unwrap()["id"], 3);
}

async fn three_calls(mut input: DuplexStream, output: DuplexStream) {
    let mut lines = BufReader::new(output).lines();
    for id in 1..=3 {
        let frame = format!("{}\n", read(id));
        input.write_all(frame.as_bytes()).await.unwrap();
        assert_eq!(next(&mut lines).await["id"], id);
    }
}

/// The broker refuses call 1 because of the channel, passes on what the server says to call 2, and
/// leaves at call 3. The front end reports 1 and 3, and not the text of the server.
#[tokio::test]
async fn a_call_that_the_channel_could_not_send_is_reported() {
    let (connect, mut backs) = socket_pairs("https://checklist.example.test", false);
    let ((input, shim_in), (shim_out, output)) = (duplex(65536), duplex(65536));
    let (reports, seen) = std::sync::mpsc::channel();
    let report =
        move |code: &str, _, reason: &str| reports.send(format!("{code} {reason}")).unwrap();
    let shim = run_on(connect, (30, Box::new(report)), shim_in, shim_out);
    let broker = async { broker(backs.recv().await.unwrap()).await };
    let (served, (), ()) = tokio::join!(shim, three_calls(input, output), broker);
    served.unwrap();
    let lost = "Checklist lost its broker connection during this call and sent no write for it. Send it again.";
    let reports: Vec<String> = seen.try_iter().collect();
    let channel = "HOST_UNAVAILABLE Checklist did not send this call.";
    assert_eq!(reports, [channel, &format!("CHECKLIST_UNAVAILABLE {lost}")]);
}
