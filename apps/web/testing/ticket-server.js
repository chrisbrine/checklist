/* Test-only: local gateway stand-in for shared Tickets, Epics and Triages reads (CL-864 T0).
 * Reads canonical example replies from server/crates/checklist-web-core/tests/ticket-replies/ when present,
 * enforces passesEdge() on every request, and honors cacheability (no ETag / no 304 on Note, NoteDeliveries and TicketSources). */
import {existsSync, readFileSync} from "node:fs";
import {createHash} from "node:crypto";
import {fileURLToPath} from "node:url";
import {join} from "node:path";
import {projectSelector} from "../routes.js";
import {isUncacheableTicketRoute} from "../ticket-routes.js";
import {passesEdge} from "./edge.js";

export const defaultProject = "proj-demo";
const fixturesRoot = fileURLToPath(new URL("../../../server/crates/checklist-web-core/tests/ticket-replies/", import.meta.url));
const pageLimit = 50;
const now = "2026-12-26T18:00:00Z";

function defaultFixtures(project = defaultProject) {
  const ref = {id: "task-2", project_id: project, key: "CL-102", title: "Prerequisite", status_name: "In progress", status_category: "active"};
  const batch = {id: "batch-1", project_id: project, triage_id: "triage-1", name: "Batch 1", phase: "review", state: "open", member_count: "1", created_at: now, submitted_at: null, finished_at: null};
  const sub = {id: "sub-1", project_id: project, task_id: "task-1", is_current: true, kind: "files", author: "Painter", created_at: now, file_count: "1", check_count: "1", has_playtest: false};
  return {
    "project-more": {id: project, selector: projectSelector(project), name: "Demo Project", revision: "1", archived: false, brief: "Demo", pinned_decisions: [], icon: null, default_view: {group_by: "status", order_by: "manual"}},
    "triage-stays": [{id: "stay-1", project_id: project, triage_id: "triage-1", ticket: ref, joined_at: now, join_reason: "Added", exited_at: null, exit_reason: null, actor: "Painter"}],
    "triage-batches": [batch],
    "batch-detail": {summary: batch, reason: null, members: [{ticket: ref, state: "pending", verdict: null, reason: null}], more_members: null, dispatch: null, disposition: null, facts: [{name: "Revision", value: "1"}]},
    "ticket-requests": [{id: "req-1", project_id: project, task_id: "task-1", revision: "1", form_revision: "1", kind: "request", target_id: null, round_id: null, title: "Clarify scope", status: "open", blocking: true, created_at: now}],
    "ticket-health": {task_id: "task-1", project_id: project, warnings: [], wait: null, wait_due_at: null, check_open: false, last_sign_at: now, quiet_after: null, conversations: [{label: "Painter", provider: "codex", role: "implementer", lifecycle: "active", observation: "observed"}]},
    "earlier-files": [{id: "att-old-1", project_id: project, task_id: "task-1", revision: "2", name: "draft.png", size: "1024", description: "Replaced", added_at: now, unlinked_at: now, can_restore: true, reason: null}],
    "ticket-sources": [{id: "src-standalone", project_id: project, task_id: "task-1", submission_id: null, state: "completed", kind: "check", result: "pass", started_at: now, finished_at: now, facts: [{name: "Commit", value: "abc123"}]}],
    submissions: [sub],
    "submission-detail": {summary: sub, decision: null, files: [{attachment_id: "att-1", name: "report.txt", version: "1", sha256: "a".repeat(64), availability: "available", role: "log"}], checks: [{name: "unit", result: "pass", detail: null}], measures: [], playtest: null, sources: [], facts: [{name: "Manifest", value: "m-1"}]},
    "note-detail": {id: "msg-1", project_id: project, parent: "ticket", parent_id: "task-1", author: "Owner", origin: "owner", created_at: now, purpose: null, action_requested: null, reply_state: null, text: "Looks good", content_json: null, content_verified: true, is_own: true, revision_state: null, revisions: [], more_revisions: false, related: [], files: [], request_id: null},
    "note-deliveries": [{id: "del-1", message_id: "msg-1", recipient: "Painter", role: "implementer", state: "queued", created_at: now, queued_at: now, acknowledged_at: null, addressed_at: null, waived_at: null, steps: []}],
    "triage-history": [{id: "msg-triage-1", project_id: project, task_id: null, triage_id: "triage-1", kind: "message", event: "message_saved", actor: "Owner", origin: "owner", occurred_at: now, text_preview: "Triage update", truncated: false, delivery_state: "queued"}],
    "archived-projects": [{id: "archived-one", selector: projectSelector("archived-one"), name: "Archived project", revision: "1", archived: true, tickets_readable: true}],
  };
}

/** Load an example reply JSON from T0's server fixture directory if present, else null. */
export function loadExampleReply(name, dir = fixturesRoot) {
  const path = join(dir, `${name}.json`);
  return existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : null;
}

const strongTag = body => `"${createHash("sha256").update(body).digest("hex").slice(0, 16)}"`;
const refused = (status, code) => ({status, headers: {"Content-Type": "application/json"}, body: JSON.stringify({error: {code}})});

function jsonReply(pathname, payload, headers = {}) {
  const body = JSON.stringify(payload && Object.hasOwn(payload, "data") ? payload : {data: payload});
  const cacheable = !isUncacheableTicketRoute(pathname);
  const etag = cacheable ? strongTag(body) : null;
  if (cacheable && headers["If-None-Match"] && headers["If-None-Match"] === etag) {
    return {status: 304, headers: {ETag: etag, "Cache-Control": "no-store"}, body: ""};
  }
  return {status: 200, headers: {"Content-Type": "application/json", "Cache-Control": "no-store", ...(etag ? {ETag: etag} : {})}, body};
}

