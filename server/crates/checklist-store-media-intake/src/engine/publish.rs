mod execution;
use super::manifest::Manifest;
use super::staged;
use super::wire::{PublicationSelection, Selection, publication_selection, selections};
use super::{
    Admission, Fault, Record, array, capture, child, exact_revision, files, get, media, page,
    parts, rule, stored, write_round,
};
use checklist_domain::media_intake::{MAX_PAGE, Method};
use checklist_store_media_authoring::rounds::{ReadySet, ReadySetHash};
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;

mod coverage;
mod preview;

use coverage::{Coverage, check_intakes};
pub(super) use preview::preview;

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

pub(super) async fn apply(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    key: &ring::aead::LessSafeKey,
) -> Result<Value, Fault> {
    let (round, _) = write_round(db, project, &args["round_id"], auth, Method::Publish).await?;
    exact_revision(args, &round)?;
    let (observed, ready) = compact_round(db, &round, auth).await?;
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
    if media::project_context::ProjectContext::read(db, project)
        .await?
        .approval_required()
    {
        return Err(rule("MEDIA_PROJECT_CONTEXT_REQUIRED"));
    }
    let (definition, context) = parts(db, &round).await?;
    let context_token = basic_context_token(db, &round, auth).await?;
    let staged_window = staged::Window::new(key, auth, &round, &context_token);
    let selected =
        execution::selected(db, &round, args, auth, key, (&observed, &staged_window)).await?;
    let count = execution::selection_count(db, &round, &selected).await?;
    if ready.as_ref().is_some_and(|ready| count != ready.count) {
        return Err(rule("MEDIA_BASIS_CHANGED"));
    }
    let mut manifest = Manifest::new(&round, &definition, &context, count, auth);
    let manifest_id = manifest.id().to_owned();
    let mut publication = Publication {
        round: &round,
        definition: &definition,
        context: &context,
        auth,
        manifest_id: &manifest_id,
        ready_hash: ready.as_ref().map(|_| ReadySetHash::new()),
    };
    execution::publish(
        db,
        &mut publication,
        &mut manifest,
        selected,
        &staged_window,
        count,
    )
    .await?;
    if let Some((expected, actual)) = ready.zip(publication.ready_hash)
        && actual.finish()? != expected.digest
    {
        return Err(rule("MEDIA_BASIS_CHANGED"));
    }
    execution::finish(db, round, manifest, auth, count).await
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
        let (header, _) = compact_round(db, &round, auth).await?;
        if args["observed_context_token"] != header["observed_context_token"] {
            return Err(rule("MEDIA_CONTEXT_CHANGED"));
        }
        let token = &header["observed_context_token"];
        match publication_selection(value).map_err(rule)? {
            PublicationSelection::Staged { staged } => {
                let context = basic_context_token(db, &round, auth).await?;
                let window = staged::Window::new(key, auth, &round, &context);
                let state = window.open(&staged)?;
                if *token != state.observed {
                    return Err(rule("MEDIA_CONTEXT_CHANGED"));
                }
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
    ready_hash: Option<ReadySetHash>,
}

impl Publication<'_> {
    async fn publish_selected_item(
        &mut self,
        db: &mut PgConnection,
        entry: &Selection,
    ) -> Result<super::manifest::Member, Fault> {
        self.publish_item(db, &entry.item_id, Some(entry), None)
            .await?
            .ok_or_else(|| rule("MEDIA_BASIS_CHANGED"))
    }

    async fn publish_item(
        &mut self,
        db: &mut PgConnection,
        id: &str,
        requested: Option<&Selection>,
        commitment: Option<&mut Commitment>,
    ) -> Result<Option<super::manifest::Member>, Fault> {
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
        let (candidates, mut shape) = target_shape(
            db,
            &item,
            &old,
            self.definition,
            self.context,
            commitment.is_some(),
        )
        .await?;
        if shape["publication_ready"] != true {
            return Ok(None);
        }
        if requested.is_some_and(|requested| {
            shape["review_basis_signature"] != requested.review_basis_signature
        }) {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        if let Some(commitment) = commitment {
            commitment.append(&selection(&item, &old, &shape)?);
        }
        if let Some(hash) = &mut self.ready_hash {
            hash.push(item.id(), item.revision(), old.id(), old.revision())?;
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
        super::manifest::Member::new(&item, &target).map(Some)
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
) -> Result<(Value, Option<ReadySet>), Fault> {
    let (token, ready) = media::rounds::token_and_ready_set(db, round, auth).await?;
    Ok((round_header(round, &token), ready))
}

async fn basic_context_token(
    db: &mut PgConnection,
    round: &Record,
    auth: &Admission,
) -> Result<String, Fault> {
    let basis = media::rounds::token_basis(db, round).await?;
    Ok(media::rounds::context_token(auth, round, basis, None))
}

fn round_header(round: &Record, token: &str) -> Value {
    json!({"id":round.id(),"project_id":round.project(),"revision":round.revision(),
        "state":round.body["state"],"title":round.body["title"],"task_id":round.body["task_id"],
        "manifest_id":round.body["manifest_id"],"observed_context_token":token,
        "origin":round.body["origin"],"author":round.body["author"],"author_session_id":round.body["author_session_id"],
        "published_by":round.body["published_by"]})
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
    let etag = checklist_store_projects::resource_etag(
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
