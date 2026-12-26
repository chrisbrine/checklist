/* Provider-neutral models, safe allowlisted URL checks, glyphs and plain-English copy for CL-E14. */
import {paths} from "./routes.js";

const svgSpace = "http://www.w3.org/2000/svg";
const dnsLabel = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const controlOrSpace = /[\u0000-\u001f\u007f\s]/;
const portShape = /^[1-9][0-9]{0,4}$/;
const dayMs = 24 * 60 * 60 * 1000;

const categoryGlyphNames = {
  code_host: "code",
  error_monitor: "pulse",
  issue_tracker: "board",
  other: "link",
};

const iconShapes = {
  code: [["path", {d: "M5.5 4.2 2 8l3.5 3.8M10.5 4.2 14 8l-3.5 3.8M9 3.2 7 12.8"}]],
  pulse: [["path", {d: "M1.5 8h2.6l1.5-4 2.4 8 1.9-5.5L11.4 8h3.1"}]],
  board: [["rect", {x: 2, y: 3, width: 12, height: 10, rx: 1.6}], ["path", {d: "M5 6.4h.1M7.6 6.4h3.6M5 9.6h.1M7.6 9.6h3.6"}]],
  link: [["path", {d: "M6.6 9.4 9.4 6.6M5.4 6.4 3.6 8.2a2.5 2.5 0 0 0 3.5 3.5l1.8-1.8M10.6 9.6l1.8-1.8a2.5 2.5 0 0 0-3.5-3.5L7.1 6.1"}]],
  warning: [["path", {d: "M8 1.6 14.4 8 8 14.4 1.6 8z", fill: "currentColor", stroke: "none"}], ["path", {d: "M8 5v3.4M8 10.9v.1", class: "cut"}]],
  applied: [["circle", {cx: 8, cy: 8, r: 6.4, fill: "currentColor", stroke: "none"}], ["path", {d: "M5 8.3l2.1 2.1L11.2 6", class: "cut"}]],
  pending: [["circle", {cx: 8, cy: 8, r: 5.6}]],
};

/** Create an accessible decorative SVG sign by name (`code`, `pulse`, `board`, `link`, `warning`, `applied`, `pending`). */
export function integrationGlyph(name) {
  const make = (tag, attrs) => {
    const node = document.createElementNS(svgSpace, tag);
    for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, String(value));
    return node;
  };
  const shapes = iconShapes[name] ?? iconShapes.link;
  const svg = make("svg", {class: "glyph", viewBox: "0 0 16 16", "aria-hidden": "true"});
  svg.append(...shapes.map(([tag, attrs]) => make(tag, attrs)));
  return svg;
}

/** Generic glyph name for a registry provider category; unknown values fall back to `link`. */
export function categoryGlyphName(category) {
  return categoryGlyphNames[category] ?? "link";
}

export function categoryGlyph(category) {
  return integrationGlyph(categoryGlyphName(category));
}

function parseAuthority(authority) {
  const idx = authority.indexOf(":");
  if (idx === -1) return {host: authority, port: ""};
  const host = authority.slice(0, idx);
  const port = authority.slice(idx + 1);
  if (!portShape.test(port) || Number(port) > 65535) return null;
  return {host, port};
}

function validHostname(host) {
  if (!host || host.length > 253 || host.startsWith(".") || host.endsWith(".")) return false;
  const parts = host.split(".");
  if (parts.length < 2) return false;
  const tld = parts[parts.length - 1];
  const validTld = tld !== "localhost" && ((tld.length >= 2 && /^[a-z]+$/.test(tld)) || (tld.startsWith("xn--") && tld.length > 4));
  return validTld && parts.every(label => dnsLabel.test(label));
}

function isConfigurableHost(provider) {
  return provider?.host?.mode === "configurable"
    || Boolean(Array.isArray(provider?.host_allowlist_templates) && provider.host_allowlist_templates.includes("{host}"));
}

