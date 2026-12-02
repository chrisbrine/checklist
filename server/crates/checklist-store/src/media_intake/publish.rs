use super::manifest::Manifest;
use super::staged;
use super::wire::{
    PublicationSelection, Selection, page_limit, publication_selection, selection_entries,
    selections,
};
use super::{
    Admission, Fault, INTAKE, Record, array, capture, child, exact_revision, files, get, media,
    page, parts, plans, require_visible, rule, stored, write_round,
};
use checklist_domain::media_intake::MAX_PAGE;
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

#[derive(Deserialize, Serialize)]
struct Window {
    ceiling: i64,
    after: Option<i64>,
    commitment: Commitment,
    issued_at: i64,
}

// Ordered publication tuples can be reviewed a page at a time and admitted
// under the ordinary command frame. The digest covers the exact item IDs,
// revisions, target IDs and prospective review bases shown to the caller.
#[derive(Deserialize, Serialize)]
struct Commitment {
    item_count: u64,
    chain: [u8; 32],
}

impl Commitment {
    fn new() -> Self {
        Self {
            item_count: 0,
            chain: digest::digest(&digest::SHA256, b"checklist.media.publication.selection.v1")
                .as_ref()
                .try_into()
                .expect("SHA-256 width"),
        }
    }

    fn append(&mut self, item: &Selection) {
        let mut frame = Vec::new();
        frame.extend_from_slice(&self.chain);
        for value in [
            item.item_id.as_str(),
            &item.expected_revision.to_string(),
            item.target_id.as_str(),
            item.review_basis_signature.as_str(),
        ] {
            checklist_domain::media_authoring::atom(&mut frame, value);
        }
        self.chain = digest::digest(&digest::SHA256, &frame)
            .as_ref()
            .try_into()
            .expect("SHA-256 width");
        self.item_count += 1;
    }

    fn digest(&self) -> String {
        use std::fmt::Write as _;
        let mut hex = String::with_capacity(64);
        for byte in self.chain {
            write!(&mut hex, "{byte:02x}").expect("write to string");
        }
        hex
    }
}

pub(super) async fn preview(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    key: &ring::aead::LessSafeKey,
) -> Result<Value, Fault> {
    let round = get(db, project, media::ROUND, &args["round_id"]).await?;
    require_visible(db, &round).await?;
    let header = compact_round(db, &round, auth).await?;
    if args.get("selection_items").is_some() {
        let items = selection_entries(&args["selection_items"]).map_err(rule)?;
        if items
            .windows(2)
            .any(|pair| pair[0].item_id >= pair[1].item_id)
        {
            return Err(rule("INVALID_INPUT"));
        }
        let window = staged::Window::new(key, auth, &round, &header["observed_context_token"]);
        let staged = window
            .append(db, args["selection_cursor"].as_str(), items)
            .await?;
        return Ok(json!({"round":header,"selection":{"staged":staged}}));
    }
    let (definition, context) = parts(db, &round).await?;
    let limit = page_limit(args).map_err(rule)?;
    let scope = json!([
        "publication-v2",
        auth.binding,
        round.id(),
        round.revision(),
        header["observed_context_token"],
        limit,
    ]);
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let mut window: Window = if let Some(cursor) = args["cursor"].as_str() {
        let window: Window = page::open(key, &scope, cursor)?;
        if !(now - page::MAX_CURSOR_AGE..=now).contains(&window.issued_at) {
            return Err(rule("CURSOR_RESET"));
        }
        window
    } else {
        Window {
            ceiling: ceiling(db, &round).await?,
            after: None,
            commitment: Commitment::new(),
            issued_at: now,
        }
    };
    let after: String = if let Some(position) = window.after {
        sqlx::query_scalar(
            "SELECT id::text FROM checklist.media_records
             WHERE project_id=$1 AND round_id=$2 AND family='media_item' AND storage_order=$3",
        )
        .bind(project)
        .bind(round.id())
        .bind(position)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| rule("CURSOR_RESET"))?
    } else {
        String::new()
    };
    let ids = item_ids(db, &round, window.ceiling, &after, limit + 1).await?;
    let has_more = ids.len() > limit;
    let mut items = Vec::new();
    for (id, position) in ids.into_iter().take(limit) {
        let item = child(db, &round, media::ITEM, &json!(id), "round_id").await?;
        let target = draft_target(db, &item).await?;
        let (_, shape) = target_shape(db, &item, &target, &definition, &context, true).await?;
        let selection = selection(&item, &target, &shape)?;
        window.commitment.append(&selection);
        window.after = Some(position);
        items.push(json!({
            "item_id":selection.item_id,"target_id":selection.target_id,
            "expected_revision":selection.expected_revision,
            "review_basis_signature":selection.review_basis_signature,
            "publication_ready":shape["publication_ready"],"title":shape["title"]
        }));
    }
    let (next, selection) = if has_more {
        (json!(page::seal(key, &scope, &window)?), Value::Null)
    } else if window.commitment.item_count > 0 {
        (
            Value::Null,
            json!({"item_count":window.commitment.item_count,"digest":window.commitment.digest(),
                "window":page::seal(key, &complete_scope(auth, &round, &header["observed_context_token"]), window.ceiling)?}),
        )
    } else {
        (Value::Null, Value::Null)
    };
    Ok(
        json!({"round":header,"items":items,"has_more":has_more,"next_cursor":next,"selection":selection}),
    )
}

