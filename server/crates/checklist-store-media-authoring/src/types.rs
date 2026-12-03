use super::{
    Admission, DEFINITION, Fault, Method, Record, TYPE, array, current_type, id, insert_record,
    pick,
    records::{Row, child, decode, from_arg, new_record, required, select},
    replace_head, revision, rounds, text,
};
use super::{
    canonical::signature,
    schema::Definition,
    starters::{STARTERS, starter_schema},
};
use checklist_domain::media_authoring::MAX_ENABLED_TYPES;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn write(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    project_record: &Value,
) -> Result<Value, Fault> {
    use Method::*;
    if method == TypeCreate {
        let record = create(db, project, args, auth, None).await?;
        return change_view(db, &record, auth).await;
    }
    if method == TypeAdoptStarter {
        return adopt_starter(db, project, args, auth, project_record).await;
    }
    let mut record = from_arg(db, project, TYPE, &args["type_id"]).await?;
    revision(args, &record.body)?;
    match method {
        TypeRevise => {
            let prior = draft(db, &record).await?;
            let definition = define(db, &record, args, Some(&prior), auth).await?;
            record.body["draft_revision_id"] = json!(definition.id());
            record.append_reference(&definition)?;
            replace_head(db, &mut record).await?;
            change_view(db, &record, auth).await
        }
        TypeAdopt => adopt_type(db, project, args, auth, &mut record).await,
        TypeRetire | TypeRestore => change_retirement(db, method, project, record, auth).await,
        _ => Err(Error::InvalidInput.into()),
    }
}

async fn adopt_type(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    record: &mut Record,
) -> Result<Value, Fault> {
    if record.body["state"] == "retired" {
        return Err(Fault::rule("MEDIA_TYPE_RETIRED"));
    }
    let definition = draft(db, record).await?;
    if id(&args["type_revision_id"])? != definition.id()
        || !auth.verify(
            &args["observed_type_token"],
            "mt1",
            project,
            &observation(db, record).await?,
        )
    {
        return Err(Fault::rule("MEDIA_CONTEXT_CHANGED"));
    }
    if record.body["enabled"] != true {
        ensure_capacity(db, project).await?;
    }
    adopt(db, record, &definition, auth).await?;
    change_view(db, record, auth).await
}

async fn adopt_starter(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    project_record: &Value,
) -> Result<Value, Fault> {
    revision(args, project_record)?;
    let name = text(&args["starter"], 256)?;
    let (starter, label) = STARTERS
        .iter()
        .find(|(id, label)| *id == name || *label == name)
        .ok_or_else(|| {
            Fault::Rule(
                "MEDIA_STARTER_UNKNOWN",
                json!({"starters":STARTERS.iter()
            .map(|(id,name)| json!({"id":id,"name":name})).collect::<Vec<_>>()}),
            )
        })?;
    let title = args
        .get("title")
        .map(|v| text(v, 256))
        .transpose()?
        .unwrap_or(label);
    let existing: Option<(String, String)> = sqlx::query_as(
        "SELECT id::text,state FROM checklist.media_records WHERE project_id=$1
        AND family='media_review_type' AND (details->>'starter_id'=$2 OR
          lower(details->>'title') IN (lower($3),lower($4))) ORDER BY storage_order LIMIT 1",
    )
    .bind(project)
    .bind(starter)
    .bind(label)
    .bind(title)
    .fetch_optional(&mut *db)
    .await?;
    if let Some((id, state)) = existing {
        let code = if state == "retired" {
            "MEDIA_TYPE_RETIRED"
        } else {
            "MEDIA_TYPE_ALREADY_ADOPTED"
        };
        return Err(Fault::Rule(code, json!({"type_id":id})));
    }
    ensure_capacity(db, project).await?;
    let mut record = create(
        db,
        project,
        &json!({"title":title,"schema":starter_schema(starter,title)}),
        auth,
        Some(starter),
    )
    .await?;
    let definition = draft(db, &record).await?;
    adopt(db, &mut record, &definition, auth).await?;
    change_view(db, &record, auth).await
}

