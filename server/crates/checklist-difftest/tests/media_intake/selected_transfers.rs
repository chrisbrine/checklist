use super::*;

pub(super) struct Transfers<'a> {
    pub(super) pool: &'a sqlx::PgPool,
    pub(super) objects: &'a Objects,
    pub(super) verifier: &'a Maintenance,
    pub(super) issuer: &'a Issuer<'a>,
    pub(super) client: &'a reqwest::Client,
    pub(super) address: SocketAddr,
}

pub(super) struct RetainedOriginal {
    pub(super) attachment: String,
    pub(super) hold: String,
    pub(super) version_one: Uuid,
    pub(super) version_two: Uuid,
}

impl Transfers<'_> {
    pub(super) async fn seed_retained_original(
        &self,
        bucket: &dyn object_store::ObjectStore,
        bucket_name: &str,
        item: &Value,
    ) -> RetainedOriginal {
        let attachment = Uuid::new_v4().to_string();
        let hold = Uuid::new_v4().to_string();
        let owner_ref = Uuid::new_v4().to_string();
        let target = Uuid::new_v4().to_string();
        let series = Uuid::new_v4();
        let [version_one, version_two] = [Uuid::new_v4(), Uuid::new_v4()];
        let retained = RetainedOriginal {
            attachment,
            hold,
            version_one,
            version_two,
        };
        let mut db = self.pool.begin().await.unwrap();
        seed_retained_ticket(&mut db).await;
        seed_retained_versions(&mut db, bucket, bucket_name, series, &retained).await;
        pin_retained_version(&mut db, item, &retained, &owner_ref, &target).await;
        db.commit().await.unwrap();
        retained
    }

    pub(super) async fn assert_retained_original(&self, row: &Value, retained: &RetainedOriginal) {
        assert_eq!(row["reference_id"], retained.hold);
        assert_eq!(row["attachment_id"], retained.attachment);
        assert_eq!(row["object_version"], 1);
        let issuer = Issuer {
            capability: "attachment_read",
            write: false,
            ..*self.issuer
        };
        let mut db = self.pool.begin().await.unwrap();
        let mut request = Read::original(retained.attachment.clone());
        let current = self
            .objects
            .lease(&mut db, PROJECT, &issuer, &request)
            .await
            .unwrap();
        assert_eq!(current.object_id, retained.version_two);
        request.object_version = row["object_version"].as_i64();
        let exact = self
            .objects
            .lease(&mut db, PROJECT, &issuer, &request)
            .await
            .unwrap();
        assert_eq!(exact.object_id, retained.version_one);
        assert_eq!(exact.object_version, 1);
        assert_eq!(exact.sha256, current.sha256);
        assert_eq!(row["sha256"], exact.sha256);
        let (handle, _, _) = self
            .objects
            .read_handle(&mut db, PROJECT, &issuer, &exact)
            .await
            .unwrap()
            .unwrap();
        db.commit().await.unwrap();
        self.assert_retained_bytes(handle.url, handle.headers).await;
    }

    async fn assert_retained_bytes(
        &self,
        mut url: reqwest::Url,
        headers: reqwest::header::HeaderMap,
    ) {
        url.set_port(Some(self.address.port())).unwrap();
        let response = self
            .client
            .get(url)
            .header("host", HOST)
            .headers(headers)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(
            response.bytes().await.unwrap().as_ref(),
            b"Retained same-digest attachment bytes"
        );
    }

    pub(super) async fn upload(&self, project: &str, name: &str, bytes: &[u8]) -> Uuid {
        let (upload_id, object_id) = self.reserve_upload(project, name, bytes).await;
        self.send_upload(project, upload_id, bytes).await;
        wait_for_transfer_hops(self.pool, upload_id).await;
        self.commit_upload(project, upload_id).await;
        self.verify_uploaded_bytes(project, object_id, bytes).await;
        object_id
    }

    async fn reserve_upload(&self, project: &str, name: &str, bytes: &[u8]) -> (Uuid, Uuid) {
        let mut db = self.pool.begin().await.unwrap();
        let upload = self
            .objects
            .reserve(
                &mut db,
                project,
                self.issuer,
                &Reserve {
                    task_id: None,
                    kind: Kind::Media,
                    object_series_id: None,
                    expected_object_id: None,
                    name: name.into(),
                    size: bytes.len() as u64,
                    sha256: sha256(bytes),
                },
            )
            .await
            .unwrap();
        db.commit().await.unwrap();
        (upload.upload_id, upload.object_id)
    }

    async fn send_upload(&self, project: &str, upload_id: Uuid, bytes: &[u8]) {
        let mut db = self.pool.begin().await.unwrap();
        let (handle, _) = self
            .objects
            .upload_handle(&mut db, project, self.issuer, upload_id)
            .await
            .unwrap()
            .unwrap();
        db.commit().await.unwrap();
        let mut url = handle.url;
        url.set_port(Some(self.address.port())).unwrap();
        let response = self
            .client
            .put(url)
            .header("host", HOST)
            .headers(handle.headers)
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap_or_else(|_| panic!("4A test transfer failed"));
        assert_eq!(response.status(), reqwest::StatusCode::OK);
    }

    async fn commit_upload(&self, project: &str, upload_id: Uuid) {
        let command = Uuid::new_v4();
        let mut db = self.pool.begin().await.unwrap();
        self.objects
            .claim_commit(&mut db, project, self.issuer, upload_id, command)
            .await
            .unwrap();
        db.commit().await.unwrap();
        let mut db = self.pool.begin().await.unwrap();
        let commit = self
            .objects
            .prepare_commit(&mut db, project, self.issuer, upload_id, command)
            .await
            .unwrap();
        db.commit().await.unwrap();
        let copied = self.objects.copy(&commit).await.unwrap();
        assert!(copied.verified());
        let mut db = self.pool.begin().await.unwrap();
        let result = self
            .objects
            .finish_commit(&mut db, project, self.issuer, copied)
            .await
            .unwrap();
        assert!(matches!(result, CommitOutcome::Published(_)));
        db.commit().await.unwrap();
    }

    async fn verify_uploaded_bytes(&self, project: &str, object_id: Uuid, bytes: &[u8]) {
        let (bucket, key): (String, String) =
            sqlx::query_as("SELECT bucket,object_key FROM checklist.objects WHERE id=$1")
                .bind(object_id)
                .fetch_one(self.pool)
                .await
                .unwrap();
        assert!(key.starts_with(&format!("projects/{project}/shared/")));
        let locator = Locator::new(&bucket, &key).unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
        self.verifier
            .verify(
                &locator,
                &ObjectProof {
                    bytes: bytes.len() as u64,
                    sha256: digest.as_ref().try_into().unwrap(),
                },
            )
            .await
            .unwrap();
    }

    pub(super) async fn assert_published_text(
        &self,
        h: &Harness,
        manifest_id: &str,
        object_id: Uuid,
        expected: &[u8],
        retained: &RetainedOriginal,
    ) {
        let (item, args) = read_published_item(h, manifest_id, object_id).await;
        let digest = self
            .assert_published_originals(&item, object_id, expected, retained)
            .await;
        let grant = mint_original_lease(h, &args).await;
        let object_version = &item["candidates"][0]["slots"][0]["object_version"];
        let target_id = args["target_id"].as_str().unwrap();
        assert_original_lease(h, &grant, object_id, object_version, &digest, target_id).await;
        let get = || self.original_transfer(&grant["transfer"]);
        assert_transferred_text(get(), expected).await;
        revoke_original_reference(h, &args, object_id, target_id).await;
        assert_revoked_transfer(get()).await;
    }

    async fn assert_published_originals(
        &self,
        item: &Value,
        object_id: Uuid,
        expected: &[u8],
        retained: &RetainedOriginal,
    ) -> String {
        let slot = &item["candidates"][0]["slots"][0];
        assert_eq!(slot["object_id"], object_id.to_string());
        assert!(slot.get("text").is_none());
        let digest = sha256(expected);
        assert_eq!(slot["sha256"], digest);
        assert_eq!(item["originals"].as_array().unwrap().len(), 2);
        self.assert_retained_original(&item["originals"][0], retained)
            .await;
        let original = &item["originals"][1];
        assert_eq!(original["reference_id"], object_id.to_string());
        assert_eq!(original["object_version"], slot["object_version"]);
        assert_eq!(original["availability"], "available");
        digest
    }

    fn original_transfer(&self, transfer: &Value) -> reqwest::RequestBuilder {
        let mut url = reqwest::Url::parse(transfer["url"].as_str().unwrap()).unwrap();
        url.set_port(Some(self.address.port())).unwrap();
        let mut request = self.client.get(url).header("host", HOST);
        for (key, value) in transfer["headers"].as_object().unwrap() {
            request = request.header(key, value.as_str().unwrap());
        }
        request
    }
}

