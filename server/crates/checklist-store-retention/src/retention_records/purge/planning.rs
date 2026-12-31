use super::ownership::{owned_rows, ticket_pointers};
use super::*;

pub(super) struct Selection {
    pub(super) owned: Vec<Owned>,
    pub(super) graph: graph::References,
    pub(super) objects: Vec<bytes::CleanupTarget>,
    pub(super) history: Vec<History>,
    pub(super) receipts: Vec<receipts::Candidate>,
    pub(super) projections: Vec<Uuid>,
    pub(super) snapshots: Vec<Uuid>,
    pub(super) backup_observation: Value,
    pub(super) relations: Vec<(String, i64)>,
}
pub(super) async fn select(
    db: &mut PgConnection,
    project: &str,
    task: &Ticket,
    current_command: Option<(&str, &str)>,
    earlier: Option<&PurgePrescan>,
) -> Result<Selection, Fault> {
    let owned = owned_rows(db, project, &task.id).await?;
    let pointers = ticket_pointers(db, project, &task.id).await?;
    let earlier_previews = earlier.and_then(|scan| scan.previews.as_deref());
    let earlier_receipts = earlier.and_then(|scan| scan.receipts.as_ref());
    let graph = references(
        db,
        project,
        &owned,
        Some(&task.id),
        &pointers,
        earlier_previews,
    )
    .await?;
    let shared = &graph.shared;
    let own = Exclusive::from_rows(&owned, shared);
    let objects = bytes::inventory(
        db,
        project,
        &task.id,
        bytes::ByteScope::Ticket(Some(&own)),
        (None, None),
        earlier_previews,
    )
    .await?;
    let mut keys = own.ids;
    keys.push(task.id.clone());
    let history = event_history(db, project, &keys).await?;
    let receipts = receipts::select(db, project, &keys, earlier_receipts).await?;
    let (projections, snapshots) = receipts::projections(db, &keys, current_command).await?;
    let (backup_observation, relations) = preserved_history(db, project, &task.id).await?;
    Ok(Selection {
        owned,
        graph,
        objects,
        history,
        receipts,
        projections,
        snapshots,
        backup_observation,
        relations,
    })
}

pub(super) struct ImpactCounts<'a> {
    backups: &'a [Value],
    pub(super) shared_count: usize,
    owned_counts: BTreeMap<&'a str, usize>,
}
impl Selection {
    pub(super) fn counts(&self) -> Result<ImpactCounts<'_>, Fault> {
        let shared = &self.graph.shared;
        let backups = self.backup_observation.as_array().ok_or(Error::Conflict)?;
        let shared_count = self
            .owned
            .iter()
            .filter(|item| !item.is_exclusive(shared))
            .count();
        let mut owned_counts = BTreeMap::<&str, usize>::new();
        for item in self.owned.iter().filter(|item| item.is_exclusive(shared)) {
            *owned_counts
                .entry(display_family(&item.family))
                .or_default() += 1;
        }
        Ok(ImpactCounts {
            backups,
            shared_count,
            owned_counts,
        })
    }
    pub(super) fn impact(
        &self,
        project: &str,
        task: &Ticket,
        counts: &ImpactCounts<'_>,
        managed: (i64, i64),
    ) -> Value {
        json!({
            "task_id":task.id, "project_id":project, "expected_revision":task.revision,
            "record_counts":counts.owned_counts, "removed_record_count":self.owned.len()-counts.shared_count,
            "shared_record_count":counts.shared_count, "history_events":self.history.len(),
            "preserved_relation_count":self.relations.len(), "managed_attachment_count":managed.0,
            "managed_attachment_logical_bytes":managed.1,
            "managed_bytes_deleted":0, "managed_bytes_action":"post_commit_deletion",
            "byte_deletion":bytes::summarize(&self.objects), "byte_deletion_objects":self.objects, "known_backup_count":counts.backups.len(),
            "known_backup_creation_times":counts.backups.iter().map(|backup| &backup["created"]).collect::<Vec<_>>(),
            "known_backup_observed_times":counts.backups.iter().filter_map(|backup| backup["verified"].as_str()).collect::<Vec<_>>()
        })
    }
}
