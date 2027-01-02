import {button, el, heading, note, replace} from "./dom.js";
import {Lane} from "./loader.js";
import {AccessRequired, CursorReset} from "./read.js";
import {clampText} from "./routes.js";
import {canClear, sessionDigest, trackDigest} from "./workspace-overview-digest.js";
import {ago, everyMinute} from "./workspace-agents-pieces.js";
import {redraw} from "./workspace-agents-place.js";
import {updateRelativeTimes} from "./web-helpers.js";
import {clipped} from "./workspace-overview-model.js";
import {cancelled, overviewRead, previewRead, resultMessage, retryOnce} from "./workspace-overview-reads.js";
import {overviewView, projectSelect, requestPreview} from "./workspace-overview-view.js";

function restore(area, key) {
  const row = [...area.querySelectorAll("[data-key]")].find(node => node.dataset.key === key);
  (row ?? area.querySelector("h2"))?.focus();
}

/** Mount in the workspace main landmark. read(query, signal) supplies the scoped, decoded data
 * for overview, summary, one group, or request. Navigation callbacks re-resolve targets in the host.
 * Use a stable session object per installation/account, or a native digest adapter on desktop. */
export function workspaceOverview(root, options) {
  const {read, openTicket, openProject, openInbox, onAccessLost, chrome} = options;
  const digest = options.digest ?? sessionDigest(options.session ?? read);
  let project = options.project ?? null, projects = new Map(), allowed, visit;
  let text = "", group, cursor, trail, selected, timer, result, trigger;
  let advanced, disposed = false, hasFailed = false;
  const retry = retryOnce(), previewRetry = retryOnce();
  const lane = new Lane(), previewLane = new Lane();
  const title = heading(1, "Overview"), content = el("div", {className: "ov-groups"});
  const summary = el("div", {}, content), detail = el("aside", {attrs: {"aria-label": "Request preview", hidden: true}});
  const status = el("p", {className: "visually-hidden", attrs: {role: "status", "aria-atomic": true}});
  const announce = message => { status.textContent = message; };
  const search = el("input", {attrs: {type: "search", "aria-label": "Search Overview", placeholder: "Search requests and tickets"},
    on: {input: () => find(search.value)}});
  const header = el("header", {}, title);
  const creation = options.creation ? el("div", {className: "ov-create owner-strip"}) : null;
  const body = el("div", {className: "ov-body"}, summary, detail);
  const page = el("div", {className: "workspace-overview", on: {keydown}}, header, status, body);
  const stopClock = everyMinute(() => updateRelativeTimes([content], value => "Last update " + ago(value)));
  const ctx = {openTicket, openProject, preview, back, clear, retry: () => load(), focus, page: go,
    openAgents: options.openAgents && (() => options.openAgents(project)),
    inbox: (row, query) => row ? openInbox(row.project_id, row.kind, row.id) : openInbox(project, null, null, query)};

  function cancel() {
    clearTimeout(timer);
    retry.cancel();
    previewRetry.cancel();
    lane.abort();
    previewLane.abort();
  }

  function dispose() {
    disposed = true;
    stopClock();
    cancel();
    result = selected = allowed = visit = trigger = project = cursor = group = null;
    forgetDisplay();
    text = search.value = "";
    projects.clear();
    trail = [];
    header.replaceChildren();
    content.replaceChildren();
    detail.replaceChildren();
    announce("");
    page.remove();
  }

  function forgetDisplay() {
    Object.assign(ctx, {projects: null, selected: null, visit: null, text: "", group: null, canClear: false});
  }

  function scope(id, available, counts = {}, selecting = false) {
    if (disposed) return;
    cancel();
    closePreview(false);
    result = group = cursor = trigger = null;
    trail = [];
    text = search.value = "";
    announce("");
    content.replaceChildren();
    forgetDisplay();
    if (available) projects = new Map(available.map(({id, name}) => [id, {name}]));
    if (id && !projects.has(id)) return dispose();
    project = id;
    options.onProject?.(id);
    allowed = project ? new Map([[project, projects.get(project)]]) : projects;
    visit = digest.begin(project);
    advanced = false;
    creation?.replaceChildren(...options.creation(project));
    if (selecting) return load();
    const select = chrome === "host" ? [] : [projectSelect(projects, project, id => scope(id, null, {}, true))];
    header.replaceChildren(title, ...select, search, ...(creation ? [creation] : []),
      button("Refresh", () => load(), {className: "link"}));
    title.focus();
    return load(null, counts);
  }

  function revoke(id) {
    if (!projects.delete(id)) return;
    digest.revoke(id);
    if (!projects.size) return dispose();
    return scope(id === project ? null : project);
  }

  function find(value) {
    cancel();
    closePreview(false);
    search.value = clampText(value);
    text = search.value.trim();
    group = cursor = trigger = result = null;
    trail = [];
    content.replaceChildren(note(text ? "Searching…" : "Loading…"));
    if (text) timer = setTimeout(load, 220);
    else void load();
  }

  function keydown(event) {
    if (event.key !== "Escape" || event.defaultPrevented || event.target.closest("select,textarea,[contenteditable]")) return;
    if (event.target === search && text) {
      event.preventDefault();
      find("");
    } else if (selected || group) {
      event.preventDefault();
      back();
    }
  }

  function focus(key) {
    trigger = group = key;
    trail = [];
    go(null);
  }

  function go(next) {
    closePreview(false);
    cursor = next;
    result = null;
    return load(group ? "heading:focused" : "heading:matches");
  }

  function back() {
    if (selected) return closePreview(true);
    if (!group) return;
    group = cursor = result = null;
    trail = [];
    return load(trigger);
  }

  function closePreview(move) {
    previewLane.abort();
    previewRetry.cancel();
    const key = selected?.key;
    selected = null;
    detail.hidden = true;
    detail.replaceChildren();
    content.querySelector('[aria-expanded="true"]')?.setAttribute("aria-expanded", "false");
    content.querySelector("[aria-current]")?.removeAttribute("aria-current");
    if (move) { render(); restore(content, key); }
  }

  function fail(error) {
    if (!(error instanceof AccessRequired)) return;
    dispose();
    digest.reset();
    onAccessLost?.(error);
  }

  async function preview(row, key, passive = false, retrying = false) {
    if (!passive && selected?.key === key) return closePreview(true);
    previewRetry.cancel();
    const selection = {key, row, item: passive ? selected?.item ?? null : null};
    selected = selection;
    if (!passive) {
      render();
      detail.hidden = false;
      detail.replaceChildren(...requestPreview(ctx, row, {loading: true}).filter(Boolean));
      restore(detail, "preview");
    }
    await previewLane.run(async signal => {
      let reply;
      try { reply = await previewRead(read, selection, signal); }
      catch (error) { if (!cancelled(signal)) fail(error); return; }
      if (cancelled(signal) || selected !== selection) return;
      selection.item = reply.item;
      const again = () => preview(row, key, true);
      replace(detail, requestPreview({...ctx, retry: again}, row, reply), {passive: true, announce});
      if (reply.failed) announce("The request couldn’t be updated.");
      if (reply.retryable && !retrying) previewRetry.schedule(() => preview(row, key, true, true));
    });
  }

  async function clear() {
    if (!ctx.canClear || !result || document.hidden || !page.isConnected) return;
    ctx.canClear = false;
    const before = visit, displayed = result;
    try {
      const next = await visit.clear();
      if (disposed || visit !== before) return;
      visit = next;
      advanced = false;
      group = null;
      trail = [];
      cursor = result = null;
      await load("heading:digest");
    } catch {
      if (before === visit && displayed === result) { render(); announce("The digest couldn’t be cleared. Try again."); }
    }
  }

  function drawGroups() {
    // A live refresh can beat the queued details toggle event.
    ctx.showProjects = content.querySelector(".ov-projects")?.open ?? ctx.showProjects;
    redraw(content, overviewView(ctx, result), {isPassive: Boolean(content.childNodes.length && document.scrollingElement), announce});
  }

  function render() {
    if (!result) return;
    const overview = result.overview, focused = result.group;
    const complete = overview?.groups.completed_since && !clipped(overview.groups.completed_since, overview.completed);
    const visible = page.isConnected && !document.hidden && !result.failed;
    const end = group === "completed_since" && focused && canClear(trail, focused);
    const readyToClear = complete ? overview.completed.length > 0 : end;
    Object.assign(ctx, {projects: allowed, visit, selected: selected?.key, text, group,
      canClear: visible && readyToClear});
    drawGroups();
    if (visible && complete) advance();
  }

  function advance() {
    if (advanced || selected) return;
    advanced = true;
    const current = visit;
    Promise.resolve().then(() => {
      if (visit === current) return current.advance();
    }).catch(() => {
      if (visit === current) announce("The visit couldn’t be saved. Your previous cutoff is unchanged.");
    });
  }

  function currentRequest(parts, request) {
    return parts.summary?.requests?.rows.slice(0, 3).find(row =>
      row.id === request.id && row.project_id === request.project_id && row.kind === request.kind);
  }

  async function show(parts, move, retrying) {
    result = parts;
    if (group === "completed_since" && parts.group && !parts.failed) trail = trackDigest(trail, cursor, parts.group);
    const current = selected && currentRequest(parts, selected.row);
    if (selected && !current) closePreview(detail.contains(document.activeElement));
    render();
    if (typeof move === "string") restore(content, move);
    if (current) await preview(current, selected.key, true, retrying);
  }

  /** After a failure one retry comes soon. From then on, and after a refresh of theirs, the live updates of the workspace read the page again. */
  function finish(parts, requested, counts, retrying) {
    if (parts.failed || requested || hasFailed) announce(resultMessage(parts, text));
    hasFailed = Boolean(parts.failed);
    if (retrying && parts.failed) options.onFailed?.(parts.error);
    else if (requested && parts.retryable) retry.schedule(() => load(false, counts, true));
  }

  function load(move, counts = {}, retrying = false) {
    if (disposed) return;
    clearTimeout(timer);
    retry.cancel();
    if (!result) content.replaceChildren(note("Loading…"));
    ctx.canClear = false;
    return lane.run(async signal => {
      let parts;
      try { parts = await overviewRead(read, signal, {project, allowed, group, cursor, text, visit, previous: result, counts}); }
      catch (error) {
        if (cancelled(signal)) return;
        if (error instanceof CursorReset && cursor) { trail = []; return go(null); }
        fail(error);
        parts = {failed: true, error};
      }
      if (cancelled(signal) || disposed) return;
      await show(parts, move, retrying);
      if (cancelled(signal) || result !== parts) return;
      finish(parts, move !== false, counts, retrying);
      return parts.failed ? parts.error : true;
    });
  }

  root.replaceChildren(page);
  const ready = scope(project, options.projects, {snoozed: options.snoozed, actionable: options.actionable});
  return {ready, refresh: counts => load(false, counts), scope, revoke, dispose, back, find: () => search.focus()};
}