// A synthetic PCM RIFF file with two 16-bit samples.
pub(super) const WAV: &[u8] = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x04\0\0\0\0\0\x01\0";

pub(super) struct GarageInspection {
    pub(super) backend: Arc<Maintenance>,
    pub(super) bucket: checklist_object_operations::s3::Bucket,
    pub(super) bucket_name: String,
}
impl FileVerifier for GarageInspection {
    fn classify<'a>(
        &'a self,
        file: MediaFile<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<MediaInspection>> + Send + 'a>> {
        Box::pin(classify_garage_file(self, file))
    }
}

impl GarageInspection {
    async fn read_bounded(&self, key: &str, size: u64) -> Option<Vec<u8>> {
        read_bounded_object(&self.bucket, key, size).await
    }
}

fn parse_sha256_hex(hex: &str) -> Option<[u8; 32]> {
    let mut hash = [0; 32];
    for (index, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * index..2 * index + 2)?, 16).ok()?;
    }
    Some(hash)
}

fn is_valid_wav(bytes: &[u8], size: u64, expected_sha: &str) -> bool {
    bytes.starts_with(b"RIFF")
        && bytes.get(8..12) == Some(b"WAVE")
        && bytes.len() as u64 == size
        && sha256(bytes) == expected_sha
}

async fn classify_garage_file(inspection: &GarageInspection, file: MediaFile<'_>) -> Option<MediaInspection> {
    let audio = file.name.ends_with(".wav") && (44..=65_536).contains(&file.size);
    if file.bucket != inspection.bucket_name || !(file.text_candidate() || audio) { return None; }
    let locator = Locator::new(file.bucket, file.key).ok()?;
    let proof = ObjectProof { bytes: file.size, sha256: parse_sha256_hex(file.sha256)? };
    inspection.backend.verify(&locator, &proof).await.ok()?;
    let bytes = inspection.read_bounded(file.key, file.size).await?;
    if audio && is_valid_wav(&bytes, file.size, file.sha256) { return Some(MediaInspection::Audio); }
    file.inspect_text(&bytes)
}

