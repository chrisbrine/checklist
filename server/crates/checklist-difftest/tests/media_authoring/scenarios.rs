use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding, pair, sign_command,
};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{
    Audience, EnrollmentPurpose, KeyPurpose, Permission, encode_secret,
};
use checklist_domain::media_authoring::canonical_query_filter;
use checklist_store::{
    identity::Credentials,
    media_authoring::{
        self as media, CANDIDATE, CONTEXT, DEFINITION, ITEM, MANIFEST, METHODS, ROUND, TARGET, TYPE,
    },
};
use reqwest::{Client, StatusCode};
use serde_json::{Map, Value, json};
use std::time::Duration;

#[path = "regressions.rs"]
mod regressions;

struct Harness {
    fixture: Fixture,
    client: Client,
    base: String,
    task: tokio::task::JoinHandle<()>,
    worker: Credentials,
    peer: Credentials,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Harness {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        for project in [PROJECT, OTHER_PROJECT] {
            sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
                .bind(project)
                .execute(&fixture.pool)
                .await
                .unwrap();
        }
        let caps = METHODS
            .iter()
            .map(|method| method.name().to_owned())
            .collect();
        let key = Key::new();
        let target = key.target("fixture-3ga-machine", KeyPurpose::MachineAttestation);
        let mut approval = machine_approval(Permission::Write);
        approval.workspaces[0].capabilities = caps;
        let purpose = EnrollmentPurpose::MachineEnroll;
        let signed = sign_command(
            &fixture,
            "POST /v1/auth/machines/enrollments",
            None,
            &json!({"purpose":purpose,"target":target,"machine":approval}),
        )
        .await;
        let (_, approved) = fixture
            .service
            .approve_enrollment(
                &fixture.owner.access_token,
                signed.mutation(),
                target,
                Some(approval),
                purpose,
            )
            .await
            .unwrap();
        let machine = pair(
            &fixture.service,
            Audience::Machine,
            &approved.unwrap(),
            &key,
        )
        .await;
        let mut binding = native_binding();
        binding.capabilities = METHODS.iter().map(|m| m.name().to_owned()).collect();
        let worker = fixture.agent(&key, &machine, &binding).await;
        binding.conversation = "conversation-peer".into();
        let peer = fixture.agent(&key, &machine, &binding).await;
        fn reply(_: &Extensions, value: &Value) -> Response {
            Json(value).into_response()
        }
        use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
        let mut ca = CertificateParams::default();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap();
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
            cert.pem().into_bytes(),
            key.serialize_pem().into_bytes(),
        )
        .await
        .unwrap();
        let router = checklist_api::media_authoring::router(fixture.service.clone(), reply)
            .merge(checklist_api::media_authoring::document_router(
                fixture.service.clone(),
                reply,
            ))
            .merge(checklist_api::projects::router(
                fixture.service.clone(),
                reply,
            ));
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum_server::from_tcp_rustls(listener, tls)
                .unwrap()
                .serve(router.into_make_service())
                .await
                .unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_pem(ca.pem().as_bytes()).unwrap())
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Self {
            fixture,
            client,
            base,
            task,
            worker,
            peer,
        }
    }

    fn access(&self, role: &str) -> (&Credentials, Audience) {
        match role {
            "owner" => (&self.fixture.owner, Audience::Owner),
            "worker" => (&self.worker, Audience::Agent),
            "peer" => (&self.peer, Audience::Agent),
            _ => panic!("unknown fixture role"),
        }
    }

    fn reader(
        &self,
        method: &str,
        role: &str,
        project: &str,
        args: &Value,
    ) -> reqwest::RequestBuilder {
        let mut url = reqwest::Url::parse(&format!("{}/v1/queries/{method}", self.base)).unwrap();
        url.query_pairs_mut().append_pair("project_id", project);
        let mut compound = args
            .get("filter")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(list) = args.get("list") {
            compound.insert("list".into(), list.clone());
        }
        if !compound.is_empty() || args.get("filter").is_some() {
            let wire = encode_secret(&canonical_query_filter(&compound).unwrap());
            url.query_pairs_mut().append_pair("filter", &wire);
        }
        for (key, value) in args.as_object().unwrap() {
            match value {
                _ if matches!(key.as_str(), "filter" | "list") => (),
                Value::Array(values) => {
                    for value in values {
                        url.query_pairs_mut()
                            .append_pair(key, value.as_str().unwrap());
                    }
                }
                Value::String(value) => {
                    url.query_pairs_mut().append_pair(key, value);
                }
                value => {
                    url.query_pairs_mut().append_pair(key, &value.to_string());
                }
            }
        }
        self.client
            .get(url)
            .bearer_auth(&self.access(role).0.access_token)
    }

    async fn writer(
        &self,
        method: &str,
        role: &str,
        project: &str,
        args: &Value,
    ) -> reqwest::RequestBuilder {
        let (credentials, audience) = self.access(role);
        let mut wire = args.clone();
        wire["project_id"] = json!(project);
        let tag = wire.as_object_mut().unwrap().remove("if_match");
        let mut request = self
            .client
            .post(format!("{}/v1/commands/{method}", self.base))
            .bearer_auth(&credentials.access_token)
            .header("content-type", "application/json")
            .body(wire.to_string());
        if let Some(tag) = tag {
            request = request.header("if-match", tag.as_str().unwrap());
        }
        if audience == Audience::Owner {
            let signed = sign_command(&self.fixture, method, Some(project), args).await;
            let mutation = signed.mutation();
            request
                .header("checklist-command-id", mutation.command_id)
                .header("checklist-command-admission", mutation.admission.unwrap())
                .header("checklist-device-id", &signed.headers.device_id)
                .header(
                    "checklist-challenge-id",
                    signed.headers.challenge_id.to_string(),
                )
                .header(
                    "checklist-signature",
                    encode_secret(signed.headers.signature.as_bytes()),
                )
        } else {
            let admission = self
                .fixture
                .service
                .mint(&credentials.access_token, audience)
                .await
                .unwrap();
            request
                .header("checklist-command-id", admission.command_id.to_string())
                .header("checklist-command-admission", admission.proof())
        }
    }

    async fn send(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
        Self::decode(request.send().await.unwrap()).await
    }

    async fn decode(response: reqwest::Response) -> (StatusCode, Value) {
        let status = response.status();
        let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        (status, body)
    }

    async fn invoke(&self, method: &str, role: &str, project: &str, args: &Value) -> Value {
        if method == "fixture_policy" {
            sqlx::query("UPDATE checklist.projects SET agent_rule_changes=$2 WHERE id=$1")
                .bind(project)
                .bind(args["mode"].as_str().unwrap())
                .execute(&self.fixture.pool)
                .await
                .unwrap();
            return json!({"data":{}});
        }
        if method == "fixture_round_times" {
            for (key, date) in [
                ("first", "2026-02-01T00:00:01Z"),
                ("second", "2026-02-01T00:00:02Z"),
            ] {
                sqlx::query("UPDATE checklist.media_records SET authored_at=$3::text::timestamptz,
                   details=jsonb_set(details::jsonb,'{created_at}',to_jsonb($3::text)) WHERE project_id=$1 AND id=$2")
                    .bind(project).bind(args[key].as_str().unwrap()).bind(date).execute(&self.fixture.pool).await.unwrap();
            }
            return json!({"data":{}});
        }
        if method == "fixture_record" {
            let family = match args["family"].as_str().unwrap() {
                DEFINITION => DEFINITION,
                CANDIDATE => CANDIDATE,
                TARGET => TARGET,
                MANIFEST => MANIFEST,
                _ => panic!("unsupported fixture evidence family"),
            };
            let mut db = self.fixture.pool.acquire().await.unwrap();
            let record = media::get_record(&mut db, project, family, args["id"].as_str().unwrap())
                .await
                .unwrap();
            return json!({"data":record.body});
        }
        if method == "fixture_publish_text" {
            let entry = &args["items"][0];
            let read_head = || {
                Self::send(self.reader(
                    "media_round_header",
                    "owner",
                    project,
                    &json!({"round_id":args["round_id"]}),
                ))
            };
            let (_, head) = read_head().await;
            assert!(
                head["data"]["observed_context_token"] == args["observed_context_token"],
                "text publication requires the current owner round token"
            );
            let mut db = self.fixture.pool.begin().await.unwrap();
            let mut round =
                media::get_record(&mut db, project, ROUND, args["round_id"].as_str().unwrap())
                    .await
                    .unwrap();
            let mut item =
                media::get_record(&mut db, project, ITEM, entry["item_id"].as_str().unwrap())
                    .await
                    .unwrap();
            let definition = media::get_record(
                &mut db,
                project,
                DEFINITION,
                round.body["type_revision_id"].as_str().unwrap(),
            )
            .await
            .unwrap();
            let context = media::get_record(
                &mut db,
                project,
                CONTEXT,
                round.body["context_id"].as_str().unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(round.body["revision"], args["expected_revision"]);
            assert_eq!(item.body["revision"], entry["expected_revision"]);
            assert_eq!(item.body["draft_target_id"], entry["target_id"]);
            let mut target = media::get_record(
                &mut db,
                project,
                TARGET,
                entry["target_id"].as_str().unwrap(),
            )
            .await
            .unwrap();
            assert_eq!(
                target.body["review_basis_signature"],
                entry["review_basis_signature"]
            );
            let draft = target.reference();
            target.body["published_from_target_id"] = json!(target.id());
            target.body["id"] = json!(uuid::Uuid::new_v4());
            target.body["record_references"]
                .as_array_mut()
                .unwrap()
                .push(draft);
            media::insert_record(&mut db, &target, None).await.unwrap();
            item.body["draft_target_id"] = json!(target.id());
            item.append_reference(&target).unwrap();
            media::replace_head(&mut db, &mut item).await.unwrap();
            let mut body =
                media::build_manifest(&round, &definition, &context, &[(&item, &target)]).unwrap();
            body["id"] = json!(uuid::Uuid::new_v4());
            body["project_id"] = json!(project);
            body["revision"] = json!(1);
            body["origin"] = json!("agent");
            body["created_at"] = round.body["created_at"].clone();
            let manifest = media::Record {
                family: MANIFEST,
                body,
            };
            media::insert_record(&mut db, &manifest, None)
                .await
                .unwrap();
            round.body["manifest_id"] = json!(manifest.id());
            round.body["state"] = json!("open");
            round.append_reference(&manifest).unwrap();
            media::replace_head(&mut db, &mut round).await.unwrap();
            db.commit().await.unwrap();
            let (_, opened) = read_head().await;
            assert_eq!(
                opened["data"]["revision"],
                args["expected_revision"].as_i64().unwrap() + 1
            );
            return opened;
        }
        let kind = METHODS.iter().find(|m| m.name() == method).unwrap();
        let request = if kind.read() {
            self.reader(method, role, project, args)
        } else {
            self.writer(method, role, project, args).await
        };
        let response = request.send().await.unwrap();
        if response.status() == StatusCode::ACCEPTED {
            let location = response.headers()[reqwest::header::LOCATION]
                .to_str()
                .unwrap()
                .to_owned();
            self.run_operation(&location).await;
            return Self::send(self.operation(&location, role)).await.1;
        }
        Self::decode(response).await.1
    }

    async fn ok(&self, method: &str, role: &str, args: Value) -> Value {
        let response = self.invoke(method, role, PROJECT, &args).await;
        assert!(
            response.get("error").is_none(),
            "{method}: {:?}",
            response["error"]
        );
        response["data"].clone()
    }
}

fn expand(value: &Value, bindings: &Map<String, Value>) -> Value {
    match value {
        Value::Object(v) if v.len() == 1 && v.contains_key("$ref") => {
            bindings[v["$ref"].as_str().unwrap()].clone()
        }
        Value::Object(v) => Value::Object(
            v.iter()
                .map(|(k, value)| (k.clone(), expand(value, bindings)))
                .collect(),
        ),
        Value::Array(v) => Value::Array(v.iter().map(|value| expand(value, bindings)).collect()),
        _ => value.clone(),
    }
}

fn select<'a>(mut data: &'a Value, path: &str) -> Option<&'a Value> {
    for key in path.split('.') {
        data = if data.is_array() {
            data.get(key.parse::<usize>().ok()?)?
        } else {
            data.get(key)?
        };
    }
    Some(data)
}

