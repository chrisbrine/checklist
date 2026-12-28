# Choosing an integration organization in project settings

Authorizing a connection does not select an organization. The trusted owner
client can populate the picker from the existing HTTP query after authorization,
then list repositories or projects when the owner chooses an organization.
Both reads are side-effect free. Previewing and saving a link still require
their own checks.

## List accessible organizations

```http
GET /v1/queries/integration_scopes_list?connection_id=conn-1&organizations_only=true&limit=50
```

The response contains only the connection and provider identifiers, page
information and organization labels. Use the stable `id` for selection.

```json
{
  "data": {
    "connection_id": "conn-1",
    "provider_id": "github",
    "organizations": [{"id": "acme", "display_name": "Acme"}],
    "has_more": true,
    "next_cursor": "<opaque cursor>"
  }
}
```

## List scopes for the selection

```http
GET /v1/queries/integration_scopes_list?connection_id=conn-1&project_id=proj-a&organization=acme&query=mobile
```

This returns the usual `scopes`, `suggestions`, visible linked-project
annotations and page fields. Canonical scope IDs have the form `owner/repo`
or `org/project`. Owner matching is exact and ASCII case-insensitive. Supply
one owner slug without a slash. Combining it with `organizations_only=true`
is invalid.

Both options require the trusted owner route. An optional `project_id`
requires access to that project. The agent MCP schema is unchanged.
Omitting both options preserves the existing scope query and its permissions.
The private edge uses a distinct discovery operation so an older edge cannot
silently return unfiltered results.

## Pagination and authority

- Optional `query` filters results. The default `limit` is 50, bounded to
  1–100 and capped at 50 on Gitea. A page may be empty after filtering.
  Continue while `has_more` is true, passing the URL-encoded `next_cursor` as
  `cursor`. Merge organizations by ID across pages, since a membership can
  also appear as a repository owner. The last page omits `next_cursor`.
- Keep every other input unchanged during pagination. Discovery cursors are
  bound to the owner session, optional project grant, connection revision,
  provider, host and request parameters. Discard old responses and restart
  when the selection, grant, session or connection changes.
- GitHub user tokens and Gitea credentials enumerate memberships followed by
  accessible repository owners, including personal accounts. Repository-only
  grants can still discover owners. Repository filtering uses authenticated
  repository pages and never requests a global search.
- A GitHub App pinned to one installation stays within that installation.
  An unbound app lists eligible, active installations and resolves the
  selected owner before using an installation token. Validation keeps the
  app identity independent of any installation.
- Sentry validation reports a neutral account. When Sentry omits token
  permissions, validation probes for project access until one organization
  succeeds. A local denial allows the next organization or page to be checked.
  Authentication failures and explicit missing token permissions still fail.
  The edge resolves the chosen slug against the current credential and checks
  its allowlisted regional host. Project continuations must still match that organization and region.
  Explicit Sentry organization and unbound GitHub App installation lookups
  stop after 32 provider pages and fail closed if unresolved.

Sentry Cloud identifies a project by its organization and project slugs.
A regional address controls API routing. Link annotations, duplicate checks
and preview use the same project across regional and neutral accounts.
Existing links retain their stored host as part of the imported item identity,
including after removal and relinking. New scopes use `sentry.io` as the
storage key. Code hosts continue to distinguish repositories by server.
