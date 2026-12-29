//! Gitea credential validation, scope paging and incremental issue listing.

mod full_item;

use checklist_integration_core as core;
use time::format_description::well_known::Rfc3339;

use crate::http::{
    GiteaRequest, GiteaTransport, MissingPolicy, build_query, compute_next_page, read_header,
};
use crate::normalize::{
    is_gitea_pull_request, map_issue_summary, map_repo_to_scope, split_owner_repo,
};
use crate::wire::{GiteaIssue, GiteaRepo, GiteaRepoSearchResponse, GiteaUser};

pub(crate) use full_item::fetch_gitea_item_full;

pub(crate) async fn validate_gitea_credential(
    transport: &GiteaTransport,
    ctx: &core::EdgeRequestContext,
    credential: &core::ResolvedCredential,
) -> Result<core::ValidatedAccount, core::SourceError> {
    if let Some(exp) = credential.expires_at
        && exp <= ctx.observed_at
    {
        return Err(core::SourceError::CredentialExpired {
            expired_at: Some(exp),
            message: "Gitea access token has expired".to_owned(),
        });
    }
    let host = transport.resolve_host(ctx, credential)?;
    let user_req = GiteaRequest::get("/user".to_owned(), MissingPolicy::Scope("user".to_owned()));
    let user_resp = transport.send(ctx, credential, user_req).await?;
    let user_scopes = read_header(&user_resp.headers, "x-oauth-scopes")
        .map(validate_oauth_scope_list)
        .transpose()?;
    let user: GiteaUser = GiteaTransport::decode_json(&user_resp.body)?;
    let repo_req = GiteaRequest::get(
        "/user/repos?limit=1&page=1".to_owned(),
        MissingPolicy::Scope("repositories".to_owned()),
    );
    let repo_probe = transport.send(ctx, credential, repo_req).await?;
    let (granted_scopes, permission_summary) = match user_scopes {
        Some(granted) => (
            granted,
            "Gitea token verified (read:repository, write:issue). Comments appear as this user."
                .to_owned(),
        ),
        None => resolve_gitea_scopes(transport, ctx, credential, &repo_probe.headers).await?,
    };
    Ok(core::ValidatedAccount {
        account_display: format!("@{}", user.login),
        host: host.clone(),
        resolved_api_host: Some(host),
        granted_scopes,
        missing_permissions: Vec::new(),
        permission_summary,
        expires_at: credential.expires_at,
    })
}

async fn resolve_gitea_scopes(
    transport: &GiteaTransport,
    ctx: &core::EdgeRequestContext,
    credential: &core::ResolvedCredential,
    repo_headers: &reqwest::header::HeaderMap,
) -> Result<(Vec<String>, String), core::SourceError> {
    if let Some(raw) = read_header(repo_headers, "x-oauth-scopes") {
        let granted = validate_oauth_scope_list(raw)?;
        return Ok((
            granted,
            "Gitea token verified (read:repository, write:issue). Comments appear as this user."
                .to_owned(),
        ));
    }
    // Gitea 28.4.0 omits `x-oauth-scopes` on token responses: probe issue-read access so
    // tokens missing issue scope fail early, while never fabricating `write:issue`.
    let probe = transport
        .send(
            ctx,
            credential,
            GiteaRequest::get(
                "/repos/issues/search?limit=1".to_owned(),
                MissingPolicy::Optional,
            ),
        )
        .await;
    match probe {
        Ok(_) => Ok((
            vec!["read:repository".to_owned(), "read:issue".to_owned()],
            "Gitea token verified for repository and issue reads (server omitted x-oauth-scopes; write:issue verified on write-back). Comments appear as this user."
                .to_owned(),
        )),
        Err(core::SourceError::ProviderUnreachable { status: Some(404), .. }) => Ok((
            vec!["read:repository".to_owned()],
            "Gitea token verified for repository reads (server omitted x-oauth-scopes; write:issue verified on write-back). Comments appear as this user."
                .to_owned(),
        )),
        Err(err) => Err(err),
    }
}

fn validate_oauth_scope_list(raw: &str) -> Result<Vec<String>, core::SourceError> {
    let granted: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let has_repo = granted.iter().any(|s| {
        matches!(
            s.as_str(),
            "all" | "repo" | "read:repository" | "write:repository"
        )
    });
    let has_issue = granted
        .iter()
        .any(|s| matches!(s.as_str(), "all" | "repo" | "write:issue"));
    let mut missing = Vec::new();
    if !has_repo {
        missing.push("read:repository".to_owned());
    }
    if !has_issue {
        missing.push("write:issue".to_owned());
    }
    if !missing.is_empty() {
        return Err(core::SourceError::PermissionMissing {
            missing_permissions: missing,
            message: "Gitea token is missing required scopes".to_owned(),
        });
    }
    Ok(granted)
}

pub(crate) async fn list_gitea_scopes(
    transport: &GiteaTransport,
    ctx: &core::EdgeRequestContext,
    credential: &core::ResolvedCredential,
    query: Option<&str>,
    cursor: Option<&str>,
    limit: u32,
) -> Result<core::ScopePage, core::SourceError> {
    let host = transport.resolve_host(ctx, credential)?;
    let page = parse_page_number(cursor)?;
    let per_page = limit.clamp(1, 50);
    let trimmed_query = query.map(str::trim).filter(|q| !q.is_empty());
    let (api_path, is_search) = match trimmed_query {
        Some(q) => {
            let qs = build_query(&[
                ("q", q.to_owned()),
                ("limit", per_page.to_string()),
                ("page", page.to_string()),
            ]);
            (format!("/repos/search?{qs}"), true)
        }
        None => (format!("/user/repos?limit={per_page}&page={page}"), false),
    };
    let resp = transport
        .send(
            ctx,
            credential,
            GiteaRequest::get(api_path, MissingPolicy::Scope("repositories".to_owned())),
        )
        .await?;
    let repos = decode_repo_list(&resp.body, is_search)?;
    let returned = repos.len();
    let scopes = filter_scopes(repos, trimmed_query, &host);
    let next_page = compute_next_page(&resp.headers, page, per_page, returned);
    Ok(core::ScopePage {
        scopes,
        has_more: next_page.is_some(),
        next_cursor: next_page.map(|n| n.to_string()),
    })
}

