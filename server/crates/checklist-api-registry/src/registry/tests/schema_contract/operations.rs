use super::*;
use checklist_domain::project_transfer::sha256;
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint},
    s3,
    versions::Objects,
};
use checklist_store_runtime::{production::OperationServices, project_transfer::ObjectStageReader};
use object_store::{ObjectStoreExt, path::Path};

const MANAGED: &str = "managed-fixture";
const EXPORTS: &str = "exports-fixture";
const SOURCE: &[u8] = br#"{"format":"checklist-project","schema_version":1,
    "project":{"id":"source-project","name":"Import fixture","key_prefix":"SRC"},
    "group":[{"id":"import-epic","name":"Imported Epic","kind":"epic"}]}"#;

pub(super) struct Operations {
    services: OperationServices,
    bucket: Arc<InMemory>,
    owner: Uuid,
}

pub(in super::super) fn object_services(pool: &PgPool) -> super::super::super::ObjectServices {
    use checklist_store_runtime::media_intake::MediaObjects;

    let endpoint = MaintenanceEndpoint {
        url: "http://127.0.0.1:1",
        region: "us-east-1",
        key: "fixture-key",
        secret: "fixture-secret",
        ca: None,
    };
    let buckets = BucketNames::new(MANAGED, EXPORTS).unwrap();
    let bucket = s3::connect(
        endpoint.url,
        endpoint.region,
        MANAGED,
        endpoint.key,
        endpoint.secret,
    )
    .unwrap();
    let maintenance = Arc::new(Maintenance::new(endpoint, buckets.clone(), pool.clone()).unwrap());
    super::super::super::ObjectServices {
        objects: Arc::new(Objects::new(buckets.clone(), (*maintenance).clone(), None)),
        media: Arc::new(MediaObjects::new(
            maintenance.clone(),
            bucket,
            buckets,
            None,
        )),
        maintenance,
    }
}

impl Operations {
    pub(super) fn new(fixture: &Fixture) -> Self {
        let registry = &fixture.registry.0;
        let bucket = Arc::new(InMemory::new());
        let stages = ObjectStageReader::new(
            registry.config.store.clone(),
            bucket.clone(),
            MANAGED,
            EXPORTS,
        )
        .unwrap();
        Self {
            services: OperationServices {
                intake: registry.intake.clone(),
                decisions: registry.decisions.clone(),
                retention: registry.retention.clone(),
                transfer: registry.transfer.clone(),
                stages: Some(stages),
                backup_schedule: None,
            },
            bucket,
            owner: Uuid::new_v4(),
        }
    }

    pub(super) async fn finish(&self, mcp: &Mcp<'_>, admitted: &Value) -> Value {
        if admitted["command_outcome"] != "accepted" {
            return admitted.clone();
        }
        mcp.fixture
            .service
            .production_operation_turn(self.owner, &self.services)
            .await
            .unwrap();
        mcp.read(
            "operation_get",
            json!({"project_id":PROJECT,"operation_id":admitted["operation_id"]}),
        )
        .await
    }

    async fn stage_import(&self, fixture: &Fixture) -> Uuid {
        let object = Uuid::new_v4();
        let series = Uuid::new_v4();
        let upload = Uuid::new_v4();
        let key = format!("projects/{PROJECT}/shared/project_import/{series}/v1/project.json");
        self.bucket
            .put(&Path::parse(&key).unwrap(), SOURCE.to_vec().into())
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,kind,revision,object_version,
                bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$2,$3,'project_import',1,1,$4,$5,'project.json',$6,decode($7,'hex'),
               'available',statement_timestamp(),statement_timestamp())")
            .bind(object).bind(series).bind(PROJECT).bind(MANAGED).bind(key)
            .bind(SOURCE.len() as i64).bind(sha256(SOURCE)).execute(&fixture.pool).await.unwrap();
        sqlx::query("INSERT INTO checklist.uploads(id,object_id,principal,grant_generation,staging_key,expires_at,
                state,revision,issuer_id,issuer_generation,authority_epoch,incarnation,capability)
             VALUES($1,$2,$3,1,$4,statement_timestamp()+interval '1 hour','published',1,$3,1,1,$5,'object_upload_reserve')")
            .bind(upload).bind(object).bind(WORKER).bind(format!("staging/{upload}/project.json"))
            .bind(fixture.identity.incarnation).execute(&fixture.pool).await.unwrap();
        upload
    }
}

pub(super) async fn imports(mcp: &Mcp<'_>) {
    let upload = mcp.operations.stage_import(mcp.fixture).await;
    let revision_schema =
        &mcp.catalog["import_rollback"]["inputSchema"]["properties"]["expected_revision"];
    assert_eq!(revision_schema["minimum"], 1);
    for (namespace, maximal) in [("schema-minimum", false), ("schema-maximum", true)] {
        let receipt = commit_import(mcp, upload, namespace).await;
        check_import(mcp, &receipt, maximal).await;
    }
}

async fn check_import(mcp: &Mcp<'_>, receipt: &Value, maximal: bool) {
    let mut fields = json!({"receipt_id":receipt});
    if maximal {
        fields = extended(fields, compat());
    }
    let imported = mcp.read("import_receipt_get", fields).await;
    assert_eq!(&imported["id"], receipt, "{imported}");
    assert_eq!(imported["state"], "committed", "{imported}");
    let revision = &imported["revision"];
    if !maximal {
        check_rollback_revision(mcp, receipt, revision).await;
    }
    let args = json!({"receipt_id":receipt,"expected_revision":revision});
    let rollback = mcp.write("import_rollback", args).await;
    let rollback = mcp.operations.finish(mcp, &rollback).await;
    assert_eq!(rollback["command_outcome"], "succeeded", "{rollback}");
    assert_eq!(rollback["data"]["state"], "rolled_back", "{rollback}");
    assert_eq!(&rollback["data"]["receipt_id"], receipt, "{rollback}");
}

async fn commit_import(mcp: &Mcp<'_>, upload: Uuid, namespace: &str) -> Value {
    let mut args = json!({"staged_upload":upload,"source_format":"checklist-project/1","source_namespace":namespace});
    let preview = mcp.write("import_preview", args.clone()).await;
    let preview = mcp.operations.finish(mcp, &preview).await;
    assert_eq!(preview["command_outcome"], "succeeded", "{preview}");
    args["expected_revision"] = preview["data"]["destination_revision"].clone();
    args["preview_digest"] = preview["data"]["preview_digest"].clone();
    let committed = mcp.write("import_commit", args).await;
    let committed = mcp.operations.finish(mcp, &committed).await;
    assert_eq!(committed["command_outcome"], "succeeded", "{committed}");
    assert!(committed["data"]["receipt_id"].is_string(), "{committed}");
    committed["data"]["receipt_id"].clone()
}

async fn check_rollback_revision(mcp: &Mcp<'_>, receipt: &Value, revision: &Value) {
    let current: i64 = sqlx::query_scalar("SELECT revision FROM checklist.projects WHERE id=$1")
        .bind(PROJECT)
        .fetch_one(&mcp.fixture.pool)
        .await
        .unwrap();
    assert_ne!(current, revision.as_i64().unwrap());
    for (expected_revision, code) in [(0, "INVALID_INPUT"), (current, "REVISION_CONFLICT")] {
        let args = json!({"receipt_id":receipt,"expected_revision":expected_revision});
        let reply = mcp.write("import_rollback", args).await;
        let reply = mcp.operations.finish(mcp, &reply).await;
        assert_eq!(reply["error"]["code"], code, "{reply}");
    }
}
