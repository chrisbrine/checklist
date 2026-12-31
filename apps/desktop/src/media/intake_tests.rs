use super::{
    dwell::{CreditKey, MotionKind},
    intake::{IntakeJob, IntakeRequest, prepare, prepare_paths},
    intake_files::inspect_files,
    intake_fixture::PROJECT,
    intake_tls::spawn_fixture,
    verify::{verify_item_record, verify_target_and_bytes},
};
use crate::capabilities::{Request as CapRequest, Work};
use checklist_desktop_core::{DesktopScope, PageProject, SurfaceKind};
use checklist_domain::identity::Digest;
use serde_json::json;
use std::{fs, path::PathBuf, slice};
use uuid::Uuid;

fn temp_media_files() -> (PathBuf, Vec<PathBuf>) {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("cl1052-{}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let f1 = dir.join("Fox_walk.png");
    let f2 = dir.join("Owl-fly.png");
    fs::write(&f1, b"fox-image-bytes").unwrap();
    fs::write(&f2, b"owl-image-payload").unwrap();
    (dir, vec![f1, f2])
}

#[test]
fn intake_cancel_and_local_file_guards_fail_closed() {
    let scope = DesktopScope::new(
        SurfaceKind::Workspace {
            surface: "workspace".into(),
        },
        vec![PageProject::new(PROJECT, "Media", false).unwrap()],
    )
    .unwrap();
    let raw = json!({"project_id": PROJECT, "round_id": "r-1", "task_id": ""}).to_string();
    assert!(prepare(&raw, &scope, false).is_err());
    let req = IntakeRequest::parse(&raw, &scope).unwrap();
    let CapRequest::Response(cancelled) = prepare_paths(req, None).unwrap() else {
        panic!("expected cancel response")
    };
    assert_eq!(cancelled, json!({"cancelled": true, "files": []}));

    let (dir, files) = temp_media_files();
    assert_eq!(inspect_files(&files).unwrap().len(), 2);
    assert!(inspect_files(slice::from_ref(&dir)).is_err());
    assert!(inspect_files(&[dir.join("missing.png")]).is_err());
    #[cfg(unix)]
    {
        let link = dir.join("alias.png");
        std::os::unix::fs::symlink(&files[0], &link).unwrap();
        assert!(inspect_files(&[link]).is_err());
    }
    let req = IntakeRequest::parse(&raw, &scope).unwrap();
    assert!(matches!(
        prepare_paths(req, Some(files)).unwrap(),
        CapRequest::Work(w) if matches!(*w, Work::MediaIntake(_))
    ));
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn intake_publishes_verified_files_without_exposing_paths_and_fails_closed() {
    let (session, mock) = spawn_fixture().await;
    let (dir, files) = temp_media_files();
    let out = IntakeJob::for_test(PROJECT, "r-1", "ticket-1", files.clone())
        .run(&session)
        .await
        .unwrap();
    let list = out["files"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["name"], "Fox_walk.png");
    assert_eq!(
        list[0]["sha256"],
        Digest::hash(b"fox-image-bytes").to_string()
    );
    assert_eq!(list[0]["size"], "15");
    assert!(Uuid::parse_str(list[0]["object_id"].as_str().unwrap()).is_ok());
    assert_eq!(list[1]["name"], "Owl-fly.png");
    assert_eq!(list[1]["size"], "17");
    assert!(!out.to_string().contains(dir.to_str().unwrap()));

    // Fail closed on scope mismatch, non-UUID object_id, or partial PUT.
    assert!(
        IntakeJob::for_test(PROJECT, "r-1", "wrong-task", files.clone())
            .run(&session)
            .await
            .is_err()
    );
    mock.lock().unwrap().round_state = "closed".into();
    assert!(
        IntakeJob::for_test(PROJECT, "r-1", "ticket-1", files.clone())
            .run(&session)
            .await
            .is_err()
    );
    mock.lock().unwrap().round_state = "open".into();
    mock.lock().unwrap().bad_object_id = true;
    assert!(
        IntakeJob::for_test(PROJECT, "r-1", "ticket-1", files.clone())
            .run(&session)
            .await
            .is_err()
    );
    {
        let mut guard = mock.lock().unwrap();
        guard.bad_object_id = false;
        guard.fail_second_put = true;
        guard.puts = 0;
    }
    assert!(
        IntakeJob::for_test(PROJECT, "r-1", "ticket-1", files)
            .run(&session)
            .await
            .is_err()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn verify_still_checks_sha256_revision_and_releases_lease() {
    let (session, mock) = spawn_fixture().await;
    let (ref_id, sha) = {
        let g = mock.lock().unwrap();
        (
            g.still_ref.clone(),
            Digest::hash(&g.still_bytes).to_string(),
        )
    };
    let key = CreditKey {
        project_id: PROJECT.into(),
        round_id: "r-1".into(),
        item_id: "i-1".into(),
        target_id: "t-1".into(),
        revision: 2,
        reference_id: ref_id,
        version: 3,
        sha256: sha,
    };
    assert_eq!(
        verify_target_and_bytes(&session, &key).await.unwrap(),
        MotionKind::Still
    );
    assert!(mock.lock().unwrap().lease_released);

    // Corrupted bytes must fail closed while still releasing the lease.
    {
        let mut g = mock.lock().unwrap();
        g.lease_released = false;
        g.corrupt_download = true;
    }
    assert!(verify_target_and_bytes(&session, &key).await.is_err());
    assert!(mock.lock().unwrap().lease_released);

    // Video MIME classifies as MovingLoop; mismatched revision fails before lease.
    {
        let mut g = mock.lock().unwrap();
        g.corrupt_download = false;
        g.still_mime = "video/mp4".into();
        g.lease_released = false;
    }
    assert!(matches!(
        verify_target_and_bytes(&session, &key).await.unwrap(),
        MotionKind::MovingLoop { .. }
    ));
    let mut wrong_rev = key.clone();
    wrong_rev.revision = 99;
    assert!(verify_target_and_bytes(&session, &wrong_rev).await.is_err());

    // Cached-bytes path verifies authoritative item.revision without acquiring a media lease.
    mock.lock().unwrap().lease_released = false;
    verify_item_record(&session, &key).await.unwrap();
    assert!(!mock.lock().unwrap().lease_released);
    assert!(verify_item_record(&session, &wrong_rev).await.is_err());
}
