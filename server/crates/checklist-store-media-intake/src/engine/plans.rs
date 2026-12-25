use super::{
    Admission, CHUNK, Fault, INTAKE, Method, PLAN, ROW, Record, array, author, capture, child,
    exact_revision, files, get, media, parts, record, rule, signature, stored, write_round,
};
use super::{
    mapping::{Input, Mapping, literal_rows, order_sources, resolve_rows},
    wire::row_ids,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

pub(super) async fn write(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    selected: Option<&files::SelectionRows>,
) -> Result<Record, Fault> {
    if method == Method::Preview {
        return preview(db, project, args, auth, selected).await;
    }
    let mut intake = get(db, project, INTAKE, &args["intake_id"]).await?;
    exact_revision(args, &intake)?;
    author(&intake, auth)?;
    let (round, _) = write_round(db, project, &intake.body["round_id"], auth, method).await?;
    let (definition, context) = parts(db, &round).await?;
    let mut rows = load_rows(db, &intake).await?;
    let schema = &definition.body["schema"];
    match method {
        Method::Revise => revise(db, &mut intake, args, &mut rows, schema, auth).await?,
        Method::Confirm => {
            if args["plan_id"] != intake.body["plan_id"]
                || args["plan_digest"] != summary(db, &intake).await?["digest"]
            {
                return Err(rule("MEDIA_PLAN_REQUIRED"));
            }
            validate_groups(&rows, schema)?;
            intake.body["confirmed_plan_id"] = intake.body["plan_id"].clone();
            intake.body["state"] = json!("capturing");
        }
        Method::Capture => {
            capture_chunk(
                db,
                &mut intake,
                args,
                (project, &round, &definition, &context),
                &mut rows,
                auth,
            )
            .await?;
        }
        _ => return Err(rule("INVALID_INPUT")),
    }
    media::replace_head(db, &mut intake).await?;
    Ok(intake)
}

async fn preview(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    selected: Option<&files::SelectionRows>,
) -> Result<Record, Fault> {
    let (round, _) = write_round(db, project, &args["round_id"], auth, Method::Preview).await?;
    let (definition, _) = parts(db, &round).await?;
    let schema = &definition.body["schema"];
    let input = Input::of(args).map_err(rule)?;
    let mapping = args
        .get("mapping")
        .cloned()
        .unwrap_or_else(|| input.default_mapping());
    let parsed = Mapping::parse(&mapping, input, schema).map_err(rule)?;
    let mut sources = if input == Input::SelectedFiles {
        let prepared = selected.ok_or_else(|| rule("MEDIA_CONTEXT_CHANGED"))?;
        prepared.checked_rows(db, &round, auth).await?
    } else {
        literal_rows(args, input).map_err(rule)?
    };
    order_sources(&mut sources, input);
    let mut intake = record(
        INTAKE,
        project,
        json!({"round_id":round.id(),"state":"preview","plan_revision":0,
        "chunk_ids":[]}),
        vec![round.reference(), definition.reference()],
        auth,
    );
    let mut bodies = Vec::new();
    for (order, source) in sources.into_iter().enumerate() {
        bodies.push(preview_row(project, source, &intake, &round, auth, order));
    }
    resolve_rows(&mut bodies, &parsed, schema, &[]).map_err(rule)?;
    intake.body["row_ids"] = json!(bodies.iter().map(|row| &row["id"]).collect::<Vec<_>>());
    freeze(db, &mut intake, &mut bodies, mapping, auth, true).await?;
    media::insert_record(db, &intake, auth.proof).await?;
    Ok(intake)
}

async fn revise(
    db: &mut PgConnection,
    intake: &mut Record,
    args: &Value,
    rows: &mut [Record],
    schema: &Value,
    auth: &Admission,
) -> Result<(), Fault> {
    let previous = summary(db, intake).await?;
    let mapping = args.get("mapping").unwrap_or(&previous["mapping"]).clone();
    let input: Input = serde_json::from_value(previous["mapping"]["input"].clone())
        .map_err(|_| rule("CANONICAL_RECORD_INVALID"))?;
    let parsed = Mapping::parse(&mapping, input, schema).map_err(rule)?;
    let mut bodies = rows.iter().map(|row| row.body.clone()).collect::<Vec<_>>();
    resolve_rows(&mut bodies, &parsed, schema, array(&args["resolutions"])).map_err(rule)?;
    freeze(db, intake, &mut bodies, mapping, auth, false).await
}

pub(super) async fn summary(db: &mut PgConnection, intake: &Record) -> Result<Value, Fault> {
    if let Some(info) = intake.body.get("plan_info") {
        if info["id"] != intake.body["plan_id"]
            || info["intake_id"] != intake.id()
            || info["plan_revision"] != intake.body["plan_revision"]
        {
            return Err(rule("CANONICAL_RECORD_INVALID"));
        }
        return Ok(info.clone());
    }
    // A moved plan can retain the original Swift envelope. Import can supply
    // the compact header to keep the normal paged read independent of the payload.
    let plan = child(db, intake, PLAN, &intake.body["plan_id"], "intake_id").await?;
    let mut header = json!({});
    for field in [
        "id",
        "revision",
        "intake_id",
        "plan_revision",
        "digest",
        "mapping",
    ] {
        header[field] = plan.body[field].clone();
    }
    Ok(header)
}

async fn freeze(
    db: &mut PgConnection,
    intake: &mut Record,
    rows: &mut [Value],
    mapping: Value,
    auth: &Admission,
    first: bool,
) -> Result<(), Fault> {
    let next = intake.body["plan_revision"]
        .as_i64()
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?
        + 1;
    let entries = frozen_entries(rows);
    let mut snapshot =
        json!({"intake_id":intake.id(),"plan_revision":next,"mapping":mapping,"rows":entries});
    let bytes = serde_json::to_vec(&snapshot).map_err(|_| rule("INVALID_INPUT"))?;
    if bytes.len() > 15 * 1024 * 1024 {
        return Err(rule("RESULT_TOO_LARGE"));
    }
    snapshot["digest"] = json!(signature(&snapshot));
    snapshot["round_id"] = intake.body["round_id"].clone();
    let mut refs = vec![intake.reference()];
    if intake.body["plan_id"].is_string() {
        refs.push(json!({"type":PLAN,"id":intake.body["plan_id"],"revision":1}));
    }
    refs.extend(rows.iter().map(|row| json!({"type":ROW,"id":row["id"]})));
    let plan = record(PLAN, intake.project(), snapshot, refs, auth);
    media::insert_record(db, &plan, auth.proof).await?;
    let project = intake.project().to_owned();
    for body in rows
        .iter_mut()
        .filter(|row| row["capture_state"] != "committed")
    {
        body["plan_id"] = json!(plan.id());
        body["mapping_revision"] = json!(next);
        body["capture_state"] = json!("uncommitted");
        body.as_object_mut().expect("row").remove("capture_error");
        body["record_references"] = json!([intake.reference(), plan.reference()]);
        let mut row = Record {
            family: ROW,
            body: std::mem::take(body),
        };
        if first {
            media::insert_record(db, &row, auth.proof).await?;
            if row.body["object_project_id"] == project && row.body["media_kind"].is_string() {
                media::targets::link_original(db, &row, &row.body).await?;
            }
        } else {
            media::replace_head(db, &mut row).await?;
        }
    }
    intake.body["plan_id"] = json!(plan.id());
    intake.body["plan_revision"] = json!(next);
    intake.body["plan_info"] = json!({"id":plan.id(),"revision":1,"plan_revision":next,
        "intake_id":intake.id(),"digest":plan.body["digest"],"mapping":mapping});
    intake
        .body
        .as_object_mut()
        .expect("intake")
        .remove("confirmed_plan_id");
    intake.append_reference(&plan)?;
    Ok(())
}

pub(super) async fn load_rows(
    db: &mut PgConnection,
    intake: &Record,
) -> Result<Vec<Record>, Fault> {
    let ids = intake.body["row_ids"]
        .as_array()
        .filter(|rows| rows.len() <= checklist_domain::media_intake::MAX_ROWS)
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?;
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        rows.push(scoped_row(db, intake, id).await?);
    }
    Ok(rows)
}

