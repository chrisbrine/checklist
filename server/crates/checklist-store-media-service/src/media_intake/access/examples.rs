use super::{MediaIntake, caller, scope};
use checklist_domain::identity::{Audience, Digest, identifier_valid};
use checklist_object_operations::versions;
use checklist_store_core::{Lane, lock_project_work};
use checklist_store_media_authoring::{self as media, reads::ManagedOriginal};
use checklist_store_media_decisions::approved_example;
use checklist_store_media_intake::{
    ExampleRead, Fault, OriginalGrant, OriginalRelease, original_error, release_original,
};
use serde_json::{Value, json};
use sqlx::PgConnection;

impl MediaIntake {
    pub async fn example_read(&self, access: &str, input: &ExampleRead) -> Result<Value, Fault> {
        let seconds = input.seconds()?;
        let subject = self.identity.authenticate(access, Audience::Owner).await?;
        let caller = caller(&subject);
        let project = &input.project_id;
        let (mut db, _) = self.primary.begin(Lane::Snapshot).await?;
        let observed_auth = self.binding(caller, scope(&mut db, caller, project).await?, None)?;
        let observed = approved_original(&mut db, input).await?;
        db.commit().await?;

        let objects = &self
            .objects
            .as_ref()
            .ok_or_else(|| Fault::rule("OBJECT_STORE_UNAVAILABLE"))?
            .inner;
        let original = &observed.original;
        let digest: Digest = serde_json::from_value(json!(original.sha256))
            .map_err(|_| Fault::rule("CANONICAL_RECORD_INVALID"))?;
        if !objects
            .verify_approval(
                &original.bucket,
                &original.key,
                original.size,
                digest.as_bytes(),
            )
            .await
        {
            return Err(Fault::rule("ORIGINAL_CLEANED"));
        }

        let (mut db, _) = self.primary.begin(Lane::Write).await?;
        let auth = self.binding(caller, scope(&mut db, caller, project).await?, None)?;
        self.identity.authenticate(access, Audience::Owner).await?;
        if auth.binding != observed_auth.binding {
            return Err(Fault::rule("FORBIDDEN"));
        }
        lock_project_work(&mut db, project).await?;
        versions::lock_ticket(&mut db, project, observed.ticket.as_deref())
            .await
            .map_err(original_error)?;
        let selected = approved_original(&mut db, input).await?;
        if !same_original(&observed, &selected) {
            return Err(Fault::rule("MEDIA_BASIS_CHANGED"));
        }
        let grant = OriginalGrant {
            project,
            target: &input.target_id,
            seconds,
            example: Some(selected.fence),
        };
        let data = objects
            .grant_original(&mut db, &auth, selected.original, grant)
            .await?;
        db.commit().await?;
        Ok(data)
    }

    pub async fn example_release(
        &self,
        access: &str,
        input: &OriginalRelease,
    ) -> Result<Value, Fault> {
        let project = &input.project_id;
        if !identifier_valid(project) {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        let subject = self.identity.authenticate(access, Audience::Owner).await?;
        let caller = caller(&subject);
        let (mut db, _) = self.primary.begin(Lane::Write).await?;
        let auth = self.binding(caller, scope(&mut db, caller, project).await?, None)?;
        self.identity.authenticate(access, Audience::Owner).await?;
        let data = release_original(&mut db, &auth, project, input.lease_id).await?;
        db.commit().await?;
        Ok(data)
    }
}

struct ExampleOriginal {
    original: ManagedOriginal,
    ticket: Option<String>,
    fence: Value,
}

async fn approved_original(
    db: &mut PgConnection,
    input: &ExampleRead,
) -> Result<ExampleOriginal, Fault> {
    let ExampleRead {
        project_id,
        round_id,
        target_id,
        decision_id,
        reference_id,
        ..
    } = input;
    let display = media::get_record(db, project_id, media::ROUND, round_id).await?;
    if matches!(
        display.body["state"].as_str(),
        Some("deleting" | "tombstone")
    ) {
        return Err(Fault::rule("NOT_FOUND"));
    }
    let accepted = approved_example(db, &display, target_id, decision_id)
        .await?
        .ok_or_else(|| Fault::rule("MEDIA_BASIS_CHANGED"))?;
    let reference = reference_id.to_string();
    let slot = accepted["slots"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|slot| slot["object_id"] == reference)
        .ok_or_else(|| Fault::rule("ORIGINAL_CLEANED"))?;
    let target = media::get_record(db, project_id, media::TARGET, target_id).await?;
    let original = media::reads::managed_original(db, &target, slot)
        .await?
        .ok_or_else(|| Fault::rule("ORIGINAL_CLEANED"))?;
    let fence = example_fence(db, input, &accepted, &original).await?;
    Ok(ExampleOriginal {
        original,
        ticket: slot["object_ticket_id"].as_str().map(str::to_owned),
        fence,
    })
}

async fn example_fence(
    db: &mut PgConnection,
    input: &ExampleRead,
    accepted: &Value,
    original: &ManagedOriginal,
) -> Result<Value, Fault> {
    let source_id = accepted["round_id"].as_str().ok_or_else(invalid_record)?;
    let source = media::get_record(db, &input.project_id, media::ROUND, source_id).await?;
    let context_basis = media::rounds::token_basis(db, &source).await?;
    let addressed = [
        input.round_id.as_str(),
        &input.target_id,
        &input.decision_id,
        source_id,
        accepted["item_id"].as_str().ok_or_else(invalid_record)?,
    ];
    let revisions: Vec<(String, i64)> = sqlx::query_as(
        r#"SELECT id::text,revision::bigint FROM checklist.media_records
         WHERE project_id=$1 AND id=ANY($2) ORDER BY id COLLATE "C""#,
    )
    .bind(&input.project_id)
    .bind(addressed.as_slice())
    .fetch_all(db)
    .await?;
    if revisions.len() != addressed.len() {
        return Err(invalid_record());
    }
    Ok(
        json!({"display_round_id":input.round_id,"source_round_id":accepted["round_id"],
        "item_id":accepted["item_id"],"target_id":input.target_id,"decision_id":input.decision_id,
        "winner_id":accepted["winner_id"],"review_basis_signature":accepted["review_basis_signature"],
        "context_basis":context_basis,"revisions":revisions,"reference_id":original.id,"object_version":original.version,
        "size":original.size,"sha256":original.sha256}),
    )
}

fn invalid_record() -> Fault {
    Fault::rule("CANONICAL_RECORD_INVALID")
}

fn same_original(observed: &ExampleOriginal, current: &ExampleOriginal) -> bool {
    observed.fence == current.fence
        && observed.ticket == current.ticket
        && observed.original.bucket == current.original.bucket
        && observed.original.key == current.original.key
        && observed.original.name == current.original.name
}
