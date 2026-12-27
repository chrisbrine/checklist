import assert from "node:assert/strict";
import {installDom} from "./fake-dom.js";
import {loadWebCore} from "./web-core.js";
import {Workspace} from "../live.js";
import {projectSelector} from "../routes.js";

installDom();
const {App} = await import("../app.js");
export const {ui} = await import("../layout.js");
export const {core, skip} = await loadWebCore();

export const project = "project.facets";
export const otherProject = "project.other";
export const selector = projectSelector(project);
export const otherSelector = projectSelector(otherProject);
export const projects = [
  {id: project, selector, name: "Facets", tickets_readable: true},
  {id: otherProject, selector: otherSelector, name: "Other", tickets_readable: true},
];
export const jsonHeaders = {"Content-Type": "application/json"};
export const emptyFacets = {statuses: [], tags: [], epics: [], triages: []};

export const wrap = data => JSON.stringify({data});
export const okJson = (data, etag = null) => new Response(wrap(data), {status: 200, headers: etag ? {...jsonHeaders, ETag: etag} : jsonHeaders});
export const optionTexts = name => (ui.toolbar.querySelector(`[data-key="filter:${name}"]`)?.querySelectorAll("option") ?? []).map(o => o.textContent);

export function makeFacets(label, {withEpic = true, projectId = project} = {}) {
  return {
    statuses: [{id: `st-${label}`, project_id: projectId, name: `Status ${label}`, revision: "1", category: "queued", color: null, sort_order: "1", retired: false}],
    tags: [{id: `tag-${label}`, project_id: projectId, name: `Tag ${label}`, revision: "1", category: null, color: null, sort_order: "1", retired: false}],
    epics: withEpic ? [{id: "ep-1", project_id: projectId, name: `Epic ${label}`}] : [],
    triages: [{id: "tr-1", project_id: projectId, name: `Triage ${label}`}],
  };
}

export function makeTicket(n, overrides = {}) {
  return {
    id: `t-${n}`, project_id: project, key: `FC-${n}`, title: `Ticket ${n}`, revision: "1",
    status_id: "st-v1", status_name: "Queued", status_category: "queued", kind: null, readiness: "ready",
    priority: "normal", epic_id: "ep-1", triage_id: null, planned_assignee: null, actual_assignee: null,
    tags: [], archived: false, updated_at: "2026-12-16T00:00:00Z", order: String(n), ...overrides,
  };
}

export function makeTicketPage(units, {hasMore = false, cursor = null, matched = null, facets = emptyFacets, projectId = project} = {}) {
  const count = String(matched ?? units.length);
  return {
    schema_version: 1,
    tickets_page: {
      project_id: projectId, has_more: hasMore, next_cursor: cursor, facets, units,
      counts: {scoped: count, matched: count, categories: [{category: "queued", count}]},
    },
  };
}

export function ticketSection(path, row) {
  const section = path.split("?")[0].split("/").at(-1);
  if (!["relations", "requests"].includes(section) || !path.includes(`/tickets/${row.id}/`)) return null;
  return okJson({schema_version: 1, project_id: row.project_id, parent_id: row.id, rows: [], has_more: false, next_cursor: null});
}

export async function waitFor(check, attempts = 80) {
  for (let i = 0; i < attempts; i += 1) {
    if (check()) return;
    await new Promise(resolve => setTimeout(resolve, 10));
  }
  assert.fail("timed out waiting for live reconciliation");
}

export function makeLiveHarness(t, respond) {
  const calls = [];
  let push = null, bootCount = 0;
  t.mock.method(globalThis, "fetch", async (url, init = {}) => {
    const path = String(url);
    calls.push(path);
    if (path === "/v1/projects") return okJson({projects, has_more: false});
    if (path === "/v1/events") {
      return new Response(new ReadableStream({
        start(controller) {
          push = frame => controller.enqueue(new TextEncoder().encode(frame));
          push(`event: ready\nid: r-${bootCount}\ndata: {}\n\n`);
          init.signal?.addEventListener("abort", () => { try { controller.close(); } catch {} }, {once: true});
        },
      }), {status: 200, headers: {"Content-Type": "text/event-stream"}});
    }
    return respond(path, init);
  });
  const app = new App({...core, decodeChange: text => text}, () => {});
  app.loadIcon = async () => {};
  app.session = {
    active: true,
    bootstrap: async () => ({events_covered: true, event_cursor: `boot-${++bootCount}`, projects}),
    protect: async (_signal, fn) => fn(),
    clear: () => {},
  };
  app.adopt(projects, false);
  app.state.surface = "project";
  app.state.project = project;
  const workspace = new Workspace(app);
  return {app, workspace, calls, send: frame => push(frame), bootCount: () => bootCount};
}
