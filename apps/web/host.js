/*
 * Transport adapter for the Checklist web frontend.
 *
 * WebHost serves the private Nalgrove browser site: same-origin fetch with the host-only session cookie, the
 * page-memory CSRF token on owner writes and staged uploads, and `/v1/events` SSE. The desktop shell installs
 * its own verified bridge via `useHost(...)` during startup.
 */

const csrfFormat = /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/;
const commandNameFormat = /^[a-z][a-z0-9_]{0,127}$/;
const writeHeaders = {"Content-Type": "application/json"};
const uploadPutFormat = /^\/v1\/web\/projects\/p1_(?:[0-9a-f]{2})+\/uploads\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const httpWritePatterns = [
  /^\/v1\/backups\/[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\/export$/,
  /^\/v1\/projects\/[^/?\\]+\/uploads(?:\/[^/?\\]+\/(?:commit|reissue))?$/,
  /^\/v1\/integrations\/(?:credentials\/stage|app-flow\/start)$/,
  /^\/v1\/auth\/(?:owner|machines)\/enrollments$/,
  /^\/v1\/auth\/issuers\/[^/?\\]+\/(?:revoke|key-approvals|host|grants)$/,
  /^\/v1\/auth\/computers\/[^/?\\]+\/rename$/,
  /^\/v1\/auth\/container-workspaces\/[^/?\\]+\/revoke$/,
  /^\/v1\/auth\/project-grants\/[^/?\\]+\/[^/?\\]+\/revoke$/,
];

export function isOwnerHttpPath(path) {
  return typeof path === "string" && httpWritePatterns.some(pattern => pattern.test(path));
}

/** Legacy core browser action names retained for backwards-compatible callers and tests. */
export const writeMethods = new Set(["human_request_answer", "human_request_snooze", "human_request_cancel", "message_send"]);

/** Host-broker, agent-only, and internal media-lease commands fenced off from browser JS. */
export const deniedBrowserCommands = new Set([
  "agent_message_send", "attachment_read", "codex_thread_start", "media_original_read",
  "session_attach_task", "source_capture_register", "t3_thread_start", "task_handoff_prepare",
]);

/** True when `method` is a valid owner command admitted on authenticated Web sessions (CL-1034). */
export function isOwnerCommandMethod(method) {
  return typeof method === "string" && commandNameFormat.test(method) && !deniedBrowserCommands.has(method);
}

/** The fetch options every application request uses on the browser site. */
export const applicationFetch = {
  mode: "cors", credentials: "same-origin", cache: "no-store", redirect: "error",
};

function commandPath(method) {
  if (!isOwnerCommandMethod(method)) throw new Error("Unsupported Checklist owner command");
  return `/v1/commands/${method}`;
}

function queryPath(name, params) {
  if (typeof name !== "string" || !commandNameFormat.test(name)) throw new Error("Unsupported Checklist owner query");
  const search = params ? new URLSearchParams(params).toString() : "";
  return search ? `/v1/queries/${name}?${search}` : `/v1/queries/${name}`;
}

function requireCsrf(csrf) {
  if (typeof csrf !== "string" || !csrfFormat.test(csrf)) throw new Error("Checklist session is not ready");
}

function writePayload(projectId, args, commandId) {
  return projectId == null ? {args, command_id: commandId} : {project_id: projectId, args, command_id: commandId};
}

/** The private browser site behind Authelia and the Checklist web gateway. */
export class WebHost {
  kind = "web";

  /** Same-origin fetch; looked up per call so the page and tests see the current global. */
  fetch(path, init) {
    return globalThis.fetch(path, init);
  }

  /** Validate `/v1/web/session` and return its CSRF token for page memory only. */
  async openSession(readSession) {
    const session = JSON.parse(await readSession());
    const csrf = session?.data?.csrf_token;
    if (typeof csrf !== "string" || !csrfFormat.test(csrf)) throw new Error("Invalid Checklist session");
    return csrf;
  }

  /** The gateway's browser receipt, checked by the WebAssembly decoder against the exact command scope. */
  decodeReceipt(core, text, scope) {
    return JSON.parse(core.decodeCommandReceipt(text, JSON.stringify(scope)));
  }

  /** POST any admitted owner command with the exact gateway contract: JSON, CSRF header, no redirects. */
  write({method, projectId, args, commandId, csrf, signal}) {
    requireCsrf(csrf);
    return this.fetch(commandPath(method), {
      ...applicationFetch,
      method: "POST",
      headers: {...writeHeaders, "X-Checklist-CSRF": csrf},
      body: JSON.stringify(writePayload(projectId, args, commandId)),
      signal,
    });
  }

  /** POST an admitted non-`/v1/commands/*` owner HTTP route (staged uploads, integrations, auth admin). */
  httpWrite({path, projectId, args, commandId, csrf, signal}) {
    requireCsrf(csrf);
    if (!isOwnerHttpPath(path)) {
      throw new Error("Unsupported Checklist owner write route");
    }
    return this.fetch(path, {
      ...applicationFetch,
      method: "POST",
      headers: {...writeHeaders, "X-Checklist-CSRF": csrf},
      body: JSON.stringify(writePayload(projectId, args, commandId)),
      signal,
    });
  }

  /** PUT staged bytes to the gateway's one-shot browser upload proxy URL. */
  uploadBytes({path, uploadToken, body, contentType = "application/octet-stream", csrf, signal}) {
    requireCsrf(csrf);
    if (typeof path !== "string" || !uploadPutFormat.test(path) || typeof uploadToken !== "string" || !uploadToken) {
      throw new Error("Unsupported Checklist upload target");
    }
    return this.fetch(path, {
      ...applicationFetch,
      method: "PUT",
      headers: {"Content-Type": contentType, "X-Checklist-CSRF": csrf, "X-Checklist-Upload-Token": uploadToken},
      body,
      signal,
    });
  }

  /** GET an admitted owner query route (`/v1/queries/<name>`). */
  ownerQuery(name, params, signal) {
    return this.fetch(queryPath(name, params), {...applicationFetch, method: "GET", signal});
  }
}

/** Default browser WebHost transport. */
export function createHost() {
  return new WebHost();
}

let active = null;

/** The page's transport, created on first use. */
export function host() {
  active ??= createHost();
  return active;
}

/** Replace the page's transport, for tests and the desktop shell's startup. */
export function useHost(next) {
  active = next;
  return next;
}
