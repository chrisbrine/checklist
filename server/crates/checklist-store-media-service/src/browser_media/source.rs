use super::{object_error, selection::BrowserObject, uuid};
use checklist_domain::browser_selector;
use checklist_object_operations::{backend::Locator, versions::lock_ticket};
use checklist_store_core::{AuthError, DraftReadiness, Error};
use checklist_store_media_authoring as media;
use serde_json::Value;
use sqlx::PgConnection;

pub(super) struct MediaPath<'a> {
    pub(super) project: &'a str,
    pub(super) round_id: &'a str,
    pub(super) item_id: &'a str,
    pub(super) target_id: &'a str,
    pub(super) reference_id: &'a str,
    pub(super) draft_readiness: DraftReadiness,
}

impl MediaPath<'_> {
    pub(super) async fn resolve(
        self,
        db: &mut PgConnection,
        (version, sha256): (i64, &str),
    ) -> Result<BrowserObject, Error> {
        let reference = uuid(self.reference_id)?;
        let (item, selected) = self.lock_target(db).await?;
        let candidates = media::targets::target_candidates(db, &item, &selected)
            .await
            .map_err(media_error)?;
        let original = match media::reads::managed_slots(&candidates)
            .find(|slot| slot["object_id"] == self.reference_id)
        {
            Some(slot) => {
                self.resolve_managed(db, &selected, slot, reference, (version, sha256))
                    .await?
            }
            None => {
                self.resolve_held(db, &selected, reference, (version, sha256))
                    .await?
            }
        };
        Ok(BrowserObject {
            id: original.id,
            version,
            locator: Locator::new(&original.bucket, &original.key).map_err(|_| Error::Fenced)?,
            size: original.size as u64,
            sha256: original.sha256,
            filename: original.name,
            content_type: String::new(),
            attachment_id: None,
            hold_kind: "reader",
        })
    }

    async fn resolve_managed(
        &self,
        db: &mut PgConnection,
        selected: &media::Record,
        slot: &Value,
        reference: uuid::Uuid,
        (version, sha256): (i64, &str),
    ) -> Result<media::reads::ManagedOriginal, Error> {
        lock_ticket(db, self.project, slot["object_ticket_id"].as_str())
            .await
            .map_err(object_error)?;
        media::reads::managed_original(db, selected, slot)
            .await
            .map_err(media_error)?
            .filter(|object| {
                object.id == reference && object.version == version && object.sha256 == sha256
            })
            .ok_or(Error::NotFound)
    }

    async fn resolve_held(
        &self,
        db: &mut PgConnection,
        selected: &media::Record,
        reference: uuid::Uuid,
        (version, sha256): (i64, &str),
    ) -> Result<media::reads::ManagedOriginal, Error> {
        let Some(owner) = selected.body["attachment_owner_id"].as_str() else {
            return Err(Error::NotFound);
        };
        let hold_ids: Vec<&str> = selected.body["attachment_reference_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .collect();
        if hold_ids.is_empty() {
            return Err(Error::NotFound);
        }
        sqlx::query_as(include_str!("held_original.sql"))
            .bind(self.project)
            .bind(&hold_ids)
            .bind(owner)
            .bind(reference)
            .bind(version)
            .bind(sha256)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)
    }

    async fn lock_target(
        &self,
        db: &mut PgConnection,
    ) -> Result<(media::Record, media::Record), Error> {
        let [round, item, target] = [self.round_id, self.item_id, self.target_id];
        if ![round, item, target]
            .into_iter()
            .all(browser_selector::identifier_valid)
        {
            return Err(Error::InvalidInput);
        }
        sqlx::query(
            "SELECT id FROM checklist.media_records WHERE project_id=$1 AND id=ANY($2)
             ORDER BY id FOR SHARE",
        )
        .bind(self.project)
        .bind([round, item, target].as_slice())
        .fetch_all(&mut *db)
        .await?;
        let round = media::get_record(db, self.project, media::ROUND, round)
            .await
            .map_err(media_error)?;
        if !matches!(
            round.body["state"].as_str(),
            Some("draft" | "open" | "closed" | "canceled" | "archived")
        ) {
            return Err(Error::NotFound);
        }
        let item = media::get_record(db, self.project, media::ITEM, item)
            .await
            .map_err(media_error)?;
        if item.body["round_id"] != round.id()
            || matches!(
                item.body["state"].as_str(),
                Some("deleted" | "deleting" | "tombstone")
            )
        {
            return Err(Error::NotFound);
        }
        let (selected, published) = media::reads::selected_target(db, &round, &item)
            .await
            .map_err(media_error)?;
        let resolved = self
            .resolve_target(db, &round, &item, selected, published)
            .await?;
        Ok((item, resolved))
    }

    async fn resolve_target(
        &self,
        db: &mut PgConnection,
        round: &media::Record,
        item: &media::Record,
        selected: media::Record,
        published: bool,
    ) -> Result<media::Record, Error> {
        if selected.id() == self.target_id && round.body["state"] == "draft" {
            self.require_draft_ready(db, round, &selected).await?;
            return Ok(selected);
        }
        if selected.id() == self.target_id {
            return Ok(selected);
        }
        if !published {
            return Err(Error::NotFound);
        }
        let historical = media::get_record(db, self.project, media::TARGET, self.target_id)
            .await
            .map_err(media_error)?;
        if historical.body["round_id"] != round.id()
            || historical.body["item_id"] != item.id()
            || historical.body["publication_ready"] != true
            || historical.body["review_basis_signature"].is_null()
            || historical.body["review_basis_signature"] != selected.body["review_basis_signature"]
        {
            return Err(Error::NotFound);
        }
        Ok(historical)
    }

    async fn require_draft_ready(
        &self,
        db: &mut PgConnection,
        round: &media::Record,
        target: &media::Record,
    ) -> Result<(), Error> {
        let same_def = target.body["type_revision_id"] == round.body["type_revision_id"];
        if same_def && target.body["publication_ready"] == false {
            return Err(Error::NotFound);
        }
        if same_def && target.body["publication_ready"] == true {
            return Ok(());
        }
        if (self.draft_readiness)(db, self.project, self.round_id, self.item_id).await? {
            return Ok(());
        }
        Err(Error::NotFound)
    }
}

fn media_error(error: media::Fault) -> Error {
    match error {
        media::Fault::Auth(AuthError::Store(error)) => error,
        _ => Error::NotFound,
    }
}