pub(super) async fn apply(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    policy: &Value,
    key: &ring::aead::LessSafeKey,
) -> Result<Value, Fault> {
    let (mut round, _) = write_round(db, project, &args["round_id"], auth, true).await?;
    exact_revision(args, &round)?;
    let observed = compact_round(db, &round, auth).await?;
    if args["observed_context_token"] != observed["observed_context_token"] {
        return Err(rule("MEDIA_CONTEXT_CHANGED"));
    }
    if let Some(tag) = args.get("if_match") {
        check_round_tag(db, project, &round, auth, tag).await?;
    }
    // Exact signed reconciliation comes before refreshing the preview.
    if !array(&round.body["attention_ids"]).is_empty() {
        return Err(rule("MEDIA_CONTEXT_ATTENTION"));
    }
    require_project_context(db, project, policy).await?;
    let (definition, context) = parts(db, &round).await?;
    let staged_window = staged::Window::new(key, auth, &round, &observed["observed_context_token"]);
    let selected = if let Some(value) = args.get("selection") {
        match publication_selection(value).map_err(rule)? {
            PublicationSelection::Complete {
                item_count,
                digest,
                window,
            } => {
                let ceiling = match window {
                    Some(token) => {
                        page::unseal(
                            key,
                            &complete_scope(auth, &round, &observed["observed_context_token"]),
                            &token,
                        )?
                        .0
                    }
                    None => ceiling(db, &round).await?,
                };
                Selected::Complete {
                    item_count,
                    digest,
                    ceiling,
                }
            }
            PublicationSelection::Staged { staged } => {
                Selected::Staged(staged_window.admitted(&staged)?)
            }
        }
    } else {
        let mut requested = selections(args).map_err(rule)?;
        requested.sort_unstable_by(|a, b| a.item_id.cmp(&b.item_id));
        Selected::Explicit(requested)
    };
    let count = match &selected {
        Selected::Explicit(requested) => {
            let ids = requested.iter().map(|item| item.item_id.as_str()).collect();
            check_intakes(db, &round, Coverage::Explicit(&ids)).await?;
            requested.len() as u64
        }
        Selected::Complete {
            item_count,
            ceiling,
            ..
        } => {
            check_intakes(db, &round, Coverage::Window(*ceiling)).await?;
            *item_count
        }
        Selected::Staged(state) => state.item_count,
    };
    let mut manifest = Manifest::new(&round, &definition, &context, count, auth);
    let manifest_id = manifest.id().to_owned();
    let publication = Publication {
        round: &round,
        definition: &definition,
        context: &context,
        auth,
        manifest_id: &manifest_id,
    };
    match selected {
        Selected::Explicit(requested) => {
            for entry in requested {
                let member = publication
                    .publish_item(db, &entry.item_id, Some(&entry), None)
                    .await?;
                manifest.push(db, member, auth).await?;
            }
        }
        Selected::Complete {
            item_count,
            digest,
            ceiling,
        } => {
            let mut after = String::new();
            let mut commitment = Commitment::new();
            loop {
                let ids = item_ids(db, &round, ceiling, &after, MAX_PAGE).await?;
                if ids.is_empty() {
                    break;
                }
                for (id, _) in ids {
                    if commitment.item_count == item_count {
                        return Err(rule("MEDIA_BASIS_CHANGED"));
                    }
                    let member = publication
                        .publish_item(db, &id, None, Some(&mut commitment))
                        .await?;
                    manifest.push(db, member, auth).await?;
                    after = id;
                }
            }
            if commitment.item_count != item_count || commitment.digest() != digest {
                return Err(rule("MEDIA_BASIS_CHANGED"));
            }
        }
        Selected::Staged(state) => {
            let mut published = 0;
            for ordinal in 0..state.pages {
                for entry in staged_window.load(db, &state, ordinal).await? {
                    let member = publication
                        .publish_item(db, &entry.item_id, Some(&entry), None)
                        .await?;
                    manifest.push(db, member, auth).await?;
                    published += 1;
                }
            }
            if published != count {
                return Err(rule("CANONICAL_RECORD_INVALID"));
            }
            check_intakes(db, &round, Coverage::Manifest(&manifest_id)).await?;
        }
    }
    let manifest = manifest.finish(db, auth).await?;
    round.body["manifest_id"] = json!(manifest.id());
    round.body["state"] = json!("open");
    if !auth.owner {
        round.body["published_by"] = json!({"actor":auth.principal,"actor_kind":"agent",
            "session_id":auth.issuer,"origin":"agent_mcp"});
    }
    round.append_reference(&manifest)?;
    media::replace_head(db, &mut round).await?;
    let mut result = compact_round(db, &round, auth).await?;
    result["manifest"] =
        json!({"id":manifest.id(),"digest":manifest.body["digest"],"item_count":count});
    Ok(result)
}