function matchesTemplate({host, port}, template, configurable, configuredHost) {
  if (typeof template !== "string" || !template) return false;
  if (template === "{host}") {
    if (!configurable || typeof configuredHost !== "string") return false;
    const expected = parseAuthority(configuredHost.trim().toLowerCase());
    return Boolean(expected) && expected.host === host && expected.port === port;
  }
  if (port && port !== "443") return false;
  if (template.startsWith("*.")) {
    const suffix = template.slice(2).toLowerCase();
    return host.endsWith(`.${suffix}`) && host.length > suffix.length + 1;
  }
  return template.toLowerCase() === host;
}

function parseHttpsAuthority(url) {
  if (typeof url !== "string" || !url.startsWith("https://") || controlOrSpace.test(url)) return null;
  const authority = url.slice(8).split(/[/?#]/, 1)[0];
  if (!authority || authority.includes("@")) return null;
  const parsed = parseAuthority(authority.toLowerCase());
  return parsed && validHostname(parsed.host) ? parsed : null;
}

/** Validate an outbound external URL against `https://`, strict port rules and the provider manifest's host allowlist. */
export function safeExternalUrl(url, provider, configuredHost = null) {
  const templates = provider?.host_allowlist_templates;
  const target = parseHttpsAuthority(url);
  if (!target || !Array.isArray(templates) || !templates.length) return null;
  const configurable = isConfigurableHost(provider);
  return templates.some(tpl => matchesTemplate(target, tpl, configurable, configuredHost)) ? url : null;
}

/** Normalize a providers array, map or object into a Map keyed by provider ID. */
export function providerMap(providers) {
  if (providers instanceof Map) return providers;
  const map = new Map();
  if (Array.isArray(providers)) {
    for (const item of providers) if (item?.id) map.set(item.id, item);
  } else if (providers && typeof providers === "object") {
    for (const [id, item] of Object.entries(providers)) if (item) map.set(item.id ?? id, item);
  }
  return map;
}

/** Resolve provider display metadata with safe unknown-provider fallback (never hardcoded provider names). */
export function resolveProvider(providers, providerId, fallbackName = null) {
  const manifest = providerMap(providers).get(providerId) ?? null;
  return {
    manifest,
    name: manifest?.display_name || fallbackName || "External provider",
    category: manifest?.category ?? "other",
    itemSingular: manifest?.item_noun?.singular || "item",
    itemPlural: manifest?.item_noun?.plural || "items",
    scopeSingular: manifest?.scope_noun?.singular || "source",
    hostMode: isConfigurableHost(manifest) ? "configurable" : "fixed",
  };
}

/** Format an ISO-8601 timestamp as an exact local date and time (never relative). */
export function formatLocalTime(value) {
  if (!value) return null;
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return null;
  return new Intl.DateTimeFormat(undefined, {day: "numeric", month: "short", year: "numeric", hour: "numeric", minute: "2-digit"}).format(date);
}

/** Format an ISO-8601 timestamp as a short exact local date (e.g. "24 Dec"). */
export function formatLocalDate(value) {
  if (!value) return null;
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return null;
  return new Intl.DateTimeFormat(undefined, {day: "numeric", month: "short"}).format(date);
}

function formatClock(value) {
  if (!value) return null;
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return null;
  return new Intl.DateTimeFormat(undefined, {hour: "numeric", minute: "2-digit"}).format(date);
}

const reasonBuilders = {
  credential_rejected: ({provider}) => `${provider} no longer accepts this token.`,
  credential_expired: ({expiresAt}) => (formatLocalDate(expiresAt) ? `This token expired on ${formatLocalDate(expiresAt)}.` : "This token has expired."),
  permission_missing: ({missing}) => (missing?.length ? `Missing permission: ${missing.join(", ")}.` : "This account is missing a required permission."),
  approval_pending: () => "Waiting for your organization to approve the token.",
  installation_missing: ({scope}) => `Not installed on any ${scope} yet.`,
  vault_unavailable: () => "The saved secret could not be read.",
  scope_not_found: ({scope}) => `This ${scope} was moved, deleted or hidden from the account.`,
  rate_limited: ({provider, retryAfter}) => (formatClock(retryAfter) ? `${provider} asked Checklist to wait. It continues at ${formatClock(retryAfter)}.` : `${provider} asked Checklist to wait before the next check.`),
  provider_unreachable: ({provider}) => `${provider} did not answer. The next check tries again.`,
  item_deleted_or_transferred: ({item, scope}) => `This ${item} was deleted or moved out of the linked ${scope}.`,
  attachment_access_denied: ({provider}) => `Some attachments could not be downloaded from ${provider}.`,
  attachment_too_large: () => "Some attachments were skipped because they exceeded the size limit.",
  attachment_host_disallowed: () => "Some attachments were skipped because their host is not allowed.",
  paused_after_restore: () => "Paused after a restore. Resume them in the Mac app.",
};

/** Plain-English explanation for a structured `reason_code`; never exposes raw codes or vault secret names. */
export function reasonCopy(code, context = {}) {
  const builder = reasonBuilders[code];
  if (!builder) return "This check failed. The next check tries again.";
  return builder({
    provider: context.providerName || "The external provider",
    scope: context.scopeSingular || "source",
    item: context.itemSingular || "item",
    missing: Array.isArray(context.missingPermissions) ? context.missingPermissions : [],
    expiresAt: context.expiresAt ?? null,
    retryAfter: context.retryAfterAt ?? null,
  });
}

/** True when `expiresAt` is in the future and within 14 days of `nowMs`. */
export function expiringSoon(expiresAt, nowMs = Date.now()) {
  if (!expiresAt) return false;
  const ts = new Date(expiresAt).getTime();
  return !Number.isNaN(ts) && ts > nowMs && ts - nowMs <= 14 * dayMs;
}

const waitLabels = {
  backup_capture: "Waiting for a backup to finish",
  write_admission_closed: "Waiting for maintenance to finish",
  quiescence: "Waiting for the server to finish maintenance",
};

/** Concise plain-English status line for an active check run. */
export function formatActiveRun(run) {
  if (!run) return null;
  if (run.state === "queued") return "Check starts soon";
  if (run.state === "waiting") return waitLabels[run.wait_reason] ?? "Waiting to start";
  const progress = run.links_total > 0 ? `${run.links_done ?? 0} of ${run.links_total}` : "";
  if (run.current_scope && progress) return `Checking ${run.current_scope} · ${progress}`;
  if (run.current_scope) return `Checking ${run.current_scope}`;
  return progress ? `${progress} checked` : "In progress";
}

/** Format an automatic check interval in hours (null means off). */
export function formatInterval(hours) {
  if (hours === null || hours === undefined) return "Off";
  const num = Number(hours);
  if (!Number.isFinite(num) || num <= 0) return "Off";
  if (num === 168) return "Every 7 days";
  return num === 1 ? "Every hour" : `Every ${num} hours`;
}

const plural = (count, singular, pluralWord) => `${count} ${count === 1 ? singular : pluralWord}`;

/** Format check-run or link counts, omitting zeros and never turning a failed run into "Nothing new". */
export function formatCountSummary(counts, failedRun = false) {
  const newCount = Number(counts?.new ?? 0);
  const carried = Number(counts?.carried_over ?? 0);
  const failed = Number(counts?.failed ?? 0);
  const parts = [];
  if (newCount > 0) parts.push(plural(newCount, "new ticket", "new tickets"));
  if (carried > 0) parts.push(`${carried} left for the next check`);
  if (failed > 0) parts.push(plural(failed, "link failed", "links failed"));
  if (parts.length) return parts.join(" · ");
  return failedRun ? "This check failed. The next check tries again." : "Nothing new";
}

/** Read-only browser path for `GET /v1/integrations` with closed `limit` (default 50, max 50) and `cursor` keys. */
export const integrationsPath = paths.integrations;

/** True when a decoded SSE change event belongs to the `"integration"` event family. */
export function isIntegrationEvent(change) {
  if (!change || typeof change !== "object") return false;
  const list = [change.projection, ...(Array.isArray(change.projections) ? change.projections : [])];
  return list.some(item => item === "integration" || item === "integrations");
}

/** True when a coalesced SSE invalidation batch includes integration changes. */
export function batchHasIntegration(batch) {
  if (!batch?.changes) return false;
  return [...batch.changes.values()].some(classes => classes.has("integration") || classes.has("integrations"));
}

/** Update integration availability and rail visibility flags, repainting the rail only when needed. */
export function setIntegrationsAvailability(app, supported, hasLinks) {
  app.state.integrationsSupported = supported;
  if (app.state.hasIntegrations !== hasLinks || !supported) {
    app.state.hasIntegrations = hasLinks;
    app.paintRail?.();
  }
}

const accountDefaults = {
  host: "", account_display: "", state: "unknown", reason_code: null,
  status_message: null, permission_summary: "", expires_at: null, last_checked_at: null,
};

function sanitizeAccount(acct) {
  const picked = {
    id: acct.id, provider_id: acct.provider_id,
    missing_permissions: Array.isArray(acct.missing_permissions) ? acct.missing_permissions : [],
    observed_at: firstDefined(acct.observed_at, acct.last_checked_at, acct.updated_at) ?? null,
  };
  for (const [key, fallback] of Object.entries(accountDefaults)) picked[key] = acct[key] ?? fallback;
  return picked;
}

const linkDefaults = {
  host: "", external_scope: "", scope_url: null, visibility: "private",
  epic_mode: "create_on_first_item", epic_id: null, start_mode: "all_open",
  state: "active", health_state: "healthy", last_error_code: null,
};

const firstDefined = (...values) => values.find(value => value !== undefined && value !== null);

function sanitizeLink(link) {
  const picked = {
    id: link.id, connection_id: link.connection_id, provider_id: link.provider_id, project_id: link.project_id,
    start_mode_locked: Boolean(link.start_mode_locked),
    scope_display: firstDefined(link.scope_display, link.external_scope, ""),
    epic_name: firstDefined(link.epic_name, link.epic_name_template) ?? null,
    activity_notes_enabled: firstDefined(link.activity_notes_enabled, link.activity_notes, true),
    last_run_summary: firstDefined(link.last_run_summary, link.last_result) ?? null,
  };
  for (const [key, fallback] of Object.entries(linkDefaults)) picked[key] = link[key] ?? fallback;
  return picked;
}

function filterRun(run, allowed) {
  if (!run || typeof run !== "object") return null;
  if (!allowed) return run;
  const results = Array.isArray(run.per_link_results) ? run.per_link_results.filter(r => allowed.has(r.project_id)) : [];
  return {...run, per_link_results: results};
}

function filterVisibleLinks(rawLinks, allowed) {
  if (!Array.isArray(rawLinks)) return [];
  return rawLinks.filter(link => link && !link.removed_at && (!allowed || allowed.has(link.project_id))).map(sanitizeLink);
}

function filterVisibleAccounts(rawAccounts, links) {
  if (!Array.isArray(rawAccounts)) return [];
  const referenced = new Set(links.map(link => link.connection_id));
  return rawAccounts.filter(acct => acct && referenced.has(acct.id)).map(sanitizeAccount);
}

function pausedCount(links, rawCount, scoped) {
  const paused = links.filter(link => link.state === "paused_restore").length;
  return scoped ? paused : Math.max(paused, Number(rawCount ?? 0));
}

/** Validate and scope-project `BrowserIntegrationsResponse` (`GET /v1/integrations`), enforcing browser visibility and secret omission. */
export function normalizeIntegrationsPayload(raw, allowedProjectIds = null) {
  if (!raw || typeof raw !== "object" || raw.schema_version !== 1) throw new Error("Invalid integrations payload");
  const allowed = allowedProjectIds ? new Set(allowedProjectIds) : null;
  const links = filterVisibleLinks(raw.links, allowed);
  return {
    providers: providerMap(raw.providers),
    accounts: filterVisibleAccounts(raw.accounts ?? raw.connections, links),
    links,
    interval_hours: raw.interval_hours ?? null,
    last_run: filterRun(raw.last_run, allowed),
    next_run_at: raw.next_run_at ?? null,
    active_run: filterRun(raw.active_run, allowed),
    paused_restore_count: pausedCount(links, raw.paused_restore_count, Boolean(allowed)),
    has_more: Boolean(raw.has_more),
    next_cursor: raw.has_more ? (raw.next_cursor ?? null) : null,
  };
}
