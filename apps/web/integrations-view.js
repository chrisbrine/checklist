/* Strictly read-only Integrations status view and loader for GET /v1/integrations (CL-E14, CL-757). */
import {cachedRead} from "./cache.js";
import {button, el, facts, note, replace} from "./dom.js";
import {
  categoryGlyph, expiringSoon, formatActiveRun, formatCountSummary, formatInterval,
  formatLocalDate, formatLocalTime, integrationGlyph,
  integrationsPath, normalizeIntegrationsPayload, reasonCopy, resolveProvider, safeExternalUrl,
  setIntegrationsAvailability,
} from "./integrations-model.js";
import {announce, setPager, setStatus, ui} from "./layout.js";
import {interrupted} from "./loader.js";
import {ReadRefused} from "./read.js";
import {placeOf} from "./routes.js";

const maxPages = 10;
const pageSize = 50;

function formatLastCheck(run) {
  if (!run) return "Not checked yet";
  const when = formatLocalTime(run.finished_at ?? run.started_at ?? run.created_at);
  const summary = formatCountSummary(run.counts, run.state === "failed");
  return [when, summary].filter(Boolean).join(" · ");
}

function checksSection(model) {
  const active = formatActiveRun(model.active_run);
  const next = !active && model.interval_hours && model.next_run_at ? formatLocalTime(model.next_run_at) : null;
  const pairs = [
    active ? ["Status", active] : null,
    ["Automatic check", formatInterval(model.interval_hours)],
    ["Last check", formatLastCheck(model.last_run)],
    next ? ["Next check", next] : null,
  ].filter(Boolean);
  return el("section", {className: "integrations-section", attrs: {"aria-label": "Checks"}},
    el("h2", {text: "Checks"}),
    facts(pairs));
}

function accountStateNode(conn, info) {
  if (conn.state === "active") {
    const expiry = expiringSoon(conn.expires_at) ? ` · Token expires ${formatLocalDate(conn.expires_at)}` : "";
    const label = conn.account_display ? `Connected as ${conn.account_display}${expiry}` : `Connected${expiry}`;
    return el("p", {className: "integrations-sub small", text: label});
  }
  if (conn.state === "revoked") {
    return el("p", {className: "integrations-sub"},
      el("span", {className: "state out"}, el("span", {text: "Disconnected"})));
  }
  if (conn.state === "needs_attention") {
    const reason = conn.status_message || reasonCopy(conn.reason_code, {
      providerName: info.name,
      scopeSingular: info.scopeSingular,
      missingPermissions: conn.missing_permissions,
      expiresAt: conn.expires_at,
    });
    return el("p", {className: "integrations-sub"},
      el("span", {className: "state change"}, integrationGlyph("warning"), el("span", {text: "Needs attention"})),
      el("span", {className: "integrations-reason small", text: ` · ${reason}`}));
  }
  return el("p", {className: "integrations-sub small quiet", text: "Status unknown"});
}

function accountRow(conn, providers) {
  const info = resolveProvider(providers, conn.provider_id);
  const showHost = info.hostMode === "configurable" && conn.host;
  const observed = conn.state !== "active" ? formatLocalTime(conn.observed_at) : null;
  const metaParts = conn.state !== "active" ? [conn.permission_summary || null, observed ? `Checked ${observed}` : null].filter(Boolean) : [];
  return el("li", {className: "record integrations-row"},
    el("div", {className: "integrations-row-head"},
      el("span", {className: "ext-provider"}, categoryGlyph(info.category), el("span", {text: info.name})),
      showHost ? el("span", {className: "micro quiet integrations-host", text: conn.host}) : null),
    accountStateNode(conn, info),
    metaParts.length ? el("p", {className: "micro quiet integrations-meta", text: metaParts.join(" · ")}) : null);
}

function accountsSection(model) {
  if (!model.accounts.length) return null;
  return el("section", {className: "integrations-section", attrs: {"aria-label": "Accounts"}},
    el("h2", {text: "Accounts"}),
    el("ul", {className: "integrations-list"}, ...model.accounts.map(acct => accountRow(acct, model.providers))));
}

function warningResult(text) {
  return el("p", {className: "integrations-result small"},
    el("span", {className: "state change"}, integrationGlyph("warning"), el("span", {text})));
}