enum Selected {
    Explicit(Vec<Selection>),
    Complete {
        item_count: u64,
        digest: String,
        ceiling: i64,
    },
    Staged(staged::Staged),
}

enum Coverage<'a> {
    Explicit(&'a BTreeSet<&'a str>),
    Window(i64),
    Manifest(&'a str),
}

fn complete_scope(auth: &Admission, round: &Record, token: &Value) -> Value {
    json!([
        "publication-selection-v1",
        auth.binding,
        round.id(),
        round.revision(),
        token
    ])
}

pub(super) async fn prepare_admission(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    key: &ring::aead::LessSafeKey,
) -> Result<Option<Value>, Fault> {
    if let Some(value) = args.get("selection") {
        let round = get(db, project, media::ROUND, &args["round_id"]).await?;
        exact_revision(args, &round)?;
        let header = compact_round(db, &round, auth).await?;
        if args["observed_context_token"] != header["observed_context_token"] {
            return Err(rule("MEDIA_CONTEXT_CHANGED"));
        }
        let token = &header["observed_context_token"];
        match publication_selection(value).map_err(rule)? {
            PublicationSelection::Staged { staged } => {
                let window = staged::Window::new(key, auth, &round, token);
                let state = window.open(&staged)?;
                return Ok(Some(window.admission(db, &state).await?));
            }
            PublicationSelection::Complete {
                window: Some(window),
                ..
            } => {
                page::open::<i64>(key, &complete_scope(auth, &round, token), &window)?;
            }
            PublicationSelection::Complete { window: None, .. } => {}
        }
    }
    Ok(None)
}

struct Publication<'a> {
    round: &'a Record,
    definition: &'a Record,
    context: &'a Record,
    auth: &'a Admission,
    manifest_id: &'a str,
}

impl Publication<'_> {
    async fn publish_item(
        &self,
        db: &mut PgConnection,
        id: &str,
        requested: Option<&Selection>,
        commitment: Option<&mut Commitment>,
    ) -> Result<super::manifest::Member, Fault> {
        let mut item = child(db, self.round, media::ITEM, &json!(id), "round_id").await?;
        if requested.is_some_and(|requested| {
            item.revision() != requested.expected_revision
                || item.body["draft_target_id"] != requested.target_id
        }) {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":item.revision()}),
            ));
        }
        let old = draft_target(db, &item).await?;
        let (candidates, mut shape) =
            target_shape(db, &item, &old, self.definition, self.context, false).await?;
        if shape["publication_ready"] != true
            || requested.is_some_and(|requested| {
                shape["review_basis_signature"] != requested.review_basis_signature
            })
        {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        if let Some(commitment) = commitment {
            commitment.append(&selection(&item, &old, &shape)?);
        }
        files::check_target(db, self.round, &old, &capture::slots(&candidates)).await?;
        shape["published_from_target_id"] = json!(old.id());
        shape["manifest_id"] = json!(self.manifest_id);
        let target =
            capture::save_target(db, &item, shape, &candidates, Some(&old), self.auth).await?;
        // Previously published targets retain an independent original reference.
        if !old.body["published_from_target_id"].is_string() {
            files::release(db, &old).await?;
        }
        item.body["draft_target_id"] = json!(target.id());
        item.append_reference(&target)?;
        media::replace_head(db, &mut item).await?;
        super::manifest::Member::new(&item, &target)
    }
}

