//! GitHub scope enumeration, incremental changed-item paging and full item fetching.

use std::collections::BTreeMap;

use checklist_integration_core::{
    ChangedItemsPage, ChangedItemsRequest, EdgeRequestContext, ExternalItem, ExternalScope,
    IntegrationProviderManifest, ScopePage, SourceError,
};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::Value;
use time::format_description::well_known::Rfc3339;

use crate::auth::{ResolvedAuth, TokenCache};
use crate::http::{
    ApiRequest, ApiResponse, GitHubHttpClient, NotFoundKind, encode_query_string, header_str,
    parse_link_next_page,
};
use crate::mapping::{
    FullItemInputs, build_external_item, is_pull_request, issue_belongs_to_scope, issue_to_summary,
    parse_issue_number, parse_scope_owner_repo, repo_to_scope,
};
use crate::wire::{
    GhComment, GhInstallationReposResponse, GhIssue, GhRepo, GhSubIssue, GhTimelineEvent,
};

const MAX_SUB_RESOURCE_PAGES: usize = 20;

pub(crate) struct IntakeCtx<'a> {
    pub(crate) http: &'a GitHubHttpClient,
    pub(crate) cache: &'a TokenCache,
    pub(crate) ctx: &'a EdgeRequestContext,
    pub(crate) auth: &'a ResolvedAuth,
}

impl IntakeCtx<'_> {
    pub(crate) async fn send(&self, mut req: ApiRequest<'_>) -> Result<ApiResponse, SourceError> {
        req.bearer_token = Some(&self.auth.bearer_token);
        let res = self.http.send_api(self.ctx, req).await;
        self.cache
            .evict_on_auth_error(self.auth.app_cache_key, &res)
            .await;
        res
    }
}