fn decode_repo_list(body: &[u8], is_search: bool) -> Result<Vec<GiteaRepo>, core::SourceError> {
    if is_search {
        let wrapped: Option<GiteaRepoSearchResponse> = GiteaTransport::decode_json(body)?;
        Ok(wrapped.and_then(|resp| resp.data).unwrap_or_default())
    } else {
        GiteaTransport::decode_json_list(body)
    }
}

fn filter_scopes(
    repos: Vec<GiteaRepo>,
    query: Option<&str>,
    host: &str,
) -> Vec<core::ExternalScope> {
    let needle = query.map(str::to_ascii_lowercase);
    repos
        .into_iter()
        .filter(|repo| {
            needle
                .as_deref()
                .is_none_or(|q| repo.full_name.to_ascii_lowercase().contains(q))
        })
        .map(|repo| map_repo_to_scope(repo, host))
        .collect()
}

pub(crate) async fn list_gitea_changed_items(
    transport: &GiteaTransport,
    ctx: &core::EdgeRequestContext,
    credential: &core::ResolvedCredential,
    request: core::ChangedItemsRequest<'_>,
) -> Result<core::ChangedItemsPage, core::SourceError> {
    let (owner, repo) = split_owner_repo(request.scope)?;
    let page = parse_page_number(request.cursor.opaque_cursor.as_deref())?;
    let per_page = request.limit.clamp(1, 50);
    let query = build_issue_list_query(request, page, per_page);
    let if_none_match = request
        .cursor
        .opaque_cursor
        .is_none()
        .then(|| request.cursor.etag.clone())
        .flatten();
    let req = GiteaRequest::get_conditional(
        format!("/repos/{owner}/{repo}/issues?{query}"),
        if_none_match,
        MissingPolicy::Scope(request.scope.canonical_id.clone()),
    );
    let resp = transport.send(ctx, credential, req).await?;
    let etag = read_header(&resp.headers, "etag")
        .map(ToOwned::to_owned)
        .or_else(|| request.cursor.etag.clone());
    if resp.status == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(core::ChangedItemsPage {
            items: Vec::new(),
            has_more: false,
            next_cursor: None,
            not_modified: true,
            etag,
            high_water_updated_at: request.cursor.since_timestamp,
        });
    }
    decode_changed_issues_page(transport, request, &resp, (page, per_page), etag)
}

fn decode_changed_issues_page(
    transport: &GiteaTransport,
    request: core::ChangedItemsRequest<'_>,
    resp: &crate::http::GiteaResponse,
    (page, per_page): (u32, u32),
    etag: Option<String>,
) -> Result<core::ChangedItemsPage, core::SourceError> {
    let raw_issues: Vec<GiteaIssue> = GiteaTransport::decode_json_list(&resp.body)?;
    let raw_len = raw_issues.len();
    let mut items = Vec::with_capacity(raw_len);
    let mut high_water = request.cursor.since_timestamp;
    for issue in raw_issues.into_iter().filter(|i| !is_gitea_pull_request(i)) {
        let summary = map_issue_summary(request.scope, &issue, &transport.manifest)?;
        if high_water.is_none_or(|prev| summary.updated_at > prev) {
            high_water = Some(summary.updated_at);
        }
        items.push(summary);
    }
    let next_page = compute_next_page(&resp.headers, page, per_page, raw_len);
    Ok(core::ChangedItemsPage {
        items,
        has_more: next_page.is_some(),
        next_cursor: next_page.map(|n| n.to_string()),
        not_modified: false,
        etag,
        high_water_updated_at: high_water,
    })
}

fn build_issue_list_query(
    request: core::ChangedItemsRequest<'_>,
    page: u32,
    per_page: u32,
) -> String {
    let state = if request.filters.include_closed {
        "all"
    } else {
        "open"
    };
    let mut pairs = vec![
        ("state", state.to_owned()),
        ("type", "issues".to_owned()),
        ("limit", per_page.to_string()),
        ("page", page.to_string()),
    ];
    if let Some(ts) = request
        .cursor
        .effective_since()
        .and_then(|t| t.format(&Rfc3339).ok())
    {
        pairs.push(("since", ts));
    }
    if !request.filters.labels.is_empty() {
        pairs.push(("labels", request.filters.labels.join(",")));
    }
    build_query(&pairs)
}

pub(crate) fn parse_page_number(cursor: Option<&str>) -> Result<u32, core::SourceError> {
    let Some(raw) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(1);
    };
    let page = raw
        .parse::<u32>()
        .map_err(|_| core::SourceError::InvalidInput {
            field: "cursor",
            message: format!("invalid Gitea page cursor '{raw}'"),
        })?;
    if page == 0 {
        return Err(core::SourceError::InvalidInput {
            field: "cursor",
            message: "Gitea page cursor must be >= 1".to_owned(),
        });
    }
    Ok(page)
}