fn selection(item: &Record, target: &Record, shape: &Value) -> Result<Selection, Fault> {
    Ok(Selection {
        item_id: item.id().into(),
        target_id: target.id().into(),
        expected_revision: item.revision(),
        review_basis_signature: stored(&shape["review_basis_signature"])?.into(),
    })
}

async fn ceiling(db: &mut PgConnection, round: &Record) -> Result<i64, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(max(storage_order),0) FROM checklist.media_records
         WHERE project_id=$1 AND round_id=$2 AND family='media_item'",
    )
    .bind(round.project())
    .bind(round.id())
    .fetch_one(db)
    .await?)
}

async fn item_ids(
    db: &mut PgConnection,
    round: &Record,
    ceiling: i64,
    after: &str,
    limit: usize,
) -> Result<Vec<(String, i64)>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text, storage_order FROM checklist.media_records WHERE project_id=$1 AND round_id=$2
           AND family='media_item' AND id COLLATE \"C\" > $3 AND storage_order <= $4
           AND state IS DISTINCT FROM 'deleting' AND state IS DISTINCT FROM 'deleted'
           AND state IS DISTINCT FROM 'tombstone' ORDER BY id COLLATE \"C\" LIMIT $5",
    ).bind(round.project()).bind(round.id()).bind(after).bind(ceiling).bind(limit as i64)
        .fetch_all(db).await?)
}

async fn compact_round(
    db: &mut PgConnection,
    round: &Record,
    auth: &Admission,
) -> Result<Value, Fault> {
    let token = media::rounds::token(db, round, auth).await?;
    Ok(
        json!({"id":round.id(),"project_id":round.project(),"revision":round.revision(),
        "state":round.body["state"],"title":round.body["title"],"task_id":round.body["task_id"],
        "manifest_id":round.body["manifest_id"],"observed_context_token":token,
        "origin":round.body["origin"],"author":round.body["author"],"author_session_id":round.body["author_session_id"],
        "published_by":round.body["published_by"]}),
    )
}

async fn check_round_tag(
    db: &mut PgConnection,
    project: &str,
    round: &Record,
    auth: &Admission,
    tag: &Value,
) -> Result<(), Fault> {
    let method = if auth.owner {
        media::Method::RoundHeader
    } else {
        media::Method::RoundGet
    };
    let query = json!({"round_id":round.id()});
    let mut access = media::lists::PageAccess {
        auth,
        snapshots: media::lists::SnapshotStorage::Inline,
    };
    let observed = media::reads::read(db, method, project, &query, &mut access).await?;
    let etag = crate::projects::resource_etag(
        &auth.binding,
        method.name(),
        Some(project),
        &query,
        &observed,
        Some("media:v1"),
    )?;
    if tag.as_str() != Some(&etag) {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":round.revision()}),
        ));
    }
    Ok(())
}

async fn draft_target(db: &mut PgConnection, item: &Record) -> Result<Record, Fault> {
    child(
        db,
        item,
        media::TARGET,
        &item.body["draft_target_id"],
        "item_id",
    )
    .await
}

async fn target_shape(
    db: &mut PgConnection,
    item: &Record,
    target: &Record,
    definition: &Record,
    context: &Record,
    historical: bool,
) -> Result<(Vec<Record>, Value), Fault> {
    let candidates = capture::target_candidates(db, item, target).await?;
    let context_signature = capture::effective_signature(db, context, item.id()).await?;
    let input = media::ShapeInput {
        item_id: item.id(),
        title: stored(&target.body["title"])?,
        metadata: &target.body["metadata"],
        candidates: &candidates,
        definition,
        context,
        context_signature: &context_signature,
        references: &target.body["material_references"],
    };
    let shape = if historical {
        media::target_preview(input)
    } else {
        media::target_shape(input)
    }?;
    Ok((candidates, shape))
}