async fn read_bounded_object(
    bucket: &checklist_object_operations::s3::Bucket,
    key: &str,
    size: u64,
) -> Option<Vec<u8>> {
    let path = Path::parse(key).ok()?;
    let mut stream = bucket.get(&path).await.ok()?.into_stream();
    let mut bytes = Vec::new();
    while let Some(part) = stream.try_next().await.ok()? {
        if bytes.len().checked_add(part.len())? as u64 > size {
            return None;
        }
        bytes.extend_from_slice(&part);
    }
    Some(bytes)
}

pub(super) struct Stop(pub(super) tokio::task::JoinHandle<()>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

const RETAINED_TICKET: &str = "mixed-original-ticket";

async fn seed_retained_ticket(db: &mut sqlx::PgConnection) {
    for statement in [
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'mixed-status',1,'Queued','queued',1)",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'mixed-epic','MIX-E1',1,'Mixed originals')",
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES($1,'mixed-original-ticket','MIX-1',1,'mixed-epic','mixed-status','Mixed originals','ready')",
    ] {
        sqlx::query(statement).bind(PROJECT).execute(&mut *db).await.unwrap();
    }
}

async fn seed_retained_versions(
    db: &mut sqlx::PgConnection,
    bucket: &dyn object_store::ObjectStore,
    bucket_name: &str,
    series: Uuid,
    retained: &RetainedOriginal,
) {
    let ticket = RETAINED_TICKET;
    let bytes = b"Retained same-digest attachment bytes";
    let digest = sha256(bytes);
    sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size)
        VALUES($1,$2,2,$3,'Retained.txt','managed','available',decode($4,'hex'),$5)")
        .bind(PROJECT).bind(&retained.attachment).bind(ticket).bind(&digest).bind(bytes.len() as i64)
        .execute(&mut *db).await.unwrap();
    for (id, version) in [(retained.version_one, 1_i64), (retained.version_two, 2)] {
        let key = format!(
            "projects/{PROJECT}/tickets/{ticket}/attachment/{series}/v{version}/Retained.txt"
        );
        bucket
            .put(&Path::parse(&key).unwrap(), bytes.to_vec().into())
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,
             object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$2,$3,$4,'attachment',1,$5,$6,$7,'Retained.txt',$8,decode($9,'hex'),'available',now(),now())")
            .bind(id).bind(series).bind(PROJECT).bind(ticket).bind(version).bind(bucket_name).bind(key)
            .bind(bytes.len() as i64).bind(&digest).execute(&mut *db).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.object_references
            (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
            VALUES($1,'attachment',$2,'original',$3,$4,$5)",
        )
        .bind(id)
        .bind(&retained.attachment)
        .bind(PROJECT)
        .bind(ticket)
        .bind(version == 2)
        .execute(&mut *db)
        .await
        .unwrap();
    }
}

