use super::*;
use crate::{smoke, tests::storage, workspace};
use checklist_client_session::file_observation::FileObservation;
use std::{
    fs,
    sync::{Arc, atomic::Ordering},
};

fn fixture() -> (Target, Selection) {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(Uuid::new_v4().to_string());
    fs::create_dir(&dir).unwrap();
    let obs = FileObservation::from_file(&workspace::open(&dir).unwrap()).unwrap();
    let root = Uuid::from_u128(1);
    let fp = Digest::canonical(&(
        "checklist-cli-workspace-v1",
        root,
        obs.device.to_string(),
        obs.inode.to_string(),
    ))
    .unwrap();
    let binding = json!({"root_ref":root,"root_fingerprint":fp,"machine_id":"worker","machine_generation":3,
        "machine_grant_generation":5,"revision":7,"label":"Work"});
    let path = dir.join("test.txt");
    fs::write(&path, "local").unwrap();
    let item = Selection::observe(smoke::PROJECT, path, "file", binding).unwrap();
    let target = Target {
        project: smoke::PROJECT.into(),
        task: "ticket".into(),
        id: Uuid::new_v4(),
        local: Uuid::new_v4(),
        revision: 4,
        save: None,
    };
    (target, item)
}

fn proof(target: &Target, item: &Selection) -> Value {
    let file = json!({"size":5,"sha256":Digest::hash(b"local"),"local_ref":target.local,"name":"test.txt","kind":"file"});
    let mut args = target.unsigned(item);
    args["file"] = file.clone();
    json!({"status":"ok","file":file,"unsigned_args":args,"machine_proof":{
        "machine_id":"worker","machine_generation":3,"machine_grant_generation":5,"expires_at":145,
        "signature":checklist_domain::identity::encode_secret(&[1;64])}})
}

#[test]
fn opaque_handle_is_sealed_and_does_not_survive_substitution() {
    let (_, item) = fixture();
    let (state, _) = storage::create(storage::profile(), storage::ORIGIN);
    let picked = item.remember(&state).unwrap();
    assert_eq!(picked.as_object().unwrap().len(), 3);
    assert!(
        !picked
            .to_string()
            .contains(item.path.parent().unwrap().to_str().unwrap())
    );
    let id = Uuid::parse_str(picked["reference"].as_str().unwrap()).unwrap();
    let stored: Selection = state
        .load(&super::super::selection::key(id))
        .unwrap()
        .unwrap();
    assert!(stored == item);
    stored.recheck().unwrap();
    let mut wrong = item.binding.clone();
    wrong["root_ref"] = json!(Uuid::new_v4());
    assert!(Selection::observe("other", item.path.clone(), "file", wrong).is_err());
    fs::write(&item.path, b"changed").unwrap();
    assert!(stored.recheck().is_err());
    #[cfg(unix)]
    {
        let link = item.path.with_extension("link");
        std::os::unix::fs::symlink(&item.path, &link).unwrap();
        assert!(Selection::observe("other", link, "file", item.binding).is_err());
    }
}

#[test]
fn machine_proof_checks_expiry_file_grant_and_scope() {
    let (mut target, item) = fixture();
    let response = proof(&target, &item);
    let intent = target.intent(&item, response.clone(), 100).unwrap();
    target.replay(&item, &intent).unwrap();
    assert!(target.intent(&item, response.clone(), 145).is_err());
    target.revision += 1;
    assert!(target.replay(&item, &intent).is_err());
    assert!(target.intent(&item, response.clone(), 100).is_err());
    target.revision -= 1;
    for path in [
        "/machine_proof/machine_generation",
        "/machine_proof/machine_grant_generation",
        "/unsigned_args/task_id",
        "/file/name",
        "/file/local_ref",
        "/file/sha256",
    ] {
        let mut bad = response.clone();
        *bad.pointer_mut(path).unwrap() = json!("different");
        assert!(target.intent(&item, bad, 100).is_err());
    }
}

fn relink() -> Save {
    serde_json::from_value(json!({"project_id":smoke::PROJECT,"task_id":"ticket","kind":"file",
        "attachment_id":"same","expected_revision":2,"request":{"request_id":"r","expected_revision":7,
        "form_revision":8,"file_request_id":"file"}})).unwrap()
}

#[test]
fn relink_requires_original_attachment_and_next_revision() {
    let (mut target, item) = fixture();
    target.save = Some(relink());
    let file = proof(&target, &item)["file"].clone();
    let mut data = file.clone();
    let result = json!({"project_id":smoke::PROJECT,"task_id":"ticket","mode":"external_reference",
        "machine_id":"worker","workspace_revision":7,"root_ref":Uuid::from_u128(1),"id":"same","revision":"3"});
    data.as_object_mut()
        .unwrap()
        .extend(result.as_object().unwrap().clone());
    let public = target.project_result(&data, &file, &item).unwrap();
    assert_eq!(public["revision"], 3);
    assert_eq!(public["request"], json!(relink().request));
    assert!(public.get("local_ref").is_none());
    for key in [
        "project_id",
        "task_id",
        "id",
        "revision",
        "sha256",
        "kind",
        "machine_id",
        "root_ref",
    ] {
        let mut wrong = data.clone();
        wrong[key] = json!("2");
        assert!(target.project_result(&wrong, &file, &item).is_err());
    }
}

#[tokio::test]
async fn native_reference_reuses_admission_and_exact_receipt() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mock = smoke::launch(None).await.unwrap();
    let (state, keys) = storage::create(storage::profile(), &mock.origin);
    let mut session = Session::new(state, Arc::new(keys), Some(mock.roots)).unwrap();
    session.connect(Some(mock.pair)).await.unwrap();
    let (mut target, item) = fixture();
    let admission = admit(session.authorized(session.post("/v1/command-admissions")))
        .await
        .unwrap();
    let wire = target.wire(&session, &item, &admission).unwrap();
    assert_eq!(wire["owner_generation"], 1);
    assert_eq!(wire["command_id"], admission.command_id.to_string());
    let signed = target.intent(&item, proof(&target, &item), 100).unwrap();
    native::reserve(&session.state, target.id, &signed, admission).unwrap();
    let first = target.submit(&session, &item).await.unwrap();
    assert_eq!(
        first,
        json!({"command_id":target.id,"result":{"project_id":smoke::PROJECT,"task_id":"ticket","task_revision":4}})
    );
    assert!(mock.verified.swap(false, Ordering::AcqRel));
    assert_eq!(target.submit(&session, &item).await.unwrap(), first);
    target.task = "foreign".into();
    assert!(target.submit(&session, &item).await.is_err());
    assert!(!mock.verified.load(Ordering::Acquire));
    assert_eq!(mock.admissions.load(Ordering::Acquire), 1);
}