pub async fn run(raw: &str) -> Value {
    let fixture: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(fixture["version"], 1);
    let h = Harness::new().await;
    let mut bindings = Map::new();
    let mut output = Map::new();
    for step in fixture["steps"].as_array().unwrap() {
        let name = step["id"].as_str().unwrap();
        let method = step["method"].as_str().unwrap();
        let role = step["caller"].as_str().unwrap_or("owner");
        let project = if step["foreign"] == true {
            OTHER_PROJECT
        } else {
            PROJECT
        };
        let args = expand(&step["params"], &bindings);
        let result = h.invoke(method, role, project, &args).await;
        if let Some(code) = step["code"].as_str() {
            assert_eq!(
                result["error"]["code"], code,
                "{name}: {:?}",
                result["error"]
            );
            output.insert(name.into(), json!({"code":code}));
            continue;
        }
        assert!(
            result.get("error").is_none(),
            "{name}: {:?}",
            result["error"]
        );
        let data = &result["data"];
        if let Some(bind) = step["bind"].as_object() {
            for (key, path) in bind {
                let value = select(data, path.as_str().unwrap())
                    .unwrap_or_else(|| panic!("{name} binding {key}"))
                    .clone();
                assert!(!value.is_null(), "{name} binding {key}");
                assert!(bindings.insert(key.clone(), value).is_none());
            }
        }
        if let Some(excluded) = step["omit"].as_array() {
            for path in excluded {
                assert!(
                    select(data, path.as_str().unwrap()).is_none(),
                    "{name} exposed {path}"
                );
            }
        }
        let mut checked = Map::new();
        if let Some(expected) = step["expect"].as_object() {
            for (path, template) in expected {
                assert_eq!(
                    select(data, path),
                    Some(&expand(template, &bindings)),
                    "{name}, {path}"
                );
                checked.insert(path.clone(), template.clone());
            }
        }
        output.insert(name.into(), json!({"check":checked,"omit":step["omit"]}));
    }
    Value::Object(output)
}

