/*
 * Transport adapter for the Checklist web frontend.
 *
 * WebHost serves the private Nalgrove browser site: same-origin fetch with the host-only session cookie, the
 * page-memory CSRF token on owner writes, and `/v1/events` SSE. The desktop WKWebView shell installs its own
 * verified bridge via `useHost(...)` during startup (`desktop-host.js`).
 */

const csrfFormat = /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/;
const writeHeaders = {"Content-Type": "application/json"};
export const writeMethods = new Set(["human_request_answer", "human_request_snooze", "human_request_cancel", "message_send"]);

/** The fetch options every application request uses on the browser site. */
export const applicationFetch = {
  mode: "cors", credentials: "same-origin", cache: "no-store", redirect: "error",
};

function commandPath(method) {
  if (!writeMethods.has(method)) throw new Error("Unsupported Checklist owner command");
  return `/v1/commands/${method}`;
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

  /** POST one owner command with the exact gateway contract: JSON, CSRF header, no redirects. */
  write({method, projectId, args, commandId, csrf, signal}) {
    if (typeof csrf !== "string" || !csrfFormat.test(csrf)) throw new Error("Checklist session is not ready");
    return this.fetch(commandPath(method), {
      ...applicationFetch,
      method: "POST",
      headers: {...writeHeaders, "X-Checklist-CSRF": csrf},
      body: JSON.stringify({project_id: projectId, args, command_id: commandId}),
      signal,
    });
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