function healthyLinkResult(summary) {
  if (!summary) return el("p", {className: "integrations-result small quiet", text: "Not checked yet"});
  const skipped = Number(summary.skipped ?? 0);
  const title = skipped > 0 ? `${skipped} already ${skipped === 1 ? "has" : "have"} a ticket` : null;
  return el("p", {className: "integrations-result small quiet", text: formatCountSummary(summary, false), attrs: {title}});
}

function linkResultNode(link, conn, info) {
  if (link.state === "paused_restore") return el("p", {className: "integrations-result small quiet", text: "Paused"});
  if (link.state === "no_account" || (conn && conn.state !== "active")) {
    return el("p", {className: "integrations-result small quiet", text: "Waiting for the account"});
  }
  const summary = link.last_run_summary;
  const failed = link.health_state === "needs_attention" || Boolean(link.last_error_code) || Number(summary?.failed ?? 0) > 0;
  if (!failed) return healthyLinkResult(summary);
  const code = link.last_error_code ?? summary?.reason_code ?? summary?.error_code;
  return warningResult(reasonCopy(code, {providerName: info.name, scopeSingular: info.scopeSingular, retryAfterAt: summary?.retry_after_at}));
}

function scopeNode(link, info) {
  const text = link.scope_display || link.external_scope;
  const safe = safeExternalUrl(link.scope_url, info.manifest, link.host);
  if (!safe) return el("span", {className: "integrations-scope", text});
  return el("a", {
    className: "ext-link integrations-scope",
    data: {key: `link-open:${link.id}`},
    attrs: {href: safe, target: "_blank", rel: "noopener noreferrer", "aria-label": `Open ${text} on ${info.name}, opens in browser`},
  }, el("span", {text}), el("span", {className: "ext-arrow", text: " ↗", attrs: {"aria-hidden": "true"}}));
}

function linkRow(link, connMap, providers) {
  const info = resolveProvider(providers, link.provider_id);
  const conn = connMap.get(link.connection_id) ?? null;
  const epicText = link.epic_name
    ? `Epic “${link.epic_name}”`
    : link.epic_mode === "create_on_first_item" ? "Creates Epic on first item" : null;
  const startText = link.start_mode === "only_new" ? "Only new items" : null;
  const activityText = link.activity_notes_enabled === false ? "No activity notes" : null;
  const configText = [epicText, startText, activityText].filter(Boolean).join(" · ");
  const visNode = link.visibility === "public"
    ? el("span", {className: "ext-vis-tag micro quiet", text: "Public"})
    : link.visibility === "unknown"
      ? el("span", {className: "ext-vis-tag micro quiet", text: "Visibility unknown"})
      : null;
  return el("li", {className: "record integrations-row"},
    el("div", {className: "integrations-row-head"},
      el("span", {className: "ext-provider"}, categoryGlyph(info.category), scopeNode(link, info)),
      visNode),
    configText ? el("p", {className: "integrations-config small quiet", text: configText}) : null,
    linkResultNode(link, conn, info));
}

function projectSections(model, projectName, manageProject) {
  const grouped = new Map();
  for (const link of model.links) {
    const list = grouped.get(link.project_id) ?? [];
    list.push(link);
    grouped.set(link.project_id, list);
  }
  const connMap = new Map(model.accounts.map(acct => [acct.id, acct]));
  const sorted = [...grouped.entries()]
    .map(([id, links]) => ({id, name: projectName(id) || id, links}))
    .sort((a, b) => a.name.localeCompare(b.name));
  return sorted.map(({id, name, links}) => el("section", {
    className: "integrations-section",
    attrs: {"aria-label": name},
    data: {project: id},
  },
  el("div", {className: "integration-heading"}, el("h2", {text: name}), manageProject?.(id, name)),
  el("ul", {className: "integrations-list"}, ...links.map(link => linkRow(link, connMap, model.providers)))));
}

