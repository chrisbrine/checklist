use super::{object_error, source::MediaPath, uuid};
use checklist_domain::{
    browser_media::{MAX_ICON, Representation, Resolved, Selector, sha256_valid},
    browser_selector,
    identity::BrowserCapability::{self, MediaRead, NeedsYouRead, ProjectsRead, TicketDetailRead},
};
use checklist_object_operations::{
    backend::BrowserParent,
    reads::{
        Representation as Native,
        browser::{self, IconSelection},
    },
    versions::{Authority, hash_bytes},
};
use checklist_store_core::{DraftReadiness, Error};
use checklist_store_identity_access::browser::BrowserRead;
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) use checklist_object_operations::reads::browser::BrowserObject;

pub(super) struct Scope<'a> {
    project: String,
    selection: &'a Selector,
    parent: BrowserParent,
    grant: i64,
}

impl<'a> Scope<'a> {
    pub(super) async fn new(
        db: &mut PgConnection,
        reader: &BrowserRead,
        selection: &'a Selector,
    ) -> Result<Self, Error> {
        let (project, version, sha256) = selection.exact();
        let project = browser_selector::decode(project).ok_or(Error::InvalidInput)?;
        if version <= 0 || !sha256_valid(sha256) {
            return Err(Error::InvalidInput);
        }
        let (parent, capability) = match selection {
            Selector::Attachment { .. } => (BrowserParent::Ticket, TicketDetailRead),
            Selector::MediaOriginal { .. } => (BrowserParent::NeedsYou, NeedsYouRead),
            Selector::ProjectIcon { .. } => (BrowserParent::Projects, ProjectsRead),
        };
        let grant = lock_scope(db, reader, &project, capability).await?;
        sqlx::query(
            "SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
        )
        .execute(db)
        .await?;
        Ok(Self {
            project,
            selection,
            parent,
            grant,
        })
    }

    pub(super) fn project(&self) -> &str {
        &self.project
    }

    pub(super) fn parent(&self) -> BrowserParent {
        self.parent
    }

    pub(super) fn authority(&self, reader: &BrowserRead, incarnation: Uuid) -> Authority {
        Authority {
            principal: reader.issuer_id().to_owned(),
            issuer_generation: reader.generation(),
            grant_generation: self.grant,
            epoch: reader.epoch(),
            incarnation,
        }
    }

    pub(super) async fn resolve(
        &self,
        db: &mut PgConnection,
        draft_readiness: DraftReadiness,
    ) -> Result<(BrowserObject, Resolved), Error> {
        let (_, version, sha256) = self.selection.exact();
        let project = self.project();
        let (object, representation) = match self.selection {
            Selector::Attachment {
                ticket_id,
                attachment_id,
                representation,
                ..
            } => {
                attachment(
                    db,
                    (project, ticket_id, attachment_id),
                    *representation,
                    (version, sha256),
                )
                .await?
            }
            Selector::MediaOriginal {
                round_id,
                item_id,
                target_id,
                reference_id,
                ..
            } => {
                let path = MediaPath {
                    project,
                    round_id,
                    item_id,
                    target_id,
                    reference_id,
                    draft_readiness,
                };
                (
                    path.resolve(db, (version, sha256)).await?,
                    Representation::Original,
                )
            }
            Selector::ProjectIcon { object_id, .. } => {
                let object = icon(db, project, object_id, (version, sha256)).await?;
                (object, Representation::Icon)
            }
        };
        let content_type = safe_type(&object).to_owned();
        let resolved = Resolved {
            size: object.size,
            content_type,
            representation,
            filename: object.filename.clone(),
        };
        Ok((object, resolved))
    }
}

async fn icon(
    db: &mut PgConnection,
    project: &str,
    object_id: &str,
    (version, sha256): (i64, &str),
) -> Result<BrowserObject, Error> {
    let icon = IconSelection {
        id: uuid(object_id)?,
        version,
        sha256: &hash_bytes(sha256).map_err(object_error)?,
    };
    let object = browser::icon(db, project, icon)
        .await
        .map_err(object_error)?;
    if object.size > MAX_ICON {
        return Err(Error::ResultTooLarge);
    }
    Ok(object)
}

async fn attachment(
    db: &mut PgConnection,
    path: (&str, &str, &str),
    representation: Representation,
    exact: (i64, &str),
) -> Result<(BrowserObject, Representation), Error> {
    let (_, ticket_id, attachment_id) = path;
    if ![ticket_id, attachment_id]
        .iter()
        .all(|id| browser_selector::identifier_valid(id))
    {
        return Err(Error::InvalidInput);
    }
    let requested = match representation {
        Representation::Original => Native::Original,
        Representation::Preview => Native::Preview,
        Representation::Icon => return Err(Error::InvalidInput),
    };
    let (object, actual) = browser::attachment(db, path, requested, exact)
        .await
        .map_err(object_error)?;
    let actual = if actual == Native::Preview {
        Representation::Preview
    } else {
        Representation::Original
    };
    Ok((object, actual))
}

async fn lock_scope(
    db: &mut PgConnection,
    reader: &BrowserRead,
    project: &str,
    parent: BrowserCapability,
) -> Result<i64, Error> {
    for capability in [ProjectsRead, MediaRead, parent] {
        reader.require(project, capability)?;
    }
    let generation = reader
        .grants()
        .iter()
        .find(|grant| grant.project_id == project)
        .ok_or(Error::Unauthorized)?
        .generation;
    sqlx::query_scalar(
        "SELECT g.generation::bigint FROM checklist.projects p
         JOIN checklist.project_grants g ON g.project_id=p.id
         WHERE p.id=$1 AND NOT p.archived AND g.issuer_id=$2 AND g.generation=$3
           AND g.revoked_at IS NULL AND g.workspace_id IS NULL FOR SHARE OF p,g",
    )
    .bind(project)
    .bind(reader.issuer_id())
    .bind(generation)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}

fn safe_type(object: &BrowserObject) -> &str {
    match object.content_type.as_str() {
        "" => extension_type(&object.filename),
        value @ ("image/png" | "image/jpeg" | "image/webp" | "video/mp4" | "video/webm"
        | "audio/mpeg" | "audio/ogg" | "audio/wav") => value,
        _ => "application/octet-stream",
    }
}

fn extension_type(filename: &str) -> &'static str {
    let suffix = filename
        .rsplit_once('.')
        .map(|(_, suffix)| suffix.to_ascii_lowercase());
    match suffix.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("ogg" | "oga") => "audio/ogg",
        Some("wav") => "audio/wav",
        _ => "application/octet-stream",
    }
}