pub(super) async fn scoped_row(
    db: &mut PgConnection,
    intake: &Record,
    id: &Value,
) -> Result<Record, Fault> {
    let row = get(db, intake.project(), ROW, id).await?;
    let parent = &row.body["intake_id"];
    let matches = parent == intake.id()
        || parent.is_null()
            && array(&row.body["record_references"])
                .iter()
                .any(|reference| reference["type"] == INTAKE && reference["id"] == intake.id());
    if !matches {
        return Err(rule("NOT_FOUND"));
    }
    Ok(row)
}

fn validate_groups(rows: &[Record], schema: &Value) -> Result<(), Fault> {
    let max = schema["max_candidates"].as_u64().unwrap_or(8);
    let mut groups = BTreeMap::<&str, GroupRanks<'_>>::new();
    for row in rows {
        match stored(&row.body["disposition"])? {
            "skip" => continue,
            "include" => {}
            _ => return Err(rule("MEDIA_MAPPING_REQUIRED")),
        }
        let group = stored(&row.body["group_id"])?;
        let slot = stored(&row.body["slot_id"])?;
        let group = groups.entry(group).or_insert_with(|| GroupRanks {
            metadata: &row.body["metadata"],
            slot_counts: BTreeMap::new(),
            committed_ranks: BTreeMap::new(),
            committed_candidates: BTreeMap::new(),
        });
        let next = group.slot_counts.entry(slot).or_default();
        let rank = *next;
        *next += 1;
        if group.metadata != &row.body["metadata"] || *next > max {
            return Err(rule("MEDIA_MAPPING_REQUIRED"));
        }
        if row.body["capture_state"] == "committed" {
            let candidate = stored(&row.body["candidate_id"])?;
            // Resolutions may change uncommitted rows. They must leave each
            // already captured slot in the same immutable candidate.
            let same_rank = group
                .committed_candidates
                .insert(candidate, rank)
                .is_none_or(|prior| prior == rank);
            let same_candidate = group
                .committed_ranks
                .insert(rank, candidate)
                .is_none_or(|prior| prior == candidate);
            if !same_rank || !same_candidate {
                return Err(rule("MEDIA_MAPPING_REQUIRED"));
            }
        }
    }
    Ok(())
}