pub async fn manifest_and_authority() {
    let h = Harness::new().await;
    let kind = h
        .ok(
            "media_type_create",
            "owner",
            json!({"title":"Exact media","schema":{"schema_version":1,"name":"Exact media",
        "slots":[{"id":"text","kind":"text","required":true}]}}),
        )
        .await;
    let adopted=h.ok("media_type_adopt","owner",json!({"type_id":kind["id"],"expected_revision":1,
        "type_revision_id":kind["draft_revision_id"],"observed_type_token":kind["observed_type_token"]})).await;
    let round = h
        .ok(
            "media_round_create",
            "owner",
            json!({"type_id":kind["id"],"title":"Stored heads"}),
        )
        .await;
    let input = json!({"round_id":round["id"],"title":"Exact body","candidates":[{"slots":[{"slot_id":"text","text":"first\r\n\u{0}é"}]}]});
    let request = h
        .writer("media_item_create", "owner", PROJECT, &input)
        .await;
    let once = request.try_clone().unwrap();
    let original = Harness::send(request).await;
    assert_eq!(original.0, StatusCode::OK);
    assert_eq!(original, Harness::send(once).await);
    let item = &original.1["data"];
    let read = |r: &Value, i: &Value| json!({"round_id":r["id"],"item_id":i["id"]});
    let exact = h.ok("media_item_get", "owner", read(&round, item)).await;
    assert_eq!(
        exact["candidates"][0]["slots"][0]["text"],
        "first\r\n\u{0}é"
    );

    let mut db = h.fixture.pool.begin().await.unwrap();
    let project = PROJECT;
    let mut rd = media::get_record(&mut db, project, ROUND, round["id"].as_str().unwrap())
        .await
        .unwrap();
    let d = media::get_record(
        &mut db,
        project,
        DEFINITION,
        adopted["adopted_revision_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let c = media::get_record(
        &mut db,
        project,
        CONTEXT,
        rd.body["context_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let i = media::get_record(&mut db, project, ITEM, item["id"].as_str().unwrap())
        .await
        .unwrap();
    let t = media::get_record(
        &mut db,
        project,
        TARGET,
        i.body["draft_target_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let body = media::build_manifest(&rd, &d, &c, &[(&i, &t)]).unwrap();
    assert!(media::build_manifest(&rd, &d, &c, &[(&i, &t), (&i, &t)]).is_err());
    let mut forged = t.clone();
    forged.body["context_id"] = json!("foreign-context");
    assert!(media::build_manifest(&rd, &d, &c, &[(&i, &forged)]).is_err());
    let manifest_id = uuid::Uuid::new_v4().to_string();
    let mut body = body;
    body["id"] = json!(manifest_id);
    body["project_id"] = json!(project);
    body["revision"] = json!(1);
    body["origin"] = json!("agent");
    body["created_at"] = round["created_at"].clone();
    media::insert_record(
        &mut db,
        &media::Record {
            family: MANIFEST,
            body: body.clone(),
        },
        None,
    )
    .await
    .unwrap();
    rd.body["manifest_id"] = json!(manifest_id);
    rd.body["state"] = json!("open");
    media::replace_head(&mut db, &mut rd).await.unwrap();
    db.commit().await.unwrap();

    let next = h
        .ok(
            "media_item_update",
            "owner",
            json!({"item_id":item["id"],"expected_revision":1,"title":"Next draft"}),
        )
        .await;
    assert_ne!(item["draft_target_id"], next["draft_target_id"]);
    assert_eq!(
        next["draft_target"]["review_basis_signature"],
        item["draft_target"]["review_basis_signature"]
    );
    let old = h.ok("media_item_get", "owner", read(&round, item)).await;
    assert_eq!(old["published"], true);
    assert_eq!(old["target"]["id"], t.id());
    let worker = h
        .ok("media_round_get", "worker", json!({"round_id":round["id"]}))
        .await;
    assert_eq!(
        worker["manifest"],
        json!({"id":manifest_id,"digest":body["digest"]})
    );
    assert_eq!(worker["items"][0]["target_id"], t.id());
    assert_eq!(
        worker["items"][0]["publication_preview"]["target_id"],
        next["draft_target_id"]
    );
    assert!(worker.get("context").is_none());

    for evidence in [
        &manifest_id,
        t.id(),
        d.id(),
        c.id(),
        old["candidates"][0]["id"].as_str().unwrap(),
    ] {
        let failed = sqlx::query(
            "UPDATE checklist.media_records SET revision=revision+1 WHERE project_id=$1 AND id=$2",
        )
        .bind(project)
        .bind(evidence)
        .execute(&h.fixture.pool)
        .await
        .unwrap_err();
        assert_eq!(failed.as_database_error().unwrap().code().unwrap(), "P0001");
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.events WHERE project_id=$1
        AND kind='media_item_create' AND entity_id=$2 AND owner_proof_id IS NOT NULL",
    )
    .bind(project)
    .bind(i.id())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(count, 1, "replay writes one event");

    let read_kind = h
        .reader(
            "media_type_get",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .send()
        .await
        .unwrap();
    let etag = read_kind.headers()["etag"].to_str().unwrap().to_owned();
    let other_issuer = h
        .reader(
            "media_type_get",
            "worker",
            PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(other_issuer.status(), StatusCode::OK);
    assert_ne!(other_issuer.headers()["etag"], etag);
    let unchanged = h
        .reader(
            "media_type_get",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
    let deny = h
        .reader(
            "media_type_get",
            "worker",
            OTHER_PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .header("if-none-match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(deny.status(), StatusCode::FORBIDDEN);
    let guarded = h
        .writer(
            "media_type_revise",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"],"expected_revision":2,
        "if_match":etag,"title":"Same definition label"}),
        )
        .await;
    let (status, body) = Harness::send(guarded).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "signed exact ETag: {:?}",
        body["error"]
    );
    let updated = h
        .reader(
            "media_type_get",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"]}),
        )
        .header("if-none-match", "*")
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    assert_ne!(updated.headers()["etag"], etag);
    let stale = h
        .writer(
            "media_type_revise",
            "owner",
            PROJECT,
            &json!({"type_id":kind["id"],"expected_revision":2,
        "if_match":etag,"title":"Stale label"}),
        )
        .await;
    assert_eq!(
        Harness::send(stale).await.0,
        StatusCode::PRECONDITION_FAILED
    );
    let open = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM checklist.media_records WHERE project_id=$1 AND family=$2",
    )
    .bind(project)
    .bind(TYPE)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(open, 1);
}
