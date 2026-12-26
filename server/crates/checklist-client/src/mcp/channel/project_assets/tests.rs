use super::*;
use crate::commands::{
    Digest,
    mcp::tests::upload_retry::{PROOF, Reply, scripted_server_with},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{sync::Mutex, time::Duration};

const BYTES: &[u8] = include_bytes!("../source_upload/archive.fixture");

#[tokio::test]
async fn workspace_media_stage_keeps_columns_and_uses_the_round_ticket() {
    let existing = Uuid::new_v4();
    let args = json!({"project_id":"project","round_id":"round","sources":[
        {"path":"review.patch","columns":{"track":"voice"}},
        {"object_id":existing}
    ]});
    let read = Reply::Json(
        "200 OK",
        json!({"data":{
            "id":"round","project_id":"project","task_id":"ticket","state":"draft"
        }}),
    );
    let (result, upload) =
        verify_staging(Asset::Media, args, Some(read), ("media", Some("ticket"))).await;
    assert_eq!(
        result["sources"][0],
        json!({"columns":{"track":"voice"},"object_id":upload.object})
    );
    assert_eq!(result["sources"][1], json!({"object_id":existing}));
}

/// CL-879: the claim folder has the ticket's internal ID, and the caller gives the key.
#[tokio::test]
async fn a_ticket_key_stages_a_claim_file_by_selector_and_by_absolute_path() {
    let source = json!({"kind":"attempt_evidence","task_id":"ticket","attempt_id":"claim","path":"review.patch"});
    let path = "/tmp/checklist-evidence/ticket/claim/evidence/review.patch";
    for (field, file) in [("source", source), ("path", json!(path))] {
        let mut args = json!({"project_id":"project","task_id":"T-7"});
        args[field] = file;
        let read = json!({"data":{"id":"ticket","key":"T-7","project_id":"project"}});
        let read = Some(Reply::Json("200 OK", read));
        let upload = ("attachment", Some("ticket"));
        let (staged, ids) = verify_staging(Asset::Attachment, args, read, upload).await;
        assert_eq!(staged["task_id"], "ticket");
        assert_eq!(staged["staged_upload"], json!(ids.upload));
    }
}

#[tokio::test]
async fn workspace_import_stages_for_preview_and_commit() {
    let mut args = json!({"project_id":"project","path":"review.patch",
        "source_format":"checklist-project/1","source_namespace":"fixture"});
    assert_import_staging(Asset::ImportPreview, args.clone()).await;
    args["expected_revision"] = json!(2);
    args["preview_digest"] = json!(Digest::hash(b"preview"));
    assert_import_staging(Asset::ImportCommit, args).await;
}

async fn assert_import_staging(asset: Asset, args: Value) {
    let (staged, ids) = verify_staging(asset, args.clone(), None, ("project_import", None)).await;
    let mut expected = args;
    expected.as_object_mut().unwrap().remove("path");
    expected["staged_upload"] = json!(ids.upload);
    assert_eq!(staged, expected);
}

async fn verify_staging(
    asset: Asset,
    args: Value,
    read: Option<Reply>,
    (kind, ticket): (&str, Option<&str>),
) -> (Value, UploadIds) {
    let ids = UploadIds {
        upload: Uuid::new_v4(),
        object: Uuid::new_v4(),
    };
    let (session, requests) = scripted_server_with(|origin| {
        // The server publishes an attachment itself, so the broker sends no commit.
        let count = if matches!(asset, Asset::Attachment) {
            3
        } else {
            5
        };
        read.into_iter()
            .chain(replies(origin, &ids).into_iter().take(count))
            .collect()
    })
    .await;
    let request = json!({"jsonrpc":"2.0","id":7,"method":"tools/call",
        "params":{"name":asset.name(),"arguments":args}});
    assert!(Asset::local_call(&request).is_some());
    let source: Arc<dyn SourceCapture> = Arc::new(super::super::local_asset::tests::WorkspaceFile);
    let result = run_stage(asset, args, &request, &source, &session)
        .await
        .unwrap_or_else(|_| panic!("broker staging failed"));
    let requests = requests.await.unwrap();
    let reserve = requests
        .iter()
        .find(|entry| entry.path == "/v1/projects/project/uploads")
        .unwrap();
    assert_eq!(
        reserve.body,
        json!({
            "task_id":ticket,"kind":kind,"name":"review.patch","size":BYTES.len(),"sha256":Digest::hash(BYTES)
        })
    );
    let put = requests
        .iter()
        .find(|entry| entry.path == "/file?fixture=true")
        .unwrap();
    assert_eq!(put.digest, Digest::hash(BYTES));
    assert!(!put.headers.contains("authorization:"));
    (result, ids)
}

struct UploadIds {
    upload: Uuid,
    object: Uuid,
}

fn replies(origin: &str, ids: &UploadIds) -> [Reply; 5] {
    let digest = Digest::hash(BYTES);
    let reserve = Uuid::new_v4();
    let commit = Uuid::new_v4();
    let data = json!({"upload_id":ids.upload,"object_id":ids.object,"object_version":1,
        "size":BYTES.len(),"sha256":digest,"state":"reserved"});
    let mut reserved = data.clone();
    reserved["transfer"] = json!({"url":format!("{origin}/file?fixture=true"),"headers":{
        "content-length":BYTES.len().to_string(),"x-amz-checksum-sha256":STANDARD.encode(digest.as_bytes()),
        "x-checklist-grant":Uuid::new_v4()
    }});
    let mut published = data;
    published["state"] = json!("published");
    [
        Reply::Json(
            "200 OK",
            json!({"command_id":reserve,"command_admission":PROOF}),
        ),
        Reply::Json(
            "200 OK",
            json!({"command_id":reserve,"command_outcome":"succeeded","data":reserved}),
        ),
        Reply::Json("200 OK", json!({})),
        Reply::Json(
            "200 OK",
            json!({"command_id":commit,"command_admission":PROOF}),
        ),
        Reply::Json(
            "200 OK",
            json!({"command_id":commit,"command_outcome":"succeeded","data":published}),
        ),
    ]
}

/// Records each staging limit and refuses a file over it, as the real stager does
/// before it copies any byte.
#[derive(Default)]
struct Limited(Mutex<Vec<(String, u64)>>);

impl SourceCapture for Limited {
    fn stage_file(
        &self,
        path: &str,
        limit: u64,
        deadline: Instant,
    ) -> io::Result<(crate::commands::mcp::channel::StagedFile, u64, String)> {
        self.0.lock().unwrap().push((path.into(), limit));
        if BYTES.len() as u64 > limit {
            return Err(io::Error::other("FILE_TOO_LARGE"));
        }
        super::super::local_asset::tests::WorkspaceFile.stage_file("review.patch", limit, deadline)
    }
}

#[tokio::test]
async fn workspace_media_checks_the_remaining_total_before_each_copy() {
    let ids = UploadIds {
        upload: Uuid::new_v4(),
        object: Uuid::new_v4(),
    };
    let read = Reply::Json(
        "200 OK",
        json!({"data":{"id":"round","project_id":"project","task_id":null,"state":"draft"}}),
    );
    let (session, requests) =
        scripted_server_with(|origin| std::iter::once(read).chain(replies(origin, &ids)).collect())
            .await;
    let limited = Arc::new(Limited::default());
    let source: Arc<dyn SourceCapture> = limited.clone();
    let mut args = json!({"project_id":"project","round_id":"round",
        "sources":[{"path":"one.wav"},{"path":"two.wav"}]});
    let Ok(sources) = take_media_files(args.as_object_mut().unwrap(), &json!(Uuid::nil())) else {
        panic!("media sources were refused");
    };
    let files = ProjectFiles {
        asset: Asset::Media,
        source: &source,
        session: &session,
        project: "project".into(),
        deadline: Instant::now() + Duration::from_secs(5),
    };
    let total = BYTES.len() as u64 * 3 / 2;
    let mut verify = async |_| Ok(None);
    let mut check = LiveBinding::new(Some(&source), &mut verify);
    let result = files
        .media(args.as_object_mut().unwrap(), sources, total, &mut check)
        .await;
    assert!(matches!(result, Err(CaptureFailure::Refused(code)) if code == "CAPACITY_EXCEEDED"));
    assert_eq!(
        *limited.0.lock().unwrap(),
        [
            ("one.wav".to_owned(), total),
            ("two.wav".to_owned(), total - BYTES.len() as u64)
        ]
    );
    let names: Vec<_> = requests
        .await
        .unwrap()
        .into_iter()
        .map(|entry| entry.body["name"].clone())
        .collect();
    assert!(names.contains(&json!("one.wav")));
    assert!(!names.contains(&json!("two.wav")));
}

struct OutsideWorkspace;

impl SourceCapture for OutsideWorkspace {
    fn stage_file(
        &self,
        path: &str,
        _: u64,
        _: Instant,
    ) -> io::Result<(crate::commands::mcp::channel::StagedFile, u64, String)> {
        assert_eq!(path, "../project.json");
        Err(io::Error::other("SOURCE_PATH_OUTSIDE_SCOPE"))
    }
}

#[tokio::test]
async fn workspace_import_never_reserves_an_out_of_scope_file() {
    let (session, requests) = scripted_server_with(|_| Vec::new()).await;
    let args = json!({"project_id":"project","path":"../project.json",
        "source_format":"checklist-project/1","source_namespace":"fixture"});
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"import_preview","arguments":args}});
    let source: Arc<dyn SourceCapture> = Arc::new(OutsideWorkspace);
    let result = run_stage(Asset::ImportPreview, args, &request, &source, &session).await;
    assert!(
        matches!(result, Err(CaptureFailure::Refused(code)) if code == "SOURCE_PATH_OUTSIDE_SCOPE")
    );
    assert!(requests.await.unwrap().is_empty());
}

async fn run_stage(
    asset: Asset,
    args: Value,
    request: &Value,
    source: &Arc<dyn SourceCapture>,
    session: &Session,
) -> Result<Value, CaptureFailure> {
    let mut verify = async |_| Ok(None);
    let mut check = LiveBinding::new(Some(source), &mut verify);
    let binding = super::super::local_asset::tests::worker_binding();
    super::super::local_asset::stage_fresh(
        (asset, &binding),
        Some(source),
        session,
        (args.as_object().unwrap().clone(), request),
        (Instant::now() + Duration::from_secs(5), &mut check),
    )
    .await
}