struct GroupRanks<'a> {
    metadata: &'a Value,
    slot_counts: BTreeMap<&'a str, u64>,
    committed_ranks: BTreeMap<u64, &'a str>,
    committed_candidates: BTreeMap<&'a str, u64>,
}

fn validate_selection(rows: &[Record], selected: &[&str]) -> Result<Vec<usize>, Fault> {
    let by_id: BTreeMap<_, _> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.body["disposition"] == "include")
        .map(|(i, row)| (row.id(), i))
        .collect();
    let indices = selected
        .iter()
        .map(|id| by_id.get(id).copied().ok_or_else(|| rule("INVALID_INPUT")))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(indices)
}

async fn capture_chunk(
    db: &mut PgConnection,
    intake: &mut Record,
    args: &Value,
    parts: (&str, &Record, &Record, &Record),
    rows: &mut [Record],
    auth: &Admission,
) -> Result<(), Fault> {
    let (project, round, definition, context) = parts;
    if args["plan_id"] != intake.body["plan_id"]
        || args["plan_id"] != intake.body["confirmed_plan_id"]
    {
        return Err(rule("MEDIA_PLAN_REQUIRED"));
    }
    let ids = row_ids(args).map_err(rule)?;
    let indices = validate_selection(rows, &ids)?;
    let (committed, failed) = capture::rows(
        db,
        capture::Scope {
            intake,
            round,
            definition,
            context,
            auth,
        },
        rows,
        indices,
    )
    .await?;
    let pending: Vec<_> = rows
        .iter()
        .filter(|r| r.body["disposition"] == "include" && r.body["capture_state"] != "committed")
        .map(Record::id)
        .collect();
    let mut references = vec![
        intake.reference(),
        json!({"type":PLAN,"id":intake.body["plan_id"],"revision":1}),
    ];
    references.extend(ids.iter().map(|id| json!({"type":ROW,"id":id})));
    let chunk = record(
        CHUNK,
        project,
        json!({"intake_id":intake.id(),"round_id":round.id(),
                "plan_id":intake.body["plan_id"],"selected_row_ids":ids,"committed_row_ids":committed,
                "failed_row_ids":failed,"uncommitted_row_ids":pending}),
        references,
        auth,
    );
    intake.body["state"] = json!(if pending.is_empty() {
        "captured"
    } else {
        "partial"
    });
    media::insert_record(db, &chunk, auth.proof).await?;
    intake.body["chunk_ids"]
        .as_array_mut()
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?
        .push(json!(chunk.id()));
    intake.append_reference(&chunk)?;
    Ok(())
}
fn preview_row(
    project: &str,
    source: Value,
    intake: &Record,
    round: &Record,
    auth: &Admission,
    order: usize,
) -> Value {
    let mut row = record(ROW, project, source, vec![intake.reference()], auth).body;
    let title = row["columns"]
        .get("title")
        .unwrap_or(&row["stem"])
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 2000)
        .unwrap_or("Untitled selected file");
    row["title"] = json!(title);
    row["group_id"] = row["columns"]["group"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|group| json!(group))
        .unwrap_or_else(|| row["id"].clone());
    if let Some(slot) = row["columns"]
        .get("slot")
        .filter(|s| s.as_str() != Some(""))
        .cloned()
    {
        row["slot_id"] = slot;
    }
    row["round_id"] = json!(round.id());
    row["intake_id"] = json!(intake.id());
    row["order"] = json!(order);
    row["capture_state"] = json!("uncommitted");
    row["disposition"] = json!(if row["status"] == "valid" {
        "include"
    } else {
        "unresolved"
    });
    row["import_command_id"] = json!(Uuid::new_v4());
    row
}
fn frozen_entries(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let mut entry = row.clone();
            for key in [
                "record_references",
                "revision",
                "author",
                "origin",
                "created_at",
                "author_session_id",
                "updated_at",
            ] {
                entry.as_object_mut().expect("row").remove(key);
            }
            entry
        })
        .collect::<Vec<_>>()
}
