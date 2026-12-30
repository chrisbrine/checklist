use super::*;
use checklist_object_operations::backend::Locator;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const PROJECT: &str = "synthetic";

#[tokio::test]
async fn missing_storage_census_counts_settled_originals_across_page_limits() {
    let objects = empty_objects(1);
    let authority = authority();
    let issuer = owner();
    let ids: Vec<_> = (0..51).map(|i| format!("original-{i:02}")).collect();
    let ids: Vec<_> = ids.iter().map(String::as_str).collect();
    let rows = settled_originals(&ids).rows;
    for limit in [1, 2, 48, 200] {
        let issues = inspect_pages(&objects, (&authority, &issuer), &rows, (limit, false)).await;
        assert_settled_originals(&issues, &ids);
    }
}

fn assert_settled_originals(issues: &[Value], ids: &[&str]) {
    assert_eq!(issues.len(), ids.len());
    for (issue, id) in issues.iter().zip(ids) {
        assert_eq!(issue["record_id"], *id);
        assert_eq!(issue["state"], "settled");
        assert!(issue["relative_path"].is_null());
    }
}

async fn start_census_server() -> (Objects, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let objects = empty_objects(listener.local_addr().unwrap().port());
    (objects, tokio::spawn(serve(listener)))
}

#[tokio::test]
async fn missing_storage_census_observes_every_project_family_across_pages() {
    let (objects, server) = start_census_server().await;
    let (authority, issuer) = (authority(), owner());
    let rows = project_rows();
    for limit in [1, 2, 48, 200] {
        let issues = inspect_pages(&objects, (&authority, &issuer), &rows, (limit, false)).await;
        assert_project_issues(&rows, &issues);
    }
    server.abort();
}

#[tokio::test]
async fn missing_storage_census_observes_catalog_payloads_across_pages() {
    let (objects, server) = start_census_server().await;
    let (authority, issuer) = (authority(), owner());
    let mut rows: Vec<_> = (0..46)
        .map(|index| (position(format!("{index:02}")), None))
        .collect();
    let expected = [
        ("miss", "unsettled"),
        ("lost", "settled"),
        ("invalid", "uncheckable"),
    ];
    for id in ["present", "miss", "lost", "invalid"] {
        rows.push((position(id.into()), Some(catalog(id))));
    }
    for limit in [1, 2, 48, 200] {
        let issues = inspect_pages(&objects, (&authority, &issuer), &rows, (limit, true)).await;
        assert_catalog_issues(&issues, &expected);
    }
    server.abort();
}

#[tokio::test]
async fn catalog_metadata_probe_refuses_noncanonical_keys_and_unverified_bucket() {
    use checklist_object_operations::backend::Error as BackendError;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let objects = empty_objects(listener.local_addr().unwrap().port());
    let key = catalog("miss").catalog_key.unwrap();
    let malformed = [
        key.replace("/imports/", "/backups/"),
        key.replace(
            "00000000-0000-0000-0000-000000000001",
            "00000000000000000000000000000001",
        ),
        key.replace(&"bc".repeat(32), &"Bc".repeat(32)),
        key.replace(&"12".repeat(32), &"12".repeat(31)),
        format!("{key}/extra"),
        "projects/synthetic/shared/fixture/object/v1/file".to_owned(),
    ];
    for key in malformed {
        let locator = Locator::new("synthetic-managed", &key).unwrap();
        assert_eq!(
            objects.maintenance().present(&locator, true).await,
            Err(BackendError::InvalidKey)
        );
    }
    let outside = Locator::new("synthetic-exports", &key).unwrap();
    assert_eq!(
        objects.maintenance().present(&outside, true).await,
        Err(BackendError::InvalidKey)
    );
    let locator = Locator::new("synthetic-managed", &key).unwrap();
    assert_eq!(
        objects.maintenance().present(&locator, false).await,
        Err(BackendError::InvalidKey)
    );
    let requests = tokio::spawn(expect_missing_bucket(listener, key));
    assert_eq!(
        objects.maintenance().present(&locator, true).await,
        Err(BackendError::Store)
    );
    requests.await.unwrap();
}

async fn expect_missing_bucket(listener: TcpListener, key: String) {
    for expected in [
        format!("/synthetic-managed/{key}"),
        "/synthetic-managed".into(),
    ] {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 8192];
        let size = stream.read(&mut buffer).await.unwrap();
        let line = std::str::from_utf8(&buffer[..size]).unwrap();
        let mut tokens = line.split_ascii_whitespace();
        assert_eq!(tokens.next(), Some("HEAD"));
        assert_eq!(
            tokens.next().map(|path| path.trim_end_matches('/')),
            Some(expected.as_str())
        );
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    }
}

fn assert_catalog_issues(issues: &[Value], expected: &[(&str, &str)]) {
    assert_eq!(issues.len(), expected.len());
    for (issue, &(id, state)) in issues.iter().zip(expected) {
        assert_eq!(issue["record_id"], id);
        assert_eq!(issue["state"], state);
        assert_eq!(issue["family"], "historical_backup_catalog");
        assert!(issue["project_id"].is_null() && issue["revision"].is_null());
    }
}

fn owner() -> Issuer<'static> {
    Issuer {
        id: PROJECT,
        owner: true,
        capability: "census",
        write: false,
    }
}

