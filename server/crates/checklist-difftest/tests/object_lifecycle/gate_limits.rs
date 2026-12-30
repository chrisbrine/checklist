//! Step 1b: a `source_capture` object takes up to 1 GiB. Every other kind
//! keeps its own limit. A reservation checks the size before any byte moves,
//! so these cases send no object bytes to Garage.

use super::*;

const MIB: u64 = 1024 * 1024;
const SOURCE_LIMIT: u64 = 1024 * MIB;
const GENERAL_LIMIT: u64 = 500 * MIB;

#[checklist_test_pg::pg_test]
async fn source_capture_size_limit() {
    if !crate::has_4a_services() {
        return;
    }
    timeout(Duration::from_secs(90), limits())
        .await
        .expect("bounded source capture size limit gate");
}

async fn limits() {
    let fixture = Fixture::new().await;
    let owner = fixture.owner().await;
    let accepted = reserve(&fixture, &owner, Kind::SourceCapture, 600 * MIB).await;
    let upload = accepted.unwrap_or_else(|_| panic!("a 600 MiB source capture is accepted"));
    assert_eq!(upload.size, 600 * MIB);
    let at_limit = reserve(&fixture, &owner, Kind::SourceCapture, SOURCE_LIMIT).await;
    assert!(at_limit.is_ok(), "a 1 GiB source capture is accepted");
    assert_too_large(
        reserve(&fixture, &owner, Kind::Attachment, 600 * MIB).await,
        GENERAL_LIMIT,
    );
    assert_too_large(
        reserve(&fixture, &owner, Kind::SourceCapture, SOURCE_LIMIT + 1).await,
        SOURCE_LIMIT,
    );
    println!(
        "1b source_capture accepts 600 MiB and 1 GiB; 1 GiB + 1 and a 600 MiB attachment refused"
    );
}

fn assert_too_large(result: Result<Upload, Error>, expected: u64) {
    match result {
        Err(Error::TooLarge { limit, .. }) => assert_eq!(limit, expected),
        _ => panic!("the reservation must be refused with the {expected}-byte limit"),
    }
}

async fn reserve(fixture: &Fixture, owner: &str, kind: Kind, size: u64) -> Result<Upload, Error> {
    let mut db = fixture.tx().await;
    let name = if kind == Kind::SourceCapture {
        "source.archive"
    } else {
        "large.bin"
    };
    let upload = fixture
        .service
        .reserve(
            &mut db,
            &fixture.project,
            &issuer(owner),
            &Reserve {
                task_id: Some(fixture.ticket.clone()),
                kind,
                object_series_id: None,
                expected_object_id: None,
                name: name.into(),
                size,
                sha256: Digest::hash(name.as_bytes()).to_string(),
            },
        )
        .await;
    db.commit().await.unwrap();
    upload
}