async fn change_retirement(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    mut record: Record,
    auth: &Admission,
) -> Result<Value, Fault> {
    use Method::*;
    match method {
        TypeRetire => {
            if record.body["state"] == "retired" {
                return Err(Fault::rule("MEDIA_TYPE_RETIRED"));
            }
            let live: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM checklist.media_records
                WHERE project_id=$1 AND family='media_round' AND type_id=$2 AND state IN ('draft','open'))")
                .bind(project).bind(record.id()).fetch_one(&mut *db).await?;
            if live {
                return Err(Fault::rule("MEDIA_ROUNDS_REMAIN"));
            }
            record.body["state"] = json!("retired");
            record.body["enabled"] = json!(false);
            if !auth.owner {
                record.body["retired_by"] = auth.actor();
            }
        }
        TypeRestore => {
            if record.body["state"] != "retired" {
                return Err(Fault::rule("MEDIA_TYPE_NOT_RETIRED"));
            }
            let adopted = record.body["adopted_revision_id"].is_string();
            if adopted {
                ensure_capacity(db, project).await?;
            }
            record.body["state"] = json!(if adopted { "adopted" } else { "draft" });
            record.body["enabled"] = json!(adopted);
            let mut history = array(&record.body["restorations"]).to_vec();
            history.push(auth.actor());
            record.body["restorations"] = json!(history);
        }
        _ => return Err(Error::InvalidInput.into()),
    }
    replace_head(db, &mut record).await?;
    Ok(change_fields(record.body, auth))
}

async fn create(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    starter: Option<&str>,
) -> Result<Record, Fault> {
    let title = text(&args["title"], 256)?;
    let mut record = new_record(
        TYPE,
        project,
        json!({"title":title,"state":"draft","enabled":false}),
        vec![],
        auth,
    );
    if let Some(starter) = starter {
        record.body["starter_id"] = json!(starter);
    }
    let definition = define(db, &record, args, None, auth).await?;
    record.body["draft_revision_id"] = json!(definition.id());
    record.append_reference(&definition)?;
    insert_record(db, &record, auth.proof).await?;
    Ok(record)
}

async fn define(
    db: &mut PgConnection,
    record: &Record,
    args: &Value,
    previous: Option<&Record>,
    auth: &Admission,
) -> Result<Record, Fault> {
    let mut schema = args
        .get("schema")
        .cloned()
        .or_else(|| previous.map(|r| r.body["schema"].clone()))
        .unwrap_or_else(
            || json!({"schema_version":1,"id":record.id(),"name":record.body["title"]}),
        );
    if !schema.is_object() {
        return Err(Fault::rule("INVALID_INPUT"));
    }
    if previous.is_none() {
        schema["id"] = json!(record.id());
    }
    if let Some(title) = args.get("title") {
        schema["name"] = json!(text(title, 256)?);
    }
    Definition::parse(&schema, record.id())?;
    let rubric = match args.get("rubric") {
        Some(value) => value
            .as_str()
            .filter(|s| s.len() <= 16_000)
            .ok_or_else(|| Fault::rule("INVALID_INPUT"))?,
        None => previous
            .and_then(|r| r.body["rubric"].as_str())
            .unwrap_or(""),
    };
    let checksum = signature(&json!({"schema":schema,"rubric":rubric}));
    let mut refs = vec![record.reference()];
    refs.extend(previous.map(Record::reference));
    let next = new_record(
        DEFINITION,
        record.project(),
        json!({"type_id":record.id(),
        "schema":schema,"rubric":rubric,"definition_signature":checksum}),
        refs,
        auth,
    );
    insert_record(db, &next, auth.proof).await?;
    Ok(next)
}

async fn adopt(
    db: &mut PgConnection,
    record: &mut Record,
    definition: &Record,
    auth: &Admission,
) -> Result<(), Fault> {
    let mut adoption = auth.actor();
    adoption["type_revision_id"] = json!(definition.id());
    adoption["adopted_at"] = adoption
        .as_object_mut()
        .and_then(|o| o.remove("at"))
        .ok_or(Error::Conflict)?;
    if let Some(proof) = auth.proof {
        adoption = json!({"type_revision_id":definition.id(),"owner":auth.principal,"origin":"human_ui",
            "adopted_at":adoption["adopted_at"],"owner_proof_id":proof});
    }
    let mut history = array(&record.body["adoptions"]).to_vec();
    history.push(adoption);
    record.body["adoptions"] = json!(history);
    record.body["adopted_revision_id"] = json!(definition.id());
    record.body["title"] = definition.body["schema"]["name"].clone();
    record.body["state"] = json!("adopted");
    record.body["enabled"] = json!(true);
    replace_head(db, record).await?;
    rounds::observe_type_adoption(db, record, definition, auth).await
}

