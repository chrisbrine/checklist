//! Test-only single-link intake and dry-run preview driver wrapping `IntegrationIntakeService`.

mod classify;
mod preview;
mod types;

use std::collections::BTreeSet;
use std::ops::Deref;
use std::sync::Arc;

use checklist_integration_core::{
    ExternalItem, ExternalItemSummary, IntegrationProviderManifest, IntegrationProviderRegistry,
    IntegrationReasonCode, IntegrationRefusalCode, LinkCursorState,
};
use checklist_integration_edge::EdgeCredentialInput;
use checklist_integration_intake::{
    EdgeItemFetcher, FetchLinkContext, IntakeError, IntegrationIntakeService,
    build_edge_credential, commit_prepared_atomic,
};
use checklist_store_core::{Lane, Primary};
use checklist_store_integrations::{
    ConnectionState, ExternalItemDisposition, ExternalItemRecord, IntakeOutcome,
    IntegrationLinkRecord, IntegrationStoreError, LinkState, lookup_latest_external_item,
};
use time::OffsetDateTime;

use classify::{
    CursorUpdateInput, SummaryAction, classify_summary, is_open, link_scope, mark_item_deleted,
    persist_cursor_after_run, record_skipped_summary,
};

pub(crate) use types::{
    ImportedTicketSummary, IntakeLinkReport, IntakeLinkRequest, PreviewLinkRequest,
    PreviewLinkResult,
};

pub(crate) struct IntakeTestService {
    inner: IntegrationIntakeService,
    primary: Arc<Primary>,
    pub(super) registry: Arc<IntegrationProviderRegistry>,
    pub(super) fetcher: Arc<dyn EdgeItemFetcher>,
}

impl Deref for IntakeTestService {
    type Target = IntegrationIntakeService;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl IntakeTestService {
    pub(crate) fn new(
        inner: IntegrationIntakeService,
        primary: Arc<Primary>,
        registry: Arc<IntegrationProviderRegistry>,
        fetcher: Arc<dyn EdgeItemFetcher>,
    ) -> Self {
        Self {
            inner,
            primary,
            registry,
            fetcher,
        }
    }

    pub(crate) async fn intake_link(
        &self,
        req: &IntakeLinkRequest,
    ) -> Result<IntakeLinkReport, IntakeError> {
        let (link, manifest, credential) = self.load_runnable_link(&req.link_id).await?;
        let scope = link_scope(&link);
        let env = RunEnv {
            service: self,
            link: &link,
            manifest,
            ctx: FetchLinkContext {
                provider_id: &link.provider_id,
                scope: &scope,
                credential: &credential,
                correlation_id: &req.correlation_id,
                observed_at: req.observed_at,
            },
            req,
        };
        let mut progress = RunProgress::new();
        scan_pages(&env, &mut progress).await?;
        let cursor_info = CursorUpdateInput {
            new: progress.new,
            skipped: progress.skipped,
            carried_over: progress.carried_over,
            high_water: progress.high_water,
            last_etag: progress.last_etag.as_deref(),
            not_modified: progress.not_modified,
            has_more_unscanned: progress.has_more_unscanned,
        };
        let cursor_advanced = persist_cursor_after_run(self, &link, &cursor_info).await?;
        Ok(IntakeLinkReport {
            new: progress.new,
            skipped: progress.skipped,
            carried_over: progress.carried_over,
            created: progress.created,
            cursor_advanced,
        })
    }

    pub(crate) async fn preview_link_intake(
        &self,
        req: &PreviewLinkRequest,
    ) -> Result<PreviewLinkResult, IntakeError> {
        preview::run_preview_link_intake(self, req).await
    }

    async fn load_runnable_link(
        &self,
        link_id: &str,
    ) -> Result<
        (
            IntegrationLinkRecord,
            &IntegrationProviderManifest,
            EdgeCredentialInput,
        ),
        IntakeError,
    > {
        let link = self.store().get_link(link_id).await?;
        match (link.removed_at.is_some(), link.state) {
            (true, _) => return Err(IntakeError::Store(IntegrationStoreError::NotFound)),
            (false, LinkState::PausedRestore) => {
                return Err(IntakeError::refusal(
                    IntegrationRefusalCode::IntegrationLinkPausedRestore,
                    "link is paused after restore until owner confirmation",
                ));
            }
            (false, LinkState::Active) => {}
            (false, _) => return Err(IntakeError::invalid("link is not active")),
        }
        let manifest = self
            .registry
            .require_enabled(&link.provider_id)
            .map_err(|code| IntakeError::refusal(code, "provider is disabled or unknown"))?;
        let conn = self.store().get_connection(&link.connection_id).await?;
        if conn.state != ConnectionState::Active {
            return Err(IntakeError::invalid("connection is not active"));
        }
        let storage = self
            .store()
            .load_connection_credential(&conn.id)
            .await?
            .ok_or_else(|| IntakeError::invalid("connection has no stored credential"))?;
        Ok((link, manifest, build_edge_credential(&conn, &storage)))
    }

    pub(super) async fn lookup_latest_by_coords(
        &self,
        coords: (&str, &str, &str),
        external_id: &str,
    ) -> Result<Option<ExternalItemRecord>, IntakeError> {
        let (provider_id, host, external_scope) = coords;
        let (mut tx, _) = self.primary.begin(Lane::Read).await?;
        let rec =
            lookup_latest_external_item(&mut tx, provider_id, host, external_scope, external_id)
                .await?;
        tx.commit().await?;
        Ok(rec)
    }
}

struct RunEnv<'a> {
    service: &'a IntakeTestService,
    link: &'a IntegrationLinkRecord,
    manifest: &'a IntegrationProviderManifest,
    ctx: FetchLinkContext<'a>,
    req: &'a IntakeLinkRequest,
}

