# Choose an external source for a Checklist project

In the Mac app, open **Settings → Integrations** to connect an account or check its access. Connecting an account leaves all projects unlinked until you choose a source for each one. Existing links stay in place.

1. Select the Checklist project in the project picker. Open **Project Settings → Work → Integrations**.
2. Choose **Add link…** and check the Checklist project name. Pick the connected account, even if only one appears. For Fleet Gitea, check the host beside the account.
3. Choose the **Organization or owner** for GitHub or Gitea. Personal repositories appear under the owner’s login. For Sentry choose the **Organization**. Load more entries if needed.
4. Choose a repository or Sentry project. Search within the selected organization or load another page. A suggestion still needs your selection. A source already linked to a project is unavailable for a second link.
5. Review the full source name and the destination. Choose the Epic and whether to import all open items or only new ones. Review the preview, external updates and **Check now after saving**. Choose **Save link** to confirm. Cancel leaves the project unchanged.

If no accounts appear, check the connection under **Settings → Integrations**. If a source is missing, check that the account can read it and refresh the project panel. If the preview fails, retry before saving. A changed selection invalidates the previous preview. You can still inspect, edit or remove existing links in **Settings → Integrations**. The browser remains read-only for integrations.

## Client compatibility

Update the server before enabling new links in the Mac client. The owner client uses `integration_scopes_list` with `organizations_only=true` for organization discovery. Project settings send the connection and project IDs and use the selected organization’s `id` as `organization` when listing sources. Account setup lists organizations and a read-only page of accessible sources without a project ID, organization filter or remotes. Use **Load more** to continue. Only source discovery in project settings includes sanitized workspace remotes. The two lists have separate cursors.

Existing scope requests without either new field retain their format. GitHub and Gitea keep the canonical `owner/repository` value and Sentry keeps `organization/project`. No link migration is needed. Earlier servers reject the new query fields. The client requires an organization response and never treats an unfiltered scope list as authorization to pick an owner.