pub(crate) async fn list_scopes(
    ic: &IntakeCtx<'_>,
    query: Option<&str>,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ScopePage, SourceError> {
    let page = parse_page_cursor(cursor)?;
    let per_page = limit.clamp(1, 100);
    let (path_and_query, not_found) = if ic.auth.is_app_installation {
        (
            format!("/installation/repositories?per_page={per_page}&page={page}"),
            NotFoundKind::Installation,
        )
    } else {
        (
            format!("/user/repos?per_page={per_page}&page={page}&sort=updated"),
            NotFoundKind::Scope("repositories".to_owned()),
        )
    };
    let resp = ic
        .send(ApiRequest {
            method: Method::GET,
            path_and_query,
            bearer_token: None,
            if_none_match: None,
            json_body: None,
            not_found,
        })
        .await?;
    let repos = parse_repos_response(ic.auth.is_app_installation, &resp.body)?;
    let scopes = filter_and_map_scopes(repos, query);
    let next_page = parse_link_next_page(&resp.headers);
    Ok(ScopePage {
        scopes,
        has_more: next_page.is_some(),
        next_cursor: next_page.map(|p| p.to_string()),
    })
}

pub(crate) async fn list_changed_items(
    ic: &IntakeCtx<'_>,
    request: ChangedItemsRequest<'_>,
) -> Result<ChangedItemsPage, SourceError> {
    let (owner, repo) = parse_scope_owner_repo(request.scope)?;
    let page_num = parse_page_cursor(request.cursor.opaque_cursor.as_deref())?;
    let query = build_issues_query(request, page_num, request.limit.clamp(1, 100));
    let if_none_match = request
        .cursor
        .opaque_cursor
        .is_none()
        .then_some(request.cursor.etag.as_deref())
        .flatten();
    let resp = ic
        .send(ApiRequest {
            method: Method::GET,
            path_and_query: format!("/repos/{owner}/{repo}/issues?{query}"),
            bearer_token: None,
            if_none_match,
            json_body: None,
            not_found: NotFoundKind::Scope(request.scope.canonical_id.clone()),
        })
        .await?;
    build_changed_items_page(&resp, request, &ic.http.manifest)
}

pub(crate) async fn fetch_item_full(
    ic: &IntakeCtx<'_>,
    scope: &ExternalScope,
    external_id: &str,
) -> Result<ExternalItem, SourceError> {
    let (owner, repo) = parse_scope_owner_repo(scope)?;
    let number = parse_issue_number(external_id)?;
    let base_path = format!("/repos/{owner}/{repo}/issues/{number}");
    let (issue, raw_issue) = fetch_verified_issue(ic, scope, external_id, &base_path).await?;
    let (comments, raw_comments) = if issue.comments == Some(0) {
        (Vec::new(), Vec::new())
    } else {
        fetch_paged_list::<GhComment>(ic, &format!("{base_path}/comments"), false).await?
    };
    let (timeline, raw_timeline) =
        fetch_paged_list::<GhTimelineEvent>(ic, &format!("{base_path}/timeline"), true).await?;
    let (sub_issues, raw_sub_issues) =
        fetch_paged_list::<GhSubIssue>(ic, &format!("{base_path}/sub_issues"), true).await?;
    let raw_payloads = BTreeMap::from([
        ("issue".to_owned(), raw_issue),
        ("comments".to_owned(), Value::Array(raw_comments)),
        ("timeline".to_owned(), Value::Array(raw_timeline)),
        ("sub_issues".to_owned(), Value::Array(raw_sub_issues)),
    ]);
    build_external_item(
        FullItemInputs {
            scope: scope.clone(),
            observed_at: ic.ctx.observed_at,
            issue,
            comments,
            timeline,
            sub_issues,
            raw_payloads,
        },
        &ic.http.manifest,
    )
}

async fn fetch_verified_issue(
    ic: &IntakeCtx<'_>,
    scope: &ExternalScope,
    external_id: &str,
    base_path: &str,
) -> Result<(GhIssue, Value), SourceError> {
    let resp = ic
        .send(ApiRequest {
            method: Method::GET,
            path_and_query: base_path.to_owned(),
            bearer_token: None,
            if_none_match: None,
            json_body: None,
            not_found: NotFoundKind::Item(external_id.to_owned()),
        })
        .await?;
    let (issue, raw_issue): (GhIssue, Value) = GitHubHttpClient::parse_json_with_raw(&resp.body)?;
    if is_pull_request(&issue) || !issue_belongs_to_scope(scope, &issue) {
        return Err(SourceError::ItemDeletedOrTransferred {
            external_id: external_id.to_owned(),
            message: format!("GitHub issue {external_id} is transferred or not an issue"),
        });
    }
    Ok((issue, raw_issue))
}

async fn fetch_paged_list<T: DeserializeOwned>(
    ic: &IntakeCtx<'_>,
    base_path: &str,
    optional: bool,
) -> Result<(Vec<T>, Vec<Value>), SourceError> {
    let mut page = 1u32;
    let mut parsed_all = Vec::new();
    let mut raw_all = Vec::new();
    for _ in 0..MAX_SUB_RESOURCE_PAGES {
        let not_found = if optional {
            NotFoundKind::OptionalResource
        } else {
            NotFoundKind::Item(base_path.to_owned())
        };
        let resp = ic
            .send(ApiRequest {
                method: Method::GET,
                path_and_query: format!("{base_path}?per_page=100&page={page}"),
                bearer_token: None,
                if_none_match: None,
                json_body: None,
                not_found,
            })
            .await?;
        if optional && !resp.status.is_success() {
            break;
        }
        let (parsed_page, raw_page): (Vec<T>, Vec<Value>) =
            GitHubHttpClient::parse_json_list_with_raw(&resp.body)?;
        raw_all.extend(raw_page);
        parsed_all.extend(parsed_page);
        let Some(next) = parse_link_next_page(&resp.headers) else {
            break;
        };
        page = next;
    }
    Ok((parsed_all, raw_all))
}

fn parse_repos_response(is_app: bool, body: &[u8]) -> Result<Vec<GhRepo>, SourceError> {
    if is_app {
        let wrapped: GhInstallationReposResponse = GitHubHttpClient::parse_json(body)?;
        Ok(wrapped.repositories)
    } else {
        GitHubHttpClient::parse_json(body)
    }
}

fn filter_and_map_scopes(repos: Vec<GhRepo>, query: Option<&str>) -> Vec<ExternalScope> {
    let needle = query.map(|q| q.trim().to_ascii_lowercase());
    repos
        .into_iter()
        .filter(|repo| {
            needle
                .as_deref()
                .filter(|q| !q.is_empty())
                .is_none_or(|q| repo.full_name.to_ascii_lowercase().contains(q))
        })
        .map(repo_to_scope)
        .collect()
}

fn build_changed_items_page(
    resp: &ApiResponse,
    request: ChangedItemsRequest<'_>,
    manifest: &IntegrationProviderManifest,
) -> Result<ChangedItemsPage, SourceError> {
    let etag = header_str(&resp.headers, "etag")
        .map(ToOwned::to_owned)
        .or_else(|| request.cursor.etag.clone());
    if resp.status == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(ChangedItemsPage {
            items: Vec::new(),
            next_cursor: None,
            has_more: false,
            not_modified: true,
            etag,
            high_water_updated_at: request.cursor.since_timestamp,
        });
    }
    let raw_items: Vec<GhIssue> = GitHubHttpClient::parse_json(&resp.body)?;
    let mut items = Vec::new();
    let mut high_water = request.cursor.since_timestamp;
    for issue in raw_items {
        if is_pull_request(&issue) {
            continue;
        }
        let summary = issue_to_summary(request.scope, &issue, manifest)?;
        if high_water.is_none_or(|prev| summary.updated_at > prev) {
            high_water = Some(summary.updated_at);
        }
        items.push(summary);
    }
    let next_page = parse_link_next_page(&resp.headers);
    Ok(ChangedItemsPage {
        items,
        has_more: next_page.is_some(),
        next_cursor: next_page.map(|p| p.to_string()),
        not_modified: false,
        etag,
        high_water_updated_at: high_water,
    })
}

fn build_issues_query(request: ChangedItemsRequest<'_>, page: u32, per_page: u32) -> String {
    let state = if request.filters.include_closed {
        "all"
    } else {
        "open"
    };
    let mut params = vec![
        ("state", state.to_owned()),
        ("sort", "updated".to_owned()),
        ("direction", "desc".to_owned()),
        ("per_page", per_page.to_string()),
        ("page", page.to_string()),
    ];
    if let Some(since) = request.cursor.effective_since()
        && let Ok(formatted) = since.format(&Rfc3339)
    {
        params.push(("since", formatted));
    }
    if !request.filters.labels.is_empty() {
        params.push(("labels", request.filters.labels.join(",")));
    }
    encode_query_string(&params)
}

pub(crate) fn parse_page_cursor(cursor: Option<&str>) -> Result<u32, SourceError> {
    let raw = cursor.map(str::trim).unwrap_or_default();
    if raw.is_empty() {
        return Ok(1);
    }
    match raw.parse::<u32>() {
        Ok(page) if page >= 1 => Ok(page),
        _ => Err(SourceError::InvalidInput {
            field: "cursor",
            message: format!("GitHub page cursor must be a positive integer, got '{raw}'"),
        }),
    }
}