struct RunProgress {
    new: u64,
    skipped: u64,
    carried_over: u64,
    created: Vec<ImportedTicketSummary>,
    high_water: Option<OffsetDateTime>,
    last_etag: Option<String>,
    not_modified: bool,
    has_more_unscanned: bool,
    seen_ids: BTreeSet<String>,
}

impl RunProgress {
    fn new() -> Self {
        Self {
            new: 0,
            skipped: 0,
            carried_over: 0,
            created: Vec::new(),
            high_water: None,
            last_etag: None,
            not_modified: false,
            has_more_unscanned: false,
            seen_ids: BTreeSet::new(),
        }
    }

    fn record_high_water(&mut self, ts: Option<OffsetDateTime>) {
        if let Some(candidate) = ts
            && self.high_water.is_none_or(|cur| candidate > cur)
        {
            self.high_water = Some(candidate);
        }
    }
}

async fn scan_pages(env: &RunEnv<'_>, progress: &mut RunProgress) -> Result<(), IntakeError> {
    let page_limit = env.manifest.rate_limit_hints.default_page_size.max(1);
    let max_pages = env.req.max_pages.max(1);
    let mut cursor = LinkCursorState {
        since_timestamp: env.link.cursor_state.since_timestamp,
        opaque_cursor: None,
        etag: env.link.cursor_state.etag.clone(),
    };
    for page_idx in 0..max_pages {
        let page = env
            .service
            .fetcher
            .list_changed_items(env.ctx, &cursor, &env.link.filters, page_limit)
            .await?;
        if page.not_modified && page_idx == 0 {
            progress.not_modified = true;
            return Ok(());
        }
        progress.record_high_water(page.high_water_updated_at);
        if page.etag.is_some() {
            progress.last_etag = page.etag;
        }
        process_page_items(env, &page.items, progress).await?;
        if !page.has_more || page.next_cursor.is_none() {
            return Ok(());
        }
        if page_idx + 1 >= max_pages {
            progress.has_more_unscanned = true;
            return Ok(());
        }
        cursor.opaque_cursor = page.next_cursor;
        cursor.etag = None;
    }
    Ok(())
}

