//! Transactional media authoring and project-scoped projections.

pub mod canonical {
    pub(super) use checklist_domain::media_authoring::canonical::manifest_basis;
    pub use checklist_domain::media_authoring::canonical::{ManifestDigest, canonical, signature};
}
pub mod lists;
pub mod manifest;
pub mod project_context;
pub mod reads;
mod records;
pub mod rounds;
mod schema;
mod starters;
pub mod targets;
mod types;

pub use records::{Record, get_record, insert_record, replace_head};
pub use targets::{ShapeInput, build_manifest, target_preview, target_shape};

use self::{canonical::canonical, schema::ShapeError};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::media_authoring::ROUND_STATES as STATES;
use checklist_store_core::{AuthError, Error, lock_project_work};
use checklist_store_projects::resource_etag;
use ring::hmac;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub const TYPE: &str = "media_review_type";
pub const DEFINITION: &str = "media_review_type_revision";
pub const ROUND: &str = "media_round";
pub const CONTEXT: &str = "media_review_context";
pub const ATTENTION: &str = "media_context_attention";
pub const ITEM: &str = "media_item";
pub const CANDIDATE: &str = "media_candidate";
pub const TARGET: &str = "media_item_target";
pub const MANIFEST: &str = "media_round_manifest";
pub const SUGGESTION: &str = "media_suggestion";

macro_rules! media_methods {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Method {
            $($variant),+
        }

        pub const METHODS: &[Method] = &[$(Method::$variant),+];

        impl Method {
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),+
                }
            }
        }
    };
}

media_methods! {
    TypeCreate => "media_type_create",
    TypeRevise => "media_type_revise",
    TypeAdopt => "media_type_adopt",
    TypeAdoptStarter => "media_type_adopt_starter",
    TypeRetire => "media_type_retire",
    TypeRestore => "media_type_restore",
    RoundCreate => "media_round_create",
    RoundLinkTask => "media_round_link_task",
    RoundCancel => "media_round_cancel",
    RoundArchive => "media_round_archive",
    ItemCreate => "media_item_create",
    ItemUpdate => "media_item_update",
    ItemLinkTask => "media_item_link_task",
    TypeGet => "media_type_get",
    TypeList => "media_type_list",
    Navigation => "media_navigation",
    RoundGet => "media_round_get",
    RoundList => "media_round_list",
    RoundHeader => "media_round_header",
    RoundPage => "media_round_page",
    ItemGet => "media_item_get",
    ItemPage => "media_item_page",
    ItemCounts => "media_item_counts",
    BulkSelection => "media_bulk_selection",
}

use Method::*;

impl Method {
    pub fn operation(name: &str) -> Option<Self> {
        match name {
            "media_type_adopt" => Some(Self::TypeAdopt),
            "media_type_retire" => Some(Self::TypeRetire),
            _ => None,
        }
    }

    pub fn read(self) -> bool {
        matches!(
            self,
            TypeGet
                | TypeList
                | Navigation
                | RoundList
                | RoundGet
                | RoundHeader
                | RoundPage
                | ItemGet
                | ItemPage
                | ItemCounts
                | BulkSelection
        )
    }

    pub fn worker(self) -> bool {
        !matches!(
            self,
            ItemCreate
                | ItemUpdate
                | Navigation
                | RoundHeader
                | RoundPage
                | ItemGet
                | ItemPage
                | ItemCounts
                | BulkSelection
        )
    }

    pub fn owner(self) -> bool {
        !matches!(self, RoundList | RoundGet)
    }

