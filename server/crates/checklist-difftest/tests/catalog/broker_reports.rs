use super::{AsyncBufRead, AsyncWrite, Digest, PROJECT, call, exchange, terminal};
use crate::identity_fixture::OTHER_PROJECT;
use serde_json::{Value, json};

const REPORT: &str = "Installed check ✓\r\nScratch only\n";

pub(super) async fn check(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    ticket: &str,
) {
    let digest = Digest::hash(REPORT.as_bytes());
    let mut args = json!({
        "project_id": PROJECT, "task_id": ticket, "name":"installed-check.txt",
        "mode":"managed", "description":"Scratch check build-fixture-580",
        "source":{"kind":"report_text","text":REPORT}, "expected_sha256":digest,
    });
    refusals(read, write, &args).await;
    let result = call(read, write, 20, "attachment_add", args.clone()).await;
    let receipt = terminal(read, write, 21, result).await;
    let data = &receipt["data"];
    assert_eq!(data["task_id"], ticket, "{receipt}");
    assert_eq!(data["sha256"], json!(digest));
    assert_eq!(data["size"], REPORT.len());
    assert!(!receipt.to_string().contains("Scratch only"));

    args["command_id"] = receipt["command_id"].clone();
    let replay = call(read, write, 22, "attachment_add", args.clone()).await;
    let replay = terminal(read, write, 23, replay).await;
    assert_eq!(replay["command_id"], receipt["command_id"]);
    assert_eq!(replay["data"], *data);
    args["source"]["text"] = json!("changed");
    args["expected_sha256"] = json!(Digest::hash(b"changed"));
    let error = refused(read, write, args).await;
    assert_eq!(error["code"], "INVALID_INPUT");
}

async fn refusals(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    args: &Value,
) {
    let mut outside = args.clone();
    outside.as_object_mut().unwrap().remove("source");
    outside["path"] = json!("/tmp/private-run/ticket/report.txt");
    let error = refused(read, write, outside).await;
    assert_eq!(error["code"], "SOURCE_PATH_OUTSIDE_SCOPE");
    assert!(error["message"].as_str().unwrap().contains("report_text"));
    assert!(!error.to_string().contains("private-run"));
    let mut changed = args.clone();
    changed["source"]["text"] = json!(REPORT.trim_end());
    assert_eq!(
        refused(read, write, changed).await["code"],
        "SOURCE_CHANGED"
    );
    let mut other = args.clone();
    other["project_id"] = json!(OTHER_PROJECT);
    let error = refused(read, write, other).await;
    assert!(
        matches!(
            error["code"].as_str(),
            Some("NOT_AUTHORIZED" | "FORBIDDEN" | "NOT_FOUND")
        ),
        "{error}"
    );
}

async fn refused(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    args: Value,
) -> Value {
    let reply = exchange(read, write, 19, "attachment_add", args, || {
        panic!("refusal must precede attachment dispatch")
    })
    .await;
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    let content = &reply["result"]["structuredContent"];
    assert!(content.get("data").is_none());
    content["error"].clone()
}