async fn pin_retained_version(
    db: &mut sqlx::PgConnection,
    item: &Value,
    retained: &RetainedOriginal,
    owner_ref: &str,
    target: &str,
) {
    sqlx::query(
        "INSERT INTO checklist.storage_holds
         (id,project_id,object_id,attachment_id,revision,owner_reference_id,kind,state)
         VALUES($1,$2,$3,$4,1,$5,'media_review','active')",
    )
    .bind(&retained.hold)
    .bind(PROJECT)
    .bind(retained.version_one)
    .bind(&retained.attachment)
    .bind(owner_ref)
    .execute(&mut *db)
    .await
    .unwrap();
    let previous = item["target_id"].as_str().unwrap();
    sqlx::query("INSERT INTO checklist.media_records
         (id,project_id,revision,family,type_id,round_id,item_id,task_id,state,origin,owner_proof_id,authored_at,details)
         SELECT $2,project_id,revision,family,type_id,round_id,item_id,task_id,state,origin,owner_proof_id,authored_at,
            details || jsonb_build_object('id',$2::text,'attachment_owner_id',$3::text,
                                          'attachment_reference_ids',jsonb_build_array($4::text))
         FROM checklist.media_records WHERE id=$1")
        .bind(previous).bind(target).bind(owner_ref).bind(&retained.hold).execute(&mut *db).await.unwrap();
    sqlx::query("INSERT INTO checklist.object_references
         SELECT object_id,ref_kind,$2,representation,project_id,ticket_id,active
         FROM checklist.object_references WHERE project_id=$3 AND ref_kind='media_item_target' AND ref_id=$1")
        .bind(previous).bind(target).bind(PROJECT).execute(&mut *db).await.unwrap();
    sqlx::query("UPDATE checklist.media_records SET revision=revision+1,
         details=details || jsonb_build_object('draft_target_id',$2::text,'revision',revision+1) WHERE id=$1")
        .bind(item["item_id"].as_str().unwrap()).bind(target).execute(&mut *db).await.unwrap();
}

async fn wait_for_transfer_hops(pool: &sqlx::PgPool, upload_id: Uuid) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while transfer_in_progress(pool, upload_id).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both transfer hops ended before the copy claim");
}

async fn transfer_in_progress(pool: &sqlx::PgPool, upload_id: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.transfer_admissions a JOIN checklist.transfer_grants g ON g.id=a.grant_id
          WHERE g.upload_id=$1 AND a.finished_at IS NULL AND a.deadline>clock_timestamp())",
    ).bind(upload_id).fetch_one(pool).await.unwrap()
}