    fn fields(self) -> &'static [&'static str] {
        match self {
            TypeList | Navigation => &[],
            TypeGet => &["type_id"],
            TypeCreate => &["title", "schema", "rubric"],
            TypeRevise => &["type_id", "expected_revision", "title", "schema", "rubric"],
            TypeAdopt => &[
                "type_id",
                "expected_revision",
                "type_revision_id",
                "observed_type_token",
            ],
            TypeAdoptStarter => &["starter", "expected_revision", "title"],
            TypeRetire | TypeRestore => &["type_id", "expected_revision"],
            RoundCreate => &["type_id", "title", "task_id"],
            RoundLinkTask => &["round_id", "expected_revision", "task_id"],
            RoundCancel => &["round_id", "expected_revision", "reason"],
            RoundArchive => &["round_id", "expected_revision"],
            RoundList => &["state", "task_id", "limit", "cursor"],
            RoundGet => &["round_id", "limit", "cursor"],
            RoundHeader => &["round_id"],
            RoundPage => &["type_id", "state", "offset"],
            ItemCreate => &["round_id", "title", "metadata", "candidates"],
            ItemUpdate => &[
                "item_id",
                "expected_revision",
                "title",
                "metadata",
                "candidates",
            ],
            ItemLinkTask => &["round_id", "item_id", "expected_revision", "task_id"],
            ItemGet => &["round_id", "item_id"],
            ItemPage | ItemCounts => &["round_id", "list", "filter", "limit", "cursor"],
            BulkSelection => &["round_id", "list", "filter", "item_ids"],
        }
    }

    pub fn validate(self, args: &Value) -> Result<(), Fault> {
        if args.as_object().is_some_and(|a| {
            a.keys().all(|k| {
                self.fields().contains(&k.as_str())
                    || k == "if_match" && self.fields().contains(&"expected_revision")
            })
        }) {
            Ok(())
        } else {
            Err(Fault::rule("INVALID_INPUT"))
        }
    }
}

#[derive(Debug)]
pub enum Fault {
    Auth(AuthError),
    Rule(&'static str, Value),
}

impl Fault {
    pub fn rule(code: &'static str) -> Self {
        Self::Rule(code, json!({}))
    }
}

impl From<Error> for Fault {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound => Self::rule("NOT_FOUND"),
            _ => Self::Auth(error.into()),
        }
    }
}

impl From<AuthError> for Fault {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

impl From<sqlx::Error> for Fault {
    fn from(error: sqlx::Error) -> Self {
        Error::from(error).into()
    }
}

impl From<ShapeError> for Fault {
    fn from(_: ShapeError) -> Self {
        Self::rule("INVALID_INPUT")
    }
}

#[derive(Clone)]
pub struct Admission {
    pub binding: Value,
    pub principal: String,
    pub issuer: String,
    pub owner: bool,
    pub proof: Option<uuid::Uuid>,
    pub key: hmac::Key,
}

impl Admission {
    fn token(&self, prefix: &str, project: &str, observed: &Value) -> String {
        let bytes = canonical(&json!([prefix, project, self.binding, observed]));
        format!(
            "{prefix}.{}",
            URL_SAFE_NO_PAD.encode(hmac::sign(&self.key, &bytes))
        )
    }

    fn verify(&self, token: &Value, prefix: &str, project: &str, observed: &Value) -> bool {
        let Some(tag) = token
            .as_str()
            .and_then(|s| s.split_once('.'))
            .filter(|(kind, tag)| *kind == prefix && tag.len() == 43)
            .and_then(|(_, tag)| URL_SAFE_NO_PAD.decode(tag).ok())
        else {
            return false;
        };
        let bytes = canonical(&json!([prefix, project, self.binding, observed]));
        hmac::verify(&self.key, &bytes, &tag).is_ok()
    }

    fn actor(&self) -> Value {
        let mut actor = json!({"actor":self.principal,"at":records::timestamp()});
        if self.owner {
            actor["actor_kind"] = json!("owner");
            actor["origin"] = json!("human_ui");
        } else {
            actor["actor_kind"] = json!("agent");
            actor["origin"] = json!("agent_mcp");
            actor["session_id"] = json!(self.issuer);
        }
        actor
    }
}

fn text(value: &Value, max: usize) -> Result<&str, Fault> {
    value
        .as_str()
        .filter(|s| s.len() <= max && !s.trim().is_empty() && !s.contains('\0'))
        .ok_or_else(|| Fault::rule("INVALID_INPUT"))
}

fn id(value: &Value) -> Result<&str, Fault> {
    let id = text(value, 4000)?;
    if !checklist_domain::identity::identifier_valid(id) {
        return Err(Fault::rule("INVALID_INPUT"));
    }
    Ok(id)
}

fn revision(args: &Value, record: &Value) -> Result<(), Fault> {
    let expected = args["expected_revision"]
        .as_i64()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .ok_or_else(|| Fault::rule("REVISION_REQUIRED"))?;
    if record["revision"].as_i64() != Some(expected) {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":record["revision"]}),
        ));
    }
    Ok(())
}

