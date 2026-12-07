//! Media intake and publication. The operation dispatcher and router mount belong to 3I.

mod capture;
mod files;
use checklist_store_media_inspection as inspect;
mod manifest;
mod mapping;
mod objects;
mod page;
mod plans;
mod publish;
mod staged;
mod wire;

pub use checklist_domain::media_intake::{METHODS, Method};
pub use checklist_store_media_authoring::Fault;
pub use checklist_store_media_authoring::manifest::manifest_member_page;
pub use files::SelectionRows;
#[cfg(feature = "media-intake-test-support")]
pub use files::{FileVerifier, MediaFile, MediaInspection, VerifiedText};
pub use objects::{
    ExampleRead, MediaObjects, OriginalGrant, OriginalRead, OriginalRelease, original_error,
    release_original,
};

use checklist_domain::media_intake::Rule;
use checklist_object_operations::versions;
use checklist_store_core::{Error, lock_project_work};
use checklist_store_media_authoring::{
    self as media, Admission, Record,
    canonical::{canonical, signature},
};
use checklist_store_projects::{ResourceView, resource_etag};
use ring::aead::LessSafeKey;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;
use wire::{entity, revision};

pub const INTAKE: &str = "media_intake";
const ROW: &str = "media_intake_row";
const PLAN: &str = "media_intake_plan";
const CHUNK: &str = "media_intake_chunk";

fn rule(code: Rule) -> Fault {
    Fault::Rule(code, json!({}))
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn stored(value: &Value) -> Result<&str, Fault> {
    value
        .as_str()
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))
}

async fn get(
    db: &mut PgConnection,
    project: &str,
    family: &'static str,
    arg: &Value,
) -> Result<Record, Fault> {
    media::get_record(db, project, family, entity(arg).map_err(rule)?).await
}

async fn child(
    db: &mut PgConnection,
    parent: &Record,
    family: &'static str,
    id: &Value,
    key: &str,
) -> Result<Record, Fault> {
    let record = get(db, parent.project(), family, id).await?;
    if record.body[key] != parent.id() {
        return Err(rule("NOT_FOUND"));
    }
    Ok(record)
}

fn exact_revision(args: &Value, record: &Record) -> Result<(), Fault> {
    if revision(args).map_err(rule)? != record.revision() {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":record.revision()}),
        ));
    }
    Ok(())
}

fn author(record: &Record, auth: &Admission) -> Result<(), Fault> {
    if !auth.owner && record.body["author"] != auth.principal {
        return Err(rule("FORBIDDEN"));
    }
    Ok(())
}

async fn write_round(
    db: &mut PgConnection,
    project: &str,
    id: &Value,
    auth: &Admission,
    publication: bool,
) -> Result<(Record, Record), Fault> {
    let round = get(db, project, media::ROUND, id).await?;
    require_visible(db, &round).await?;
    match round.body["state"].as_str() {
        Some("draft") => {}
        Some("open") if auth.owner || publication => {}
        Some("open") => return Err(rule("MEDIA_ROUND_NOT_DRAFT")),
        _ => return Err(rule("MEDIA_ROUND_CLOSED")),
    }
    let head = get(db, project, media::TYPE, &round.body["type_id"]).await?;
    if !array(&head.body["adoptions"])
        .iter()
        .any(|a| a["type_revision_id"] == round.body["type_revision_id"])
        || !auth.owner && (head.body["enabled"] != true || head.body["state"] == "retired")
    {
        return Err(rule("MEDIA_TYPE_NOT_ADOPTED"));
    }
    Ok((round, head))
}

async fn require_visible(db: &mut PgConnection, round: &Record) -> Result<(), Fault> {
    // These are the canonical deletion markers. 3Gc owns advancing them under the removal fence.
    let removing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.storage_jobs
          WHERE project_id=$1 AND media_round_id=$2 AND cause='media_round_delete'
            AND state NOT IN ('failed','canceled'))",
    )
    .bind(round.project())
    .bind(round.id())
    .fetch_one(db)
    .await?;
    if removing {
        return Err(rule("NOT_FOUND"));
    }
    Ok(())
}

async fn parts(db: &mut PgConnection, round: &Record) -> Result<(Record, Record), Fault> {
    let definition = get(
        db,
        round.project(),
        media::DEFINITION,
        &round.body["type_revision_id"],
    )
    .await?;
    let context = child(
        db,
        round,
        media::CONTEXT,
        &round.body["context_id"],
        "round_id",
    )
    .await?;
    if definition.body["type_id"] != round.body["type_id"]
        || context.body["type_revision_id"] != definition.id()
        || context.body["kind"] != "snapshot"
    {
        return Err(rule("CANONICAL_RECORD_INVALID"));
    }
    Ok((definition, context))
}

fn record(
    family: &'static str,
    project: &str,
    mut body: Value,
    references: Vec<Value>,
    auth: &Admission,
) -> Record {
    body["id"] = json!(Uuid::new_v4());
    body["revision"] = json!(1);
    body["project_id"] = json!(project);
    body["origin"] = json!(if auth.owner { "human_ui" } else { "agent" });
    body["author"] = json!(auth.principal);
    body["author_session_id"] = json!(if auth.owner { "human" } else { &auth.issuer });
    body["created_at"] = json!(
        time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .expect("UTC time")
    );
    body["record_references"] = json!(references);
    Record { family, body }
}

pub fn validate(method: Method, args: &Value) -> Result<(), Fault> {
    wire::validate(method, args).map_err(rule)
}

