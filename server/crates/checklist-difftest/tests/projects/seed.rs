use super::{Server, event_head, history_row, insert_tickets, task_selection};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

impl Server {
    pub(super) async fn seed(&self, method: &str, args: &Value) -> Value {
        let seed = Seed {
            server: self,
            db: &self.fixture.pool,
            project: args["project_id"].as_str(),
            args,
        };
        seed.run(method).await
    }
}

struct Seed<'a> {
    server: &'a Server,
    args: &'a Value,
    project: Option<&'a str>,
    db: &'a PgPool,
}

impl Seed<'_> {
    async fn run(&self, method: &str) -> Value {
        match method {
            "fixture_triage" => return self.triage().await,
            "fixture_relation_revision" => return self.relation_revision().await,
            "fixture_project" => return self.project().await,
            "fixture_epics" => return self.epics().await,
            "fixture_epic_count" => return self.epic_count().await,
            "fixture_import_replay" => return self.import_replay().await,
            "fixture_scale" => return self.scale().await,
            "fixture_clock" => return json!({"head":event_head(self.server).await}),
            "fixture_history" => return self.history().await,
            "fixture_concurrent" => return self.concurrent().await,
            _ => self.write(method).await,
        }
        json!({})
    }

    async fn write(&self, method: &str) {
        match method {
            "fixture_record" => self.record().await,
            "fixture_event" => self.event().await,
            "fixture_epic_revision" => self.epic_revision().await,
            "fixture_order" => self.order().await,
            "fixture_activate" => self.activate().await,
            "fixture_request" => self.request().await,
            "fixture_worker" => self.server.enroll_worker(self.project.unwrap()).await,
            "fixture_policy" => self.policy().await,
            "fixture_guard" => self.guard().await,
            _ => panic!("unknown fixture operation"),
        }
    }

    async fn record(&self) {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        let body = args["body"].as_str().unwrap_or_default().to_owned()
            + &"x".repeat(args["body_size"].as_u64().unwrap_or(0) as usize);
        let id = Uuid::new_v4().to_string();
        if args["family"] == "message" {
            sqlx::query("INSERT INTO checklist.messages
                (project_id,id,revision,task_id,author,author_kind,origin,kind,effective_audience,body,created_at)
                VALUES($1,$2,1,$3,'fixture','system','system','note','all',$4,statement_timestamp())")
                .bind(project).bind(id).bind(args["task_id"].as_str()).bind(body).execute(db).await.unwrap();
        } else {
            let reference = args["target"].as_str().unwrap();
            let nested = if args["nested_key"] == true {
                json!({(reference):true})
            } else {
                json!({"value":reference})
            };
            sqlx::query(
                "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
                VALUES($1,$2,'fixture_note_ref',1,$3)",
            )
            .bind(id)
            .bind(project)
            .bind(json!({"nested":nested}))
            .execute(db)
            .await
            .unwrap();
        }
    }

    async fn event(&self) {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        let id = Uuid::new_v4().to_string();
        let mut tx = db.begin().await.unwrap();
        let (seq, at): (i64, String) = sqlx::query_as(
            "UPDATE checklist.installation SET event_head=event_head+1
            RETURNING event_head,clock_timestamp()::text",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        sqlx::query("INSERT INTO checklist.event_ids(id,seq,occurred_at) VALUES($1,$2,$3::text::timestamptz)")
            .bind(&id).bind(seq).bind(&at).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO checklist.events(id,seq,occurred_at,project_id,entity_id,actor,kind,visibility,payload)
            VALUES($1,$2,$3::text::timestamptz,$4,$5,'fixture',$6,'project','{}')")
            .bind(id).bind(seq).bind(at).bind(project).bind(args["entity_id"].as_str()).bind(args["kind"].as_str())
            .execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn epic_revision(&self) {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        sqlx::query("UPDATE checklist.epics SET revision=$3 WHERE project_id=$1 AND id=$2")
            .bind(project)
            .bind(args["epic_id"].as_str())
            .bind(args["revision"].as_i64())
            .execute(db)
            .await
            .unwrap();
    }

    async fn order(&self) {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        for (index, task) in args["task_ids"].as_array().unwrap().iter().enumerate() {
            sqlx::query("UPDATE checklist.tickets SET sort_order=$3 WHERE project_id=$1 AND id=$2")
                .bind(project)
                .bind(task.as_str())
                .bind(index as i64)
                .execute(db)
                .await
                .unwrap();
        }
    }

    async fn activate(&self) {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        sqlx::query("UPDATE checklist.tickets SET status_id=(SELECT id FROM checklist.statuses WHERE project_id=$1 AND category='active')
            WHERE project_id=$1 AND id=$2").bind(project).bind(args["task_id"].as_str()).execute(db).await.unwrap();
    }

    async fn triage(&self) -> Value {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        let id = Uuid::new_v4().to_string();
        let number: i64 = sqlx::query_scalar(
            "UPDATE checklist.projects SET next_triage_number=next_triage_number+1
            WHERE id=$1 RETURNING next_triage_number-1",
        )
        .bind(project)
        .fetch_one(db)
        .await
        .unwrap();
        let prefix: String =
            sqlx::query_scalar("SELECT key_prefix FROM checklist.projects WHERE id=$1")
                .bind(project)
                .fetch_one(db)
                .await
                .unwrap();
        let tasks = args["task_ids"].as_array().unwrap();
        sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name,details) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(project).bind(&id).bind(format!("{prefix}-T{number}")).bind(tasks.len() as i64+1)
            .bind(args["name"].as_str()).bind(json!({"purpose":args["purpose"]})).execute(db).await.unwrap();
        for task in tasks {
            sqlx::query("INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
                VALUES($1,$2,1,$3,$4,statement_timestamp())").bind(project).bind(Uuid::new_v4().to_string())
                .bind(&id).bind(task.as_str()).execute(db).await.unwrap();
        }
        json!({"id":id})
    }

    async fn request(&self) {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        sqlx::query("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
            form_revision,blocking,state,created_at,form) VALUES($1,$2,1,$3,'system','fixture',1,false,$4,$5::text::timestamptz,$6)")
            .bind(project).bind(args["request_id"].as_str()).bind(args["task_id"].as_str()).bind(args["state"].as_str())
            .bind(args["created_at"].as_str()).bind(json!({"title":args["title"]})).execute(db).await.unwrap();
    }

    async fn relation_revision(&self) -> Value {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        sqlx::query_scalar(
            "SELECT jsonb_build_object('state',state,'revision',revision)
             FROM checklist.relations WHERE project_id=$1 AND id=$2",
        )
        .bind(project)
        .bind(args["relation_id"].as_str())
        .fetch_one(db)
        .await
        .unwrap()
    }

    async fn project(&self) -> Value {
        let project = self.project;
        let db = self.db;
        sqlx::query_scalar(
            "SELECT jsonb_build_object('id',id,'revision',revision,'archived',archived)
             FROM checklist.projects WHERE id=$1",
        )
        .bind(project)
        .fetch_one(db)
        .await
        .unwrap()
    }

    async fn policy(&self) {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        sqlx::query("UPDATE checklist.projects SET details=details || jsonb_build_object('policy',$2::jsonb) WHERE id=$1")
            .bind(project).bind(&args["policy"]).execute(db).await.unwrap();
    }

    async fn epics(&self) -> Value {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        let count = args["count"].as_i64().unwrap() as i32;
        let ids: Vec<String> = sqlx::query_scalar("INSERT INTO checklist.epics(project_id,id,key,revision,name)
            SELECT $1,gen_random_uuid()::text,CASE WHEN n=1 THEN 'RD-COLLIDE' WHEN n=2 THEN 'rd-collide'
            ELSE 'RD-G'||n END,1,'Fixture group '||n FROM generate_series(1,$2) n RETURNING id::text")
            .bind(project).bind(count).fetch_all(db).await.unwrap();
        json!({"ids":ids})
    }

    async fn epic_count(&self) -> Value {
        let project = self.project;
        let mut args = json!({"project_id":project});
        let mut groups = Vec::new();
        for _ in 0..2 {
            let response = self.server.read("epic_list", &args).send().await.unwrap();
            let result: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
            let batch = result["data"]["groups"].as_array().unwrap();
            groups.extend(batch.iter().map(|group| group["name"].clone()));
            if let Some(cursor) = result["data"]["next_cursor"].as_str() {
                args["cursor"] = json!(cursor);
            } else {
                break;
            }
        }
        json!({"names":groups})
    }

    async fn import_replay(&self) -> Value {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        let import = &args["import"];
        let call = self.server.signed("relation_import", import).await;
        let replay = call.try_clone().unwrap();
        let operation = self.server.accept(call).await;
        let first = self.server.finish(&operation).await;
        let second: Value =
            serde_json::from_slice(&replay.send().await.unwrap().bytes().await.unwrap()).unwrap();
        assert_eq!(first, second);
        let relation = &first["data"]["relations"][0];
        let alias = &first["data"]["aliases"][0];
        let stored: (String,String) = sqlx::query_as(
            "SELECT (SELECT to_jsonb(created_at) #>> '{}' FROM checklist.relations WHERE project_id=$1 AND id=$2),
                    (SELECT to_jsonb(created_at) #>> '{}' FROM checklist.workflow_records WHERE project_id=$1 AND id=$3)",
        ).bind(project).bind(relation["id"].as_str()).bind(alias["id"].as_str()).fetch_one(db).await.unwrap();
        assert_eq!(relation["created_at"], stored.0);
        assert_eq!(alias["created_at"], stored.1);
        json!({"edge_timestamp": relation["created_at"].is_string(), "alias_timestamp":alias["created_at"].is_string()})
    }

    async fn guard(&self) {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        let task = args["task_id"].as_str();
        let state = args["state"].as_str().unwrap();
        match args["kind"].as_str().unwrap() {
            "attempt" => {
                sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state)
                    VALUES($1,'fixture-attempt',1,$2,'implement',$3) ON CONFLICT (project_id,id) DO UPDATE SET state=excluded.state")
                    .bind(project).bind(task).bind(state).execute(db).await.unwrap();
                sqlx::query("UPDATE checklist.tickets SET active_attempt_id=CASE WHEN $3='active' THEN 'fixture-attempt' ELSE NULL END
                    WHERE project_id=$1 AND id=$2").bind(project).bind(task).bind(state).execute(db).await.unwrap();
            }
            "verification" => {
                sqlx::query("UPDATE checklist.tickets SET details=(details-'active_verification_request_id') ||
                    CASE WHEN $3='active' THEN jsonb_build_object('active_verification_request_id','fixture-verification') ELSE '{}'::jsonb END
                    WHERE project_id=$1 AND id=$2").bind(project).bind(task).bind(state).execute(db).await.unwrap();
            }
            "request" => {
                sqlx::query("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
                    form_revision,blocking,state,created_at,updated_at,form) VALUES($1,'fixture-request',1,$2,'system','fixture',
                    1,true,$3,statement_timestamp(),statement_timestamp(),'{}') ON CONFLICT (project_id,id) DO UPDATE SET state=excluded.state")
                    .bind(project).bind(task).bind(state).execute(db).await.unwrap();
            }
            "review" => {
                sqlx::query("INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
                    VALUES($1,'fixture-manifest',1,$2,sha256('fixture'::bytea),1,statement_timestamp(),'{}') ON CONFLICT DO NOTHING")
                    .bind(project).bind(task).execute(db).await.unwrap();
                sqlx::query("INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
                    VALUES($1,'fixture-review',1,$2,'fixture-manifest','human_approval',$3,statement_timestamp())
                    ON CONFLICT (project_id,id) DO UPDATE SET state=excluded.state")
                    .bind(project).bind(task).bind(state).execute(db).await.unwrap();
            }
            "triage" => {
                let triage = args["triage_id"].as_str();
                sqlx::query("INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state)
                    VALUES('fixture-orchestrator',1,'codex',1,'active') ON CONFLICT DO NOTHING")
                    .execute(db).await.unwrap();
                sqlx::query("INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,
                    session_id,authorization_generation,state) VALUES($1,'fixture-orchestration',1,$2,'fixture-orchestrator',1,$3)")
                    .bind(project).bind(triage).bind(state).execute(db).await.unwrap();
            }
            "source" => {
                sqlx::query("INSERT INTO checklist.workflow_records(project_id,id,revision,task_id,family,state,details)
                    VALUES($1,'fixture-source',1,$2,'source_execution',$3,'{}') ON CONFLICT (id) DO UPDATE SET state=excluded.state")
                    .bind(project).bind(task).bind(state).execute(db).await.unwrap();
            }
            "attachment" => {
                sqlx::query("INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability)
                    VALUES($1,'fixture-attachment',1,$2,'fixture.bin','managed',$3)")
                    .bind(project).bind(task).bind(state).execute(db).await.unwrap();
            }
            _ => panic!("unknown guard fixture"),
        }
    }

    async fn scale(&self) -> Value {
        let args = self.args;
        let project = self.project;
        let count = args["count"].as_i64().unwrap() as i32;
        let ids = insert_tickets(
            self.server,
            project.unwrap(),
            args["epic_id"].as_str().unwrap(),
            args["status_id"].as_str().unwrap(),
            count,
        )
        .await;
        let selection = args["selection"].as_u64().unwrap_or(count as u64) as usize;
        let tasks = task_selection(&ids[..selection], 1);
        let undo = task_selection(&ids[..selection], 2);
        let revisions: Map<_, _> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                (
                    id.clone(),
                    json!(if i < selection {
                        args["selection_revision"].as_i64().unwrap_or(1)
                    } else {
                        1
                    }),
                )
            })
            .collect();
        json!({"ids":ids,"tasks":tasks,"undo":undo,"revisions":revisions})
    }

    async fn history(&self) -> Value {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        let rows: Vec<(String,Option<String>,Value)> = sqlx::query_as(
            "SELECT kind,entity_id::text,payload::jsonb FROM checklist.events WHERE project_id=$1 AND seq>$2 ORDER BY seq",
        ).bind(project).bind(args["after"].as_i64()).fetch_all(db).await.unwrap();
        let rows = rows
            .into_iter()
            .map(|(kind, entity, data)| history_row(&kind, entity.as_deref(), &data, args))
            .collect::<Vec<_>>();
        json!({"rows":rows})
    }

    async fn concurrent(&self) -> Value {
        let args = self.args;
        let project = self.project;
        let db = self.db;
        let mut writer = db.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.workflow_records(id,family,revision,details)
            VALUES($1,'fixture_ref',1,$2)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(json!({"nested":{"target":args["epic_id"]}}))
        .execute(&mut *writer)
        .await
        .unwrap();
        let call = self
            .server
            .signed(
                "epic_delete",
                &json!({"project_id":project,"epic_id":args["epic_id"],"expected_revision":1}),
            )
            .await;
        let id = self.server.accept(call).await;
        let operation = self.server.finish(&id);
        tokio::pin!(operation);
        let waiting = async {
            let wait = tokio::time::timeout(Duration::from_secs(3), wait_for_epic_delete(db)).await;
            assert!(
                wait.is_ok(),
                "delete did not contend for the writer's reference lock"
            );
        };
        let early = async {
            let result = (&mut operation).await;
            panic!("operation ended before reaching lock: {result}");
        };
        tokio::select! {
            () = waiting => {},
            () = early => {},
        }
        writer.commit().await.unwrap();
        let result = operation.await;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.epics WHERE project_id=$1 AND id=$2)",
        )
        .bind(project)
        .bind(args["epic_id"].as_str())
        .fetch_one(db)
        .await
        .unwrap();
        json!({"deletion":result["error"]["code"],"still_exists":exists})
    }
}

async fn wait_for_epic_delete(db: &PgPool) {
    loop {
        let blocked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_catalog.pg_stat_activity
            WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'SELECT index_ready%')")
            .fetch_one(db).await.unwrap();
        if blocked {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