fn pick(value: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|key| value.get(key).map(|value| (key.to_string(), value.clone())))
            .collect(),
    )
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or(&[])
}

async fn current_type(
    db: &mut PgConnection,
    project: &str,
    record: &Record,
) -> Result<Record, Fault> {
    let selected = record.body["adopted_revision_id"]
        .as_str()
        .filter(|selected| {
            record.body["enabled"] == true
                && record.body["state"] != "retired"
                && array(&record.body["adoptions"])
                    .iter()
                    .any(|a| a["type_revision_id"] == *selected)
        })
        .ok_or_else(|| Fault::rule("MEDIA_TYPE_NOT_ADOPTED"))?;
    records::child(db, project, DEFINITION, selected, "type_id", record.id()).await
}

pub async fn execute(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    method.validate(args)?;
    lock_project_work(db, project).await?;
    let policy: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'revision',revision,'policy',agent_rule_changes,'archived',archived)
         FROM checklist.projects WHERE id=$1 FOR NO KEY UPDATE",
    ).bind(project).fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?;
    if policy["archived"] == true {
        return Err(Fault::rule("PROJECT_ARCHIVED"));
    }
    if !auth.owner && policy["policy"] == "owner_only" {
        return Err(Fault::rule("HUMAN_CHANNEL_REQUIRED"));
    }
    if args.get("if_match").is_some() {
        check_tag(db, method, project, args, auth, &policy).await?;
    }
    match method {
        TypeCreate | TypeRevise | TypeAdopt | TypeAdoptStarter | TypeRetire | TypeRestore => {
            types::write(db, method, project, args, auth, &policy).await
        }
        _ => rounds::write(db, method, project, args, auth).await,
    }
}

async fn check_tag(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    policy: &Value,
) -> Result<(), Fault> {
    let (read, read_args) = tag_observation(db, method, project, args, auth, policy).await?;
    let tag = &args["if_match"];
    let mut access = lists::PageAccess {
        auth,
        snapshots: lists::SnapshotStorage::Inline,
    };
    let data = match reads::read(db, read, project, &read_args, &mut access).await {
        Ok(data) => data,
        Err(Fault::Rule("MEDIA_TYPE_NOT_ADOPTED", _)) => {
            let record = records::from_arg(db, project, TYPE, &args["type_id"]).await?;
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":record.revision()}),
            ));
        }
        Err(error) => return Err(error),
    };
    let expected = resource_etag(
        &auth.binding,
        read.name(),
        Some(project),
        &read_args,
        &data,
        Some("media:v1"),
    )?;
    if tag.as_str() != Some(&expected) {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":data["revision"]}),
        ));
    }
    Ok(())
}

async fn tag_observation(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    policy: &Value,
) -> Result<(Method, Value), Fault> {
    Ok(match method {
        TypeAdoptStarter if auth.owner => {
            revision(args, policy)?;
            (Navigation, json!({}))
        }
        TypeAdoptStarter => {
            revision(args, policy)?;
            let conflict = Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":policy["revision"]}),
            );
            return Err(conflict);
        }
        TypeRevise | TypeAdopt | TypeRetire | TypeRestore => {
            (TypeGet, json!({"type_id":args["type_id"]}))
        }
        ItemUpdate | ItemLinkTask if auth.owner => {
            let item = records::from_arg(db, project, ITEM, &args["item_id"]).await?;
            if !args["round_id"].is_null() && args["round_id"] != item.body["round_id"] {
                return Err(Fault::rule("NOT_FOUND"));
            }
            (
                ItemGet,
                json!({"round_id":item.body["round_id"],"item_id":item.id()}),
            )
        }
        ItemLinkTask => {
            let item = records::child(
                db,
                project,
                ITEM,
                id(&args["item_id"])?,
                "round_id",
                id(&args["round_id"])?,
            )
            .await?;
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":item.revision()}),
            ));
        }
        _ => (
            if auth.owner { RoundHeader } else { RoundGet },
            json!({"round_id":args["round_id"]}),
        ),
    })
}
