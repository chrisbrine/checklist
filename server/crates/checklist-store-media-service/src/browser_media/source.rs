use super::{object_error, selection::BrowserObject, uuid};
use checklist_domain::browser_selector;
use checklist_object_operations::{backend::Locator, versions::lock_ticket};
use checklist_store_core::{AuthError, DraftReadiness, Error};
use checklist_store_media_authoring as media;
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
        let slot = media::reads::managed_slots(&candidates)
            .find(|slot| slot["object_id"] == self.reference_id)
            .ok_or(Error::NotFound)?;
        lock_ticket(db, self.project, slot["object_ticket_id"].as_str())
            .await
            .map_err(object_error)?;
        let original = media::reads::managed_original(db, &selected, slot)
            .await
            .map_err(media_error)?
            .filter(|object| {
                object.id == reference && object.version == version && object.sha256 == sha256
            })
            .ok_or(Error::NotFound)?;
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
        self.require_visible(db).await?;
        let round = media::get_record(db, self.project, media::ROUND, round)
            .await
            .map_err(media_error)?;
        let item = media::get_record(db, self.project, media::ITEM, item)
            .await
            .map_err(media_error)?;
        let (selected, _) = media::reads::selected_target(db, &round, &item)
            .await
            .map_err(media_error)?;
        if selected.id() != target {
            return Err(Error::NotFound);
        }
        Ok((item, selected))
    }

    async fn require_visible(&self, db: &mut PgConnection) -> Result<(), Error> {
        let workspace =
            include_str!("../../../checklist-store-owner-service/src/owner_inbox/workspace.sql");
        let statement = format!(
            "{workspace}
            SELECT check_draft FROM (
               SELECT row,check_draft FROM drafts UNION ALL SELECT row,false FROM published
            ) visible WHERE row->>'round_id'=$3 AND row->>'id'=$4 AND row->>'target_id'=$5"
        );
        let check_draft: Option<bool> = sqlx::query_scalar(sqlx::AssertSqlSafe(statement))
            .bind([self.project].as_slice())
            .bind("media")
            .bind(self.round_id)
            .bind(self.item_id)
            .bind(self.target_id)
            .fetch_optional(&mut *db)
            .await?;
        match check_draft {
            Some(false) => Ok(()),
            Some(true)
                if (self.draft_readiness)(db, self.project, self.round_id, self.item_id)
                    .await? =>
            {
                Ok(())
            }
            _ => Err(Error::NotFound),
        }
    }
}

fn media_error(error: media::Fault) -> Error {
    match error {
        media::Fault::Auth(AuthError::Store(error)) => error,
        _ => Error::NotFound,
    }
}