pub(super) async fn draft(db: &mut PgConnection, record: &Record) -> Result<Record, Fault> {
    child(
        db,
        record.project(),
        DEFINITION,
        required(&record.body, "draft_revision_id")?,
        "type_id",
        record.id(),
    )
    .await
}

async fn observation(db: &mut PgConnection, record: &Record) -> Result<Value, Fault> {
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.media_records WHERE project_id=$1 AND family='media_review_context'
        AND details->>'kind' IN ('project_approval','instruction') ORDER BY storage_order")
        .bind(record.project()).fetch_all(db).await?;
    Ok(json!([record.body, sources]))
}

async fn change_view(
    db: &mut PgConnection,
    record: &Record,
    auth: &Admission,
) -> Result<Value, Fault> {
    let mut result = record.body.clone();
    let draft = draft(db, record).await?.body;
    result["observed_type_token"] =
        json!(auth.token("mt1", record.project(), &observation(db, record).await?));
    result["draft_revision"] = if auth.owner {
        draft
    } else {
        pick(&draft, &["id", "schema", "rubric"])
    };
    Ok(change_fields(result, auth))
}

fn change_fields(result: Value, auth: &Admission) -> Value {
    if auth.owner {
        result
    } else {
        pick(
            &result,
            &[
                "id",
                "project_id",
                "title",
                "state",
                "enabled",
                "revision",
                "starter_id",
                "draft_revision_id",
                "adopted_revision_id",
                "observed_type_token",
                "draft_revision",
            ],
        )
    }
}

pub(super) async fn get_view(
    db: &mut PgConnection,
    record: &Record,
    auth: &Admission,
) -> Result<Value, Fault> {
    if auth.owner {
        return change_view(db, record, auth).await;
    }
    let definition = current_type(db, record.project(), record).await?;
    Ok(
        json!({"id":record.id(),"project_id":record.project(),"title":record.body["title"],
        "revision":record.revision(),"type_revision_id":definition.id(),"schema":definition.body["schema"],"rubric":definition.body["rubric"]}),
    )
}

pub(super) async fn list(
    db: &mut PgConnection,
    project: &str,
    auth: &Admission,
    navigation: bool,
) -> Result<Value, Fault> {
    let bound = if navigation { 100 } else { MAX_ENABLED_TYPES };
    let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "{} WHERE project_id=$1 AND family='media_review_type' AND ($2 OR details->'enabled'='true'::jsonb)
        ORDER BY CASE WHEN $2 THEN storage_order ELSE 0 END,id LIMIT $3",select())))
        .bind(project).bind(navigation).bind(bound+1).fetch_all(&mut *db).await?;
    if rows.len() as i64 > bound {
        return Err(Fault::rule("CAPACITY_EXCEEDED"));
    }
    let mut values = Vec::new();
    for row in rows {
        let record = decode(db, TYPE, row).await?;
        values.push(if navigation {
            record.body
        } else {
            get_view(db, &record, auth).await?
        });
    }
    if navigation {
        let enabled: Vec<_> = values.iter().filter(|v| v["enabled"] == true).collect();
        return Ok(json!({"types":values,"enabled":enabled}));
    }
    Ok(json!({"types":values}))
}

async fn ensure_capacity(db: &mut PgConnection, project: &str) -> Result<(), Fault> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.media_records
        WHERE project_id=$1 AND family='media_review_type' AND details->'enabled'='true'::jsonb",
    )
    .bind(project)
    .fetch_one(db)
    .await?;
    if count >= MAX_ENABLED_TYPES {
        return Err(Fault::rule("CAPACITY_EXCEEDED"));
    }
    Ok(())
}