async fn require_project_context(
    db: &mut PgConnection,
    project: &str,
    policy: &Value,
) -> Result<(), Fault> {
    let global_pin = array(&policy["pinned_decisions"]).iter().any(|pin| {
        pin["origin"] == "human_ui"
            && array(&pin["task_kinds"]).is_empty()
            && array(&pin["tag_ids"]).is_empty()
    });
    if !global_pin && policy["brief"].as_str().unwrap_or_default().is_empty() {
        return Ok(());
    }
    let approved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.media_records WHERE project_id=$1
         AND family='media_review_context' AND details->>'kind'='project_approval')",
    )
    .bind(project)
    .fetch_one(db)
    .await?;
    if !approved {
        return Err(rule("MEDIA_PROJECT_CONTEXT_REQUIRED"));
    }
    Ok(())
}

async fn check_intakes(
    db: &mut PgConnection,
    round: &Record,
    selection: Coverage<'_>,
) -> Result<(), Fault> {
    let mut after = String::new();
    loop {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.media_records WHERE project_id=$1 AND family='media_intake'
             AND round_id=$2 AND id>$3 ORDER BY id LIMIT $4",
        ).bind(round.project()).bind(round.id()).bind(&after).bind(MAX_PAGE as i64)
            .fetch_all(&mut *db).await?;
        if ids.is_empty() {
            return Ok(());
        }
        for id in ids {
            let intake = media::get_record(db, round.project(), INTAKE, &id).await?;
            if !intake.body["plan_id"].is_string()
                || intake.body["confirmed_plan_id"] != intake.body["plan_id"]
            {
                return Err(rule("MEDIA_PLAN_REQUIRED"));
            }
            for page in array(&intake.body["row_ids"]).chunks(MAX_PAGE) {
                let mut included = BTreeSet::new();
                for id in page {
                    let row = plans::scoped_row(db, &intake, id).await?;
                    if row.body["disposition"] == "skip" {
                        continue;
                    }
                    if row.body["disposition"] != "include"
                        || row.body["capture_state"] != "committed"
                    {
                        return Err(rule("MEDIA_CAPTURE_REQUIRED"));
                    }
                    included.insert(
                        row.body["item_id"]
                            .as_str()
                            .ok_or_else(|| rule("MEDIA_CAPTURE_REQUIRED"))?
                            .to_owned(),
                    );
                }
                if included.is_empty() {
                    continue;
                }
                if let Coverage::Explicit(selection) = selection {
                    if included.iter().any(|id| !selection.contains(id.as_str())) {
                        return Err(rule("MEDIA_CAPTURE_REQUIRED"));
                    }
                    continue;
                }
                let included: Vec<_> = included.into_iter().collect();
                let (ceiling, manifest) = match selection {
                    Coverage::Window(ceiling) => (Some(ceiling), None),
                    Coverage::Manifest(manifest) => (None, Some(manifest)),
                    Coverage::Explicit(_) => unreachable!("explicit coverage handled"),
                };
                let found: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM checklist.media_records i
                     WHERE i.project_id=$1 AND i.round_id=$2 AND i.family='media_item' AND i.id=ANY($3::text[])
                       AND i.state IS DISTINCT FROM 'deleting' AND i.state IS DISTINCT FROM 'deleted'
                       AND i.state IS DISTINCT FROM 'tombstone'
                       AND ($4::bigint IS NULL OR i.storage_order <= $4)
                       AND ($5::text IS NULL OR EXISTS (
                           SELECT FROM checklist.media_records t
                           WHERE t.project_id=i.project_id AND t.round_id=i.round_id
                             AND t.family='media_item_target' AND t.item_id=i.id
                             AND t.id=i.details->>'draft_target_id' AND t.details->>'manifest_id'=$5))",
                ).bind(round.project()).bind(round.id()).bind(&included).bind(ceiling).bind(manifest)
                    .fetch_one(&mut *db).await?;
                if found != included.len() as i64 {
                    return Err(rule("MEDIA_CAPTURE_REQUIRED"));
                }
            }
            after = id;
        }
    }
}