export function integrationOptions(app) {
  return {
    projectName: id => app.projectName(id),
    manage: app.owner?.canWrite ? () => app.owner.admin("integrations") : null,
    manageProject: (id, name) => app.owner?.writable(id)
      ? button("Manage", () => app.owner.admin("integrations", id),
        {className: "link", attrs: {"aria-label": "Manage integrations for " + name}, data: {key: "manage:" + id}})
      : null,
  };
}
export function integrationsView(model, options = {}) {
  const projectName = options.projectName ?? (id => id);
  const nodes = [
    options.manage ? button("Manage integrations", options.manage, {className: "primary"}) : note("Set up accounts, change links, or start checks in the Checklist Mac app, or ask an AI agent.", "hint integrations-pointer"),
  ];
  if (model.paused_restore_count > 0) {
    nodes.push(el("section", {className: "warning integrations-notice", attrs: {"aria-label": "Links paused after restore"}},
      el("p", {text: "Links are paused after a restore. Resume them in the Mac app."})));
  }
  if (!model.links.length && !model.accounts.length) {
    nodes.push(note("No integrations are linked to your projects yet.", "note integrations-empty"));
    return [el("div", {className: "integrations-page"}, ...nodes)];
  }
  nodes.push(checksSection(model));
  const accounts = accountsSection(model);
  if (accounts) nodes.push(accounts);
  nodes.push(...projectSections(model, projectName, options.manageProject));
  if (model.truncated) nodes.push(note("More linked projects exist than can be shown here.", "hint integrations-truncated"));
  return [el("div", {className: "integrations-page"}, ...nodes)];
}

async function fetchAllIntegrations(cache, signal, allowedIds) {
  let cursor = null;
  let merged = null;
  let truncated = false;
  for (let page = 0; page < maxPages; page += 1) {
    const {text} = await cachedRead(cache, integrationsPath(cursor, pageSize), signal);
    signal.throwIfAborted();
    const parsed = normalizeIntegrationsPayload(JSON.parse(text), allowedIds);
    if (!merged) merged = parsed;
    else {
      merged.links.push(...parsed.links);
      for (const acct of parsed.accounts) {
        if (!merged.accounts.some(item => item.id === acct.id)) merged.accounts.push(acct);
      }
      for (const [id, manifest] of parsed.providers) merged.providers.set(id, manifest);
      merged.paused_restore_count = merged.links.filter(link => link.state === "paused_restore").length;
    }
    if (!parsed.has_more || !parsed.next_cursor) break;
    cursor = parsed.next_cursor;
    if (page === maxPages - 1) truncated = true;
  }
  return {...merged, truncated};
}

/** Load and render the read-only Integrations surface inside MainPane, handling 404 and offline gracefully. */
export async function loadIntegrations(pane, signal, mode) {
  const {app} = pane;
  const hadData = pane.page?.kind === "integrations";
  if (!hadData) {
    ui.toolbar.replaceChildren();
    setPager({hasMore: false});
    replace(ui.list, [note("Loading…", "hint")], {passive: false});
  }
  try {
    const allowed = app.state.projects.map(p => p.id);
    const model = await fetchAllIntegrations(app.cache, signal, allowed);
    setIntegrationsAvailability(app, true, model.links.length > 0);
    if (!hadData || mode !== "passive") pane.clear(placeOf(app.state));
    pane.page = {kind: "integrations", data: model, pagesLoaded: 1, loadedPaths: [integrationsPath(null, pageSize)], olderFrom: null};
    ui.toolbar.replaceChildren();
    setPager({hasMore: false});
    replace(ui.list, integrationsView(model, integrationOptions(app)), {passive: mode === "passive", announce});
    setStatus("", false);
    if (mode === "enter") ui.mainHeading.focus();
    return true;
  } catch (error) {
    if (interrupted(error)) throw error;
    if (error instanceof ReadRefused && error.status === 404) {
      setIntegrationsAvailability(app, false, false);
      pane.clear(placeOf(app.state));
      ui.toolbar.replaceChildren();
      setPager({hasMore: false});
      replace(ui.list, [note("Integrations status is not available on this server.", "hint")], {passive: mode === "passive", announce});
      setStatus("", false);
      return true;
    }
    if (mode === "passive" && hadData) {
      setStatus("Not up to date", true);
      throw error;
    }
    pane.clear(placeOf(app.state));
    ui.toolbar.replaceChildren();
    setPager({hasMore: false});
    replace(ui.list, [note("Could not load integrations status right now.", "warning")], {passive: false, announce});
    setStatus("Not up to date", true);
    if (mode === "passive") throw error;
    return error;
  }
}
