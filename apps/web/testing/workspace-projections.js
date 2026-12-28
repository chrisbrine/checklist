import {projectSelector} from "../routes.js";

/** Valid shared page responses and their matching decoder scopes. */
export function workspaceProjections(project, page) {
  return [
    ["decodeProjectDetail", {schema_version: 1, item: {id: project, selector: projectSelector(project), name: "Project",
      revision: "3", archived: false, brief: "Brief", pinned_decisions: [{id: "d1", text: "Decision"}], icon: null}}, {project_id: project}],
    ["decodeAgentsRoster", page([{project_id: project, id: "machine", label: "Mac", session_count: "1"}], {project_id: null}),
      {allowed_projects: [project]}],
    ["decodeAgents", page([{id: "agent", project_id: project, machine_id: "machine", label: "Claude", provider: "claude",
      lifecycle: "active", role: "implementer", observation: "observed"}]), {project_id: project, machine_id: "machine"}],
    ["decodeAgentReceived", page([{id: "receipt", project_id: project, session_id: "agent", task_id: null, message_id: "m1",
      sender: "owner", origin: "owner", kind: "note", created_at: "2026-12-01T00:00:00Z", text_preview: "Hello", truncated: false,
      delivery_state: "queued", acknowledged_at: null}], {parent_id: "agent"}), {project_id: project, parent_id: "agent"}],
    ["decodeWorkspaceActivity", {schema_version: 1, workspace_version: 1, surface: "activity", project_id: null,
      rows: [{id: "evt", project_id: project, kind: "ticket_updated", created_at: "2026-12-01T00:00:00Z", data: {reason: "Ready"}, task_id: "ticket"}],
      total: "1", has_more: false, next_cursor: null, previous_cursor: null}, {allowed_projects: [project]}],
    ["decodeWorkspaceOverview", {schema_version: 1, workspace_version: 1, surface: "overview", groups: {
      project_counts: {rows: [{id: project, project_id: project, ticket_count: "2"}], total: "1", has_more: false, next_cursor: null, previous_cursor: null}}},
      {allowed_projects: [project]}],
    ["decodeWorkspaceOverviewGroup", {schema_version: 1, workspace_version: 1, surface: "recent_reviews",
      rows: [{project_id: project, id: "rev", task_id: "ticket", key: "CL-1", title: "Review", verdict: "pass", created_at: "2026-12-01T00:00:00Z"}],
      total: "1", has_more: false, next_cursor: null, previous_cursor: null}, {allowed_projects: [project], surface: "recent_reviews"}],
    ["decodeWorkspaceSummary", {schema_version: 1, tickets_page: {tickets_available: false, requests_available: true, matched_count: "0", tasks: [],
      overview_request_count: "1", overview_requests: [{project_id: project, id: "ask", kind: "request", title: "Question", state: "open",
        project_name: "Project"}], previous_cursor: null, next_cursor: null, has_more: false}}, {allowed_projects: [project]}],
  ];
}