fn catalog(id: &str) -> Requirement {
    let d = match id {
        "present" => "ab",
        "miss" => "bc",
        _ => "cd",
    }
    .repeat(32);
    let key = format!(
        "system/imports/00000000-0000-0000-0000-000000000001/{}/{d}",
        "12".repeat(32)
    );
    let path = if id == "invalid" {
        "objects/backup-catalogs/../invalid".into()
    } else {
        format!("objects/backup-catalogs/{id}")
    };
    let loss = (id == "lost").then(|| {
        json!({
            "found_at":"2026-12-04T00:00:00Z", "last_known_sha256":d, "last_known_size":1,
        })
    });
    Requirement::decode(
        json!({"family":Family::HistoricalBackupCatalog,"record_id":id,"revision":1,
        "bucket":"synthetic-managed", "relative_path":path, "catalog_key":key,
        "sha256":d, "size":1, "settled_loss":loss }),
    )
    .unwrap()
}

#[test]
fn missing_storage_census_refuses_global_scope_for_worker_and_binds_cursor() {
    let authority = authority();
    let mut issuer = Issuer {
        id: PROJECT,
        owner: false,
        capability: "census",
        write: false,
    };
    let key = &[3; 32];
    assert!(matches!(
        Census::new(PROJECT, (&authority, &issuer), (2, true, None), Some(key)),
        Err(Error::Forbidden)
    ));
    issuer.owner = true;
    let auth = (&authority, &issuer);
    let census = Census::new(PROJECT, auth, (2, true, None), Some(key)).unwrap();
    let after = cursor::write(&census.scope, key, position("finished-catalog".into())).unwrap();
    assert!(matches!(
        Census::new(PROJECT, auth, (2, false, Some(&after)), Some(key)),
        Err(Error::Rule("CURSOR_RESET"))
    ));
}

fn authority() -> Authority {
    Authority {
        principal: PROJECT.into(),
        issuer_generation: 1,
        grant_generation: 1,
        epoch: 1,
        incarnation: Uuid::new_v4(),
    }
}

fn project_rows() -> Vec<(Seek, Option<Requirement>)> {
    let mut rows = Vec::new();
    let fixtures = [
        (Family::AttachmentOriginal, "original", None),
        (Family::AttachmentPreview, "preview", None),
        (Family::ProjectIcon, "icon", None),
        (Family::SourceCapture, "direct-capture", None),
        (Family::SourceCapture, "embedded-capture", Some("manifest")),
        (Family::SourceExecutionOutput, "execution", None),
        (Family::FinalizedAttachmentImport, "import", None),
        (Family::AttachmentPreview, "present", None),
    ];
    for (ordinal, (family, id, manifest)) in fixtures.into_iter().enumerate() {
        let row = Requirement::decode(json!({
            "family":family,"record_id":id,"revision":1,"authority_record_id":manifest,
            "bucket":"synthetic-managed","object_id":Uuid::new_v4(),
            "relative_path":format!("projects/{PROJECT}/shared/fixture/{id}/v1/{id}"),
        }))
        .unwrap();
        rows.extend((0..7).map(|gap| (position(format!("{ordinal}-gap-{gap}")), None)));
        rows.push((position(format!("{ordinal}-issue")), Some(row)));
    }
    rows
}

fn position(id: String) -> Seek {
    Seek {
        id,
        ..Seek::default()
    }
}

async fn inspect_pages(
    objects: &Objects,
    auth: (&Authority, &Issuer<'_>),
    rows: &[(Seek, Option<Requirement>)],
    (limit, global): (usize, bool),
) -> Vec<Value> {
    let (mut offset, mut after) = (0, None);
    let mut issues = Vec::new();
    for _ in 0..rows.len() {
        let census = Census::new(
            PROJECT,
            auth,
            (limit, global, after.as_deref()),
            Some(&[3; 32]),
        )
        .unwrap();
        if offset != 0 {
            assert_eq!(census.start(), rows[offset - 1].0);
        }
        let end = (offset + 48).min(rows.len());
        let page = InventoryPage {
            rows: rows[offset..end].to_vec(),
            more: end < rows.len(),
        };
        let (page_issues, next, examined) = census.inspect(page, objects).await.unwrap();
        assert!(examined > 0 && examined <= 48);
        assert!(page_issues.len() <= limit);
        issues.extend(page_issues);
        offset += examined;
        after = next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(offset, rows.len());
    issues
}

fn assert_project_issues(rows: &[(Seek, Option<Requirement>)], issues: &[Value]) {
    let expected: Vec<_> = rows
        .iter()
        .filter_map(|(_, row)| row.as_ref())
        .filter(|row| row.record_id != "present")
        .collect();
    assert_eq!(issues.len(), expected.len());
    for (issue, row) in issues.iter().zip(expected) {
        assert_eq!(issue["record_id"], row.record_id);
        assert_eq!(issue["family"], row.family.name());
        assert_eq!(issue["state"], "unsettled");
        assert_eq!(
            issue["authority_record_id"].as_str(),
            row.authority_record_id.as_deref()
        );
    }
}

async fn serve(listener: TcpListener) {
    while let Ok((stream, _)) = listener.accept().await {
        tokio::spawn(head(stream));
    }
}

async fn head(mut stream: TcpStream) {
    let mut buffer = [0u8; 8192];
    let size = stream.read(&mut buffer).await.unwrap();
    let request = std::str::from_utf8(&buffer[..size]).unwrap();
    let mut tokens = request.split_ascii_whitespace();
    assert_eq!(tokens.next(), Some("HEAD"));
    let path = tokens.next().unwrap();
    let status = if path.trim_end_matches('/') == "/synthetic-managed"
        || path.ends_with("/present")
        || path.ends_with(&"ab".repeat(32))
    {
        "200 OK"
    } else {
        "404 Not Found"
    };
    let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(response.as_bytes()).await.unwrap();
}
