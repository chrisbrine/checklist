//! Full Gitea issue fetch: issue metadata, paged comments, optional timeline and assets.

use std::collections::BTreeMap;

use checklist_integration_core as core;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::http::{GiteaRequest, GiteaTransport, MissingPolicy, compute_next_page};
use crate::normalize::{
    NormalizedItemBundle, assemble_external_item, is_gitea_pull_request, issue_matches_scope,
    parse_issue_index, split_owner_repo,
};
use crate::wire::{GiteaAsset, GiteaComment, GiteaIssue, GiteaTimelineEvent};

const MAX_LIST_PAGES: usize = 20;
const SUB_RESOURCE_PAGE_SIZE: u32 = 50;

pub(crate) async fn fetch_gitea_item_full(
    transport: &GiteaTransport,
    ctx: &core::EdgeRequestContext,
    credential: &core::ResolvedCredential,
    scope: &core::ExternalScope,
    external_id: &str,
) -> Result<core::ExternalItem, core::SourceError> {
    let host = transport.resolve_host(ctx, credential)?;
    let (owner, repo) = split_owner_repo(scope)?;
    let index = parse_issue_index(external_id)?;
    let issue_path = format!("/repos/{owner}/{repo}/issues/{index}");
    let (issue, raw_issue) =
        fetch_checked_issue(transport, ctx, credential, scope, &issue_path, external_id).await?;
    let (comments, raw_comments) = if issue.comments == Some(0) {
        (Vec::new(), Vec::new())
    } else {
        fetch_paged_collection::<GiteaComment>(
            transport,
            ctx,
            credential,
            &format!("{issue_path}/comments"),
            false,
        )
        .await?
    };
    let (timeline, raw_timeline) = fetch_paged_collection::<GiteaTimelineEvent>(
        transport,
        ctx,
        credential,
        &format!("{issue_path}/timeline"),
        true,
    )
    .await?;
    let (assets, raw_assets) =
        fetch_optional_assets(transport, ctx, credential, &format!("{issue_path}/assets")).await?;
    let raw_payloads = BTreeMap::from([
        ("issue".to_owned(), raw_issue),
        ("comments".to_owned(), Value::Array(raw_comments)),
        ("timeline".to_owned(), Value::Array(raw_timeline)),
        ("assets".to_owned(), Value::Array(raw_assets)),
    ]);
    assemble_external_item(
        NormalizedItemBundle {
            host,
            scope: scope.clone(),
            observed_at: ctx.observed_at,
            issue,
            comments,
            timeline,
            assets,
            raw_payloads,
        },
        &transport.manifest,
    )
}

async fn fetch_checked_issue(
    transport: &GiteaTransport,
    ctx: &core::EdgeRequestContext,
    credential: &core::ResolvedCredential,
    scope: &core::ExternalScope,
    issue_path: &str,
    external_id: &str,
) -> Result<(GiteaIssue, Value), core::SourceError> {
    let resp = transport
        .send(
            ctx,
            credential,
            GiteaRequest::get(
                issue_path.to_owned(),
                MissingPolicy::Item(external_id.to_owned()),
            ),
        )
        .await?;
    let (issue, raw): (GiteaIssue, Value) = GiteaTransport::decode_json_with_raw(&resp.body)?;
    if is_gitea_pull_request(&issue) || !issue_matches_scope(scope, &issue) {
        return Err(core::SourceError::ItemDeletedOrTransferred {
            external_id: external_id.to_owned(),
            message: format!("Gitea issue {external_id} is a pull request or transferred"),
        });
    }
    Ok((issue, raw))
}

async fn fetch_paged_collection<T: DeserializeOwned>(
    transport: &GiteaTransport,
    ctx: &core::EdgeRequestContext,
    credential: &core::ResolvedCredential,
    base_path: &str,
    optional: bool,
) -> Result<(Vec<T>, Vec<Value>), core::SourceError> {
    let mut page = 1u32;
    let mut parsed_items = Vec::new();
    let mut raw_items = Vec::new();
    for _ in 0..MAX_LIST_PAGES {
        let missing = if optional {
            MissingPolicy::Optional
        } else {
            MissingPolicy::Item(base_path.to_owned())
        };
        let resp = transport
            .send(
                ctx,
                credential,
                GiteaRequest::get(
                    format!("{base_path}?limit={SUB_RESOURCE_PAGE_SIZE}&page={page}"),
                    missing,
                ),
            )
            .await?;
        if optional && !resp.status.is_success() {
            break;
        }
        let (parsed_batch, raw_batch): (Vec<T>, Vec<Value>) =
            GiteaTransport::decode_json_list_with_raw(&resp.body)?;
        let count = parsed_batch.len();
        raw_items.extend(raw_batch);
        parsed_items.extend(parsed_batch);
        let Some(next) = compute_next_page(&resp.headers, page, SUB_RESOURCE_PAGE_SIZE, count)
        else {
            break;
        };
        page = next;
    }
    Ok((parsed_items, raw_items))
}

async fn fetch_optional_assets(
    transport: &GiteaTransport,
    ctx: &core::EdgeRequestContext,
    credential: &core::ResolvedCredential,
    assets_path: &str,
) -> Result<(Vec<GiteaAsset>, Vec<Value>), core::SourceError> {
    let resp = transport
        .send(
            ctx,
            credential,
            GiteaRequest::get(assets_path.to_owned(), MissingPolicy::Optional),
        )
        .await?;
    if !resp.status.is_success() {
        return Ok((Vec::new(), Vec::new()));
    }
    let (parsed, raw): (Vec<GiteaAsset>, Vec<Value>) =
        GiteaTransport::decode_json_list_with_raw(&resp.body)?;
    Ok((parsed, raw))
}