async fn process_page_items(
    env: &RunEnv<'_>,
    items: &[ExternalItemSummary],
    progress: &mut RunProgress,
) -> Result<(), IntakeError> {
    let cap = u64::try_from(env.link.per_run_cap.clamp(1, 100)).unwrap_or(25);
    let coords = (
        env.link.provider_id.as_str(),
        env.link.host.as_str(),
        env.link.external_scope.as_str(),
    );
    for summary in items {
        if !progress.seen_ids.insert(summary.external_id.clone()) {
            continue;
        }
        let existing = env
            .service
            .lookup_latest_by_coords(coords, &summary.external_id)
            .await?;
        handle_summary_action(
            env,
            summary,
            classify_summary(env.link, summary, existing.as_ref()),
            cap,
            progress,
        )
        .await?;
    }
    Ok(())
}

async fn handle_summary_action(
    env: &RunEnv<'_>,
    summary: &ExternalItemSummary,
    action: SummaryAction,
    cap: u64,
    progress: &mut RunProgress,
) -> Result<(), IntakeError> {
    match action {
        SummaryAction::SkipAlreadyRecorded => Ok(()),
        SummaryAction::RecordSkipped(disp) => {
            record_skipped_summary(env.service, env.link, summary, disp, env.req.observed_at)
                .await?;
            progress.skipped += 1;
            Ok(())
        }
        SummaryAction::ImportNew {
            regression,
            existing_id,
        } => {
            if progress.new >= cap {
                progress.carried_over += 1;
                return Ok(());
            }
            import_eligible_item(env, summary, regression, existing_id.as_deref(), progress).await
        }
    }
}

async fn import_eligible_item(
    env: &RunEnv<'_>,
    summary: &ExternalItemSummary,
    regression: bool,
    existing_id: Option<&str>,
    progress: &mut RunProgress,
) -> Result<(), IntakeError> {
    let mut item = match env
        .service
        .fetcher
        .fetch_item_full(env.ctx, &summary.external_id)
        .await
    {
        Ok(item) => item,
        Err(err) if err.reason_code() == Some(IntegrationReasonCode::ItemDeletedOrTransferred) => {
            if let Some(id) = existing_id {
                mark_item_deleted(
                    env.service,
                    id,
                    summary,
                    env.link.visibility,
                    env.req.observed_at,
                )
                .await?;
            }
            progress.skipped += 1;
            return Ok(());
        }
        Err(err) => return Err(err),
    };
    if !is_open(item.normalized_state) && !regression {
        record_skipped_summary(
            env.service,
            env.link,
            summary,
            ExternalItemDisposition::SkippedClosed,
            env.req.observed_at,
        )
        .await?;
        progress.skipped += 1;
        return Ok(());
    }
    if regression {
        item.regression_of_resolved = true;
    }
    commit_item_and_record(env, &item, progress).await
}

async fn commit_item_and_record(
    env: &RunEnv<'_>,
    item: &ExternalItem,
    progress: &mut RunProgress,
) -> Result<(), IntakeError> {
    let prepared = env
        .service
        .prepare_item(
            env.link,
            env.manifest,
            env.ctx,
            item,
            &env.req.mapping_config,
        )
        .await?;
    let (outcome, persisted) = commit_prepared_atomic(&env.service.primary, &prepared).await?;
    let IntakeOutcome::Created {
        task_id,
        task_key,
        triage_id,
        item: rec,
        ..
    } = outcome
    else {
        progress.skipped += 1;
        return Ok(());
    };
    progress.new += 1;
    progress.created.push(ImportedTicketSummary {
        task_id,
        task_key,
        triage_id,
        external_item_id: rec.id,
        external_id: rec.identity.external_id,
        snapshot_attachment_id: rec.snapshot_attachment_id.unwrap_or_default(),
        downloaded_attachments: persisted.saturating_sub(1),
        skipped_attachments: prepared.skipped_attachments,
        cross_ref_task_ids: prepared.atomic_input.related_task_ids,
        regression_generation: rec.identity.regression_generation,
    });
    Ok(())
}