/** In-memory test server answering the CL-864 T0 read routes with edge gating and ETag semantics. */
export class TicketTestServer {
  version = 1;
  reads = [];
  oldServer = false;

  constructor({project = defaultProject, fixtures = null, fixtureDir = fixturesRoot} = {}) {
    this.project = project;
    this.selector = projectSelector(project);
    this.defaults = defaultFixtures(project);
    this.fixtures = {...(fixtures ?? {})};
    this.fixtureDir = fixtureDir;
  }

  #fixture(name) {
    if (Object.hasOwn(this.fixtures, name)) return this.fixtures[name];
    return loadExampleReply(name, this.fixtureDir) ?? this.defaults[name];
  }

  #page(pathname, parentId, source, url, headers) {
    const rows = Array.isArray(source) ? source : source?.data?.rows ?? source?.rows ?? [];
    const cursor = url.searchParams.get("cursor");
    let start = 0;
    if (cursor) {
      const [ver, at] = cursor.split("-").map(Number);
      if (ver !== this.version || !Number.isInteger(at) || at < 0) return refused(409, "CURSOR_RESET");
      start = at;
    }
    const limit = Math.min(pageLimit, Number(url.searchParams.get("limit")) || pageLimit);
    const slice = rows.slice(start, start + limit);
    const next = start + slice.length < rows.length ? `${this.version}-${start + slice.length}` : null;
    return jsonReply(pathname, {schema_version: 1, project_id: this.project, parent_id: parentId, rows: slice, has_more: next !== null, next_cursor: next}, headers);
  }

  #detail(pathname, source, headers) {
    const payload = source && Object.hasOwn(source, "data") ? source : {schema_version: 1, item: source};
    return jsonReply(pathname, payload, headers);
  }

  /** Answer one raw target path + query string (enforcing `passesEdge` first). */
  answer(target, headers = {}) {
    this.reads.push(target);
    if (!passesEdge(target)) return {status: 404, headers: {}, body: ""};
    const url = new URL(target, "https://checklist.invalid");
    const {pathname} = url;
    if (pathname === "/v1/projects" && url.searchParams.get("state") === "archived") {
      return this.#page(pathname, null, this.#fixture("archived-projects"), url, headers);
    }
    const prefix = `/v1/projects/${this.selector}`;
    if (!pathname.startsWith(prefix)) return refused(403, "FORBIDDEN");
    const rest = pathname.slice(prefix.length);
    if (this.oldServer && (/^\/(triages\/[^/]+\/|batches\/|messages\/)/.test(rest) || /^\/tickets\/[^/]+\/(requests|health|earlier-files|sources|submissions)/.test(rest))) {
      return refused(404, "NOT_FOUND");
    }
    return this.#dispatch(pathname, rest, url, headers);
  }

  #dispatch(pathname, rest, url, headers) {
    if (!rest) return url.searchParams.get("more") === "1" ? this.#detail(pathname, this.#fixture("project-more"), headers) : refused(404, "NOT_FOUND");
    const [head, id, sub, item] = rest.split("/").filter(Boolean).map(decodeURIComponent);
    if (head === "history") return this.#historySub(pathname, url, headers);
    if (!id) return refused(404, "NOT_FOUND");
    const routes = {
      triages: () => this.#triageSub(pathname, id, sub, url, headers),
      batches: () => (!sub ? this.#detail(pathname, this.#fixture("batch-detail"), headers) : refused(404, "NOT_FOUND")),
      messages: () => this.#messageSub(pathname, id, sub, url, headers),
      tickets: () => this.#ticketSub(pathname, id, sub, item, url, headers),
    };
    return routes[head] ? routes[head]() : refused(404, "NOT_FOUND");
  }

  #historySub(pathname, url, headers) {
    const triageId = url.searchParams.get("triage_id");
    return triageId ? this.#page(pathname, triageId, this.#fixture("triage-history"), url, headers) : refused(404, "NOT_FOUND");
  }

  #triageSub(pathname, id, sub, url, headers) {
    if (sub === "stays") return this.#page(pathname, id, this.#fixture("triage-stays"), url, headers);
    if (sub === "batches") return this.#page(pathname, id, this.#fixture("triage-batches"), url, headers);
    return refused(404, "NOT_FOUND");
  }

  #messageSub(pathname, id, sub, url, headers) {
    if (!sub) return this.#detail(pathname, this.#fixture("note-detail"), headers);
    if (sub === "deliveries") return this.#page(pathname, id, this.#fixture("note-deliveries"), url, headers);
    return refused(404, "NOT_FOUND");
  }

  #ticketSub(pathname, id, sub, item, url, headers) {
    if (sub === "requests") return this.#page(pathname, id, this.#fixture("ticket-requests"), url, headers);
    if (sub === "health") return this.#detail(pathname, this.#fixture("ticket-health"), headers);
    if (sub === "earlier-files") return this.#page(pathname, id, this.#fixture("earlier-files"), url, headers);
    if (sub === "sources") return this.#page(pathname, id, this.#fixture("ticket-sources"), url, headers);
    if (sub === "submissions" && !item) return this.#page(pathname, id, this.#fixture("submissions"), url, headers);
    if (sub === "submissions" && item) return this.#detail(pathname, this.#fixture("submission-detail"), headers);
    return refused(404, "NOT_FOUND");
  }
}