async fn read_published_item(h: &Harness, manifest_id: &str, object_id: Uuid) -> (Value, Value) {
    let mut db = h.fixture.pool.acquire().await.unwrap();
    let manifest = checklist_store_media_authoring::get_record(
        &mut db,
        PROJECT,
        "media_round_manifest",
        manifest_id,
    )
    .await
    .unwrap();
    drop(db);
    let member = &manifest.body["items"][0];
    let target_id = member["target_id"].as_str().unwrap();
    let item = h
        .read_authoring(
            User::Owner,
            checklist_store_media_authoring::Method::ItemGet,
            &json!({"round_id":manifest.body["round_id"],"item_id":member["item_id"]}),
        )
        .await;
    assert_eq!(item["target"]["id"], target_id);
    let args = json!({"project_id":PROJECT,"round_id":manifest.body["round_id"],
        "item_id":member["item_id"],"target_id":target_id,"reference_id":object_id,
        "representation":"lease","seconds":180});
    (item, args)
}

fn original_lease_request(h: &Harness, body: &Value) -> reqwest::RequestBuilder {
    h.client
        .post(format!("{}/v1/commands/media_original_read", h.base))
        .bearer_auth(&h.fixture.owner.access_token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
}

async fn mint_original_lease(h: &Harness, args: &Value) -> Value {
    let mut wrong = args.clone();
    wrong["target_id"] = json!(Uuid::new_v4());
    let response = original_lease_request(h, &wrong).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::CONFLICT);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "MEDIA_BASIS_CHANGED");
    let response = original_lease_request(h, args).send().await.unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let minted: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    minted["data"].clone()
}

async fn assert_original_lease(
    h: &Harness,
    data: &Value,
    object_id: Uuid,
    object_version: &Value,
    digest: &str,
    target_id: &str,
) {
    assert_eq!(data["reference_id"], object_id.to_string());
    assert_eq!(data["attachment"]["object_version"], *object_version);
    assert_eq!(data["attachment"]["sha256"], digest);
    let held: Value = sqlx::query_scalar(
        "SELECT details::jsonb FROM checklist.storage_holds
        WHERE id=$1 AND project_id=$2 AND object_id=$3 AND kind='reader' AND state='active'",
    )
    .bind(data["lease_id"].as_str().unwrap())
    .bind(PROJECT)
    .bind(object_id)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(held["media_target_id"], target_id);
    assert_eq!(held["object_version"], *object_version);
}

async fn assert_transferred_text(request: reqwest::RequestBuilder, expected: &[u8]) {
    let response = request.send().await.unwrap_or_else(|_| panic!("4A text read failed"));
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.content_length(), Some(expected.len() as u64));
    assert_eq!(response.bytes().await.unwrap().as_ref(), expected);
}

async fn revoke_original_reference(h: &Harness, args: &Value, object_id: Uuid, target_id: &str) {
    sqlx::query(
        "UPDATE checklist.object_references SET active=false
        WHERE project_id=$1 AND object_id=$2 AND ref_kind='media_item_target'
          AND ref_id=$3 AND representation='original'",
    )
    .bind(PROJECT)
    .bind(object_id)
    .bind(target_id)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let response = original_lease_request(h, args).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::GONE);
}

async fn assert_revoked_transfer(request: reqwest::RequestBuilder) {
    let response = request
        .send()
        .await
        .unwrap_or_else(|_| panic!("4A expired grant check failed"));
    assert_eq!(response.status(), reqwest::StatusCode::FORBIDDEN);
}