pub fn selected_files(method: Method, args: &Value) -> Result<bool, Fault> {
    Ok(method == Method::Preview
        && mapping::Input::of(args).map_err(rule)? == mapping::Input::SelectedFiles)
}

pub fn validate_sources(sources: &Value) -> Result<(), Fault> {
    files::validate_sources(sources)
}

pub async fn inspect_selection(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<SelectionRows, Fault> {
    let (round, _) = write_round(db, project, &args["round_id"], auth, false).await?;
    files::inspect(db, &round, &args["sources"], auth).await
}

pub struct ValidatedOriginalRead<'a> {
    input: &'a OriginalRead,
    seconds: u64,
}

pub fn validate_original_read(input: &OriginalRead) -> Result<ValidatedOriginalRead<'_>, Fault> {
    Ok(ValidatedOriginalRead {
        input,
        seconds: input.seconds()?,
    })
}

pub async fn original_read(
    db: &mut PgConnection,
    auth: &Admission,
    request: ValidatedOriginalRead<'_>,
    objects: &MediaObjects,
) -> Result<Value, Fault> {
    if !auth.owner {
        return Err(rule("FORBIDDEN"));
    }
    let ValidatedOriginalRead { input, seconds } = request;
    let project = &input.project_id;
    lock_project_work(db, project).await?;
    let round = get(db, project, media::ROUND, &json!(input.round_id)).await?;
    require_visible(db, &round).await?;
    let item = child(db, &round, media::ITEM, &json!(input.item_id), "round_id").await?;
    let (target, _) = media::reads::selected_target(db, &round, &item).await?;
    if target.id() != input.target_id {
        return Err(rule("MEDIA_BASIS_CHANGED"));
    }
    let candidates = media::targets::target_candidates(db, &item, &target).await?;
    let reference = input.reference_id.to_string();
    let slot = media::reads::managed_slots(&candidates)
        .find(|slot| slot["object_id"] == reference)
        .ok_or_else(|| rule("ORIGINAL_CLEANED"))?;
    versions::lock_ticket(db, project, slot["object_ticket_id"].as_str())
        .await
        .map_err(original_error)?;
    let original = media::reads::managed_original(db, &target, slot)
        .await?
        .ok_or_else(|| rule("ORIGINAL_CLEANED"))?;
    let grant = OriginalGrant {
        project,
        target: target.id(),
        seconds,
        example: None,
    };
    objects.grant_original(db, auth, original, grant).await
}

pub async fn read(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    cursor_key: &LessSafeKey,
) -> Result<ResourceView, Fault> {
    let (data, etag) = match method {
        Method::Get => {
            let intake = get(db, project, INTAKE, &args["intake_id"]).await?;
            author(&intake, auth)?;
            let round = get(db, project, media::ROUND, &intake.body["round_id"]).await?;
            require_visible(db, &round).await?;
            let data = page::intake(db, &intake, args, auth, cursor_key).await?;
            (data, intake_etag(auth, project, &intake)?)
        }
        Method::PublicationPreview if auth.owner => (
            publish::preview(db, project, args, auth, cursor_key).await?,
            String::new(),
        ),
        _ => return Err(rule("FORBIDDEN")),
    };
    Ok(ResourceView { data, etag })
}

pub async fn prepare_admission(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    key: &LessSafeKey,
) -> Result<Option<Value>, Fault> {
    publish::prepare_admission(db, project, args, auth, key).await
}

pub struct IntakeWrite<'a> {
    pub method: Method,
    pub project: &'a str,
    pub args: &'a Value,
    pub auth: &'a Admission,
    pub cursor_key: &'a LessSafeKey,
    pub selected: Option<&'a SelectionRows>,
}

pub async fn apply(db: &mut PgConnection, request: IntakeWrite<'_>) -> Result<Value, Fault> {
    let IntakeWrite {
        method,
        project,
        args,
        auth,
        cursor_key,
        selected,
    } = request;
    validate(method, args)?;
    lock_project_work(db, project).await?;
    let policy: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('archived',archived,'agent_rule_changes',agent_rule_changes)
           FROM checklist.projects WHERE id=$1 FOR NO KEY UPDATE",
    )
    .bind(project)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    if policy["archived"] == true {
        return Err(rule("PROJECT_ARCHIVED"));
    }
    if method == Method::Publish {
        if !auth.owner && policy["agent_rule_changes"] == "owner_only" {
            return Err(rule("HUMAN_CHANNEL_REQUIRED"));
        }
        return publish::apply(db, project, args, auth, cursor_key).await;
    }
    if let Some(tag) = args.get("if_match") {
        let intake = get(db, project, INTAKE, &args["intake_id"]).await?;
        author(&intake, auth)?;
        exact_revision(args, &intake)?;
        let current = intake_etag(auth, project, &intake)?;
        if tag.as_str() != Some(&current) {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":intake.revision()}),
            ));
        }
    }
    let intake = plans::write(db, method, project, args, auth, selected).await?;
    page::intake(db, &intake, &json!({}), auth, cursor_key).await
}

// Only a complete, cursorless GET emits this validator. Its projection is
// identical for every limit that fits, and intake mutations advance the head.
fn intake_etag(auth: &Admission, project: &str, intake: &Record) -> Result<String, Error> {
    resource_etag(
        &auth.binding,
        Method::Get.name(),
        Some(project),
        &json!({"intake_id":intake.id()}),
        &json!({"revision":intake.revision()}),
        Some("media-intake:complete:v2"),
    )
}
