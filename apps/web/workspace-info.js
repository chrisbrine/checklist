import {button, el, facts, heading, note, replace} from "./dom.js";
import {failureOfAll} from "./live-unread.js";
import {interrupted, Lane, settledFailure} from "./loader.js";
import {infoView, MediaShelf} from "./project-view.js";
import {AccessRequired, CapabilityRefused, ReadRefused} from "./read.js";
import {boundedRead, cancelled, retryOnce, temporary} from "./workspace-overview-reads.js";
import {paths, projectSelector} from "./routes.js";

const decoders = {project: "decodeProjectDetail", policy: "decodePolicy", taxonomy: "decodeTaxonomy"};
const titles = {project: "Project brief", policy: "Effective rules", taxonomy: "Statuses and tags"};
const parts = Object.keys(decoders);

function checkPart(item, name, project, minimum) {
  const matches = name === "project" ? item.id === project && item.selector === projectSelector(project) : item.project_id === project;
  if (!matches || !/^[1-9]\d{0,18}$/.test(item.revision) || BigInt(item.revision) < BigInt(minimum)) {
    throw new Error("Project information changed");
  }
}

async function readSection(reader, project, name, signal, extended) {
  const read = path => boundedRead(signal, () => reader.json(path, decoders[name], {project_id: project}, signal));
  if (extended && name === "project") {
    try { return await read(paths.projectInfo(project)); }
    catch (error) {
      if (!(error instanceof ReadRefused) || error.status !== 400) throw error;
    }
  }
  return read(paths[name](project));
}

/** The three revisions are independent. Only compare the same part of the same project. */
export async function readInfoPart(reader, project, name, signal, {extended = true, minimum = "0"} = {}) {
  let value;
  try {
    value = await readSection(reader, project, name, signal, extended);
  } catch (error) {
    if (interrupted(error)) throw error;
    const denied = settledFailure(error) || error instanceof CapabilityRefused;
    return {value: {error: denied ? "This information isn’t available." : "Couldn’t load this section."},
      failure: denied ? null : error, retryable: temporary(error)};
  }
  try {
    checkPart(value.data.item, name, project, minimum);
    return {value};
  } catch (failure) {
    return {value: {error: "Project information changed."}, failure};
  }
}

function extraList(title, lines) {
  if (!lines?.length) return null;
  return el("div", {}, heading(3, title), el("ul", {className: "decisions"}, ...lines.map(text => el("li", {text}))));
}

function details(values, expanded) {
  const project = values.project?.data?.item;
  const summary = el("summary", {text: "Details", data: {key: "details"}, on: {keydown: event => {
    if (!["ArrowLeft", "ArrowRight", "Escape"].includes(event.key)) return;
    event.preventDefault();
    summary.parentNode.open = event.key === "ArrowRight";
  }}});
  return el("details", {attrs: {open: expanded}}, summary, facts([
    ["Origin", project?.origin], ["Workspace", project?.workspace_label],
    ["Project revision", project?.revision], ["Policy revision", values.policy?.data?.item.revision],
    ["Taxonomy revision", values.taxonomy?.data?.item.revision],
  ]), extraList("Cleanup rules", project?.cleanup));
}

// Local line drawings for the project selector vocabulary. No symbol name becomes markup or a resource URL.
const drawings = new Map(Object.entries({
  folder: "M2 5h7l2 3h11v12H2z M2 10h20",
  checklist: "M2 6l2 2 4-4m3 2h10M2 13l2 2 4-4m3 2h10M2 20l2 2 4-4m3 2h10",
  gamecontroller: "M7 6h10q3 0 4 5l1 6q0 4-3 2l-4-4H9l-4 4q-3 2-3-2l1-6q1-5 4-5z M6 11h4M8 9v4m7-1h.1m2-2h.1",
  app: "M8 3h8q5 0 5 5v8q0 5-5 5H8q-5 0-5-5V8q0-5 5-5z M3 9h18M9 9v12",
  leaf: "M5 18Q0 7 12 6q6 0 9-4 1 20-15 17M3 22l12-11",
  tram: "M5 5h14v13H5z M5 13h14M9 2h6M12 2v3M8 18l-3 4m11-4 3 4M8 15.5h.2m7.6 0h.2",
  sparkles: "M10 4q1 8 8 9-7 1-8 9-1-8-8-9 7-1 8-9z M19 2v6m-3-3h6",
  hammer: "M3 19 13 9l3 3L6 22z M8 5q4-5 8-1l6 6-4 4-7-7z",
  "moon.stars": "M10 3A9 9 0 1 0 21 15 10 10 0 0 1 10 3z M18 2v7m-3.5-3.5h7",
  film: "M3 3h18v18H3z M7 3v18m10-18v18M3 9h4m10 0h4M3 15h4m10 0h4M7 12h10",
}));

function symbolFor(project) {
  const box = el("span", {className: "wi-symbol", attrs: {"aria-hidden": true}});
  const path = drawings.get(project.symbol);
  if (!path) {
    box.textContent = [...project.name.trim()][0] ?? "?";
    return box;
  }
  const space = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(space, "svg"), line = document.createElementNS(space, "path");
  svg.setAttribute("class", "glyph");
  svg.setAttribute("viewBox", "0 0 24 24");
  line.setAttribute("d", path);
  svg.append(line);
  box.append(svg);
  return box;
}

function projectHeader(section, project, options) {
  // Keep the existing verified icon and brief. The standalone page has a single heading with the name.
  const icon = section.querySelector(".media-slot") ?? symbolFor(project);
  section.querySelector(".info-icon")?.remove();
  section.querySelector("dl")?.remove();
  const title = heading(1, project.name, "project-name");
  if (options.openProject) title.replaceChildren(button(project.name, () => options.openProject(project.id),
    {className: "link", data: {key: "tickets"}}));
  return el("header", {}, icon, el("div", {className: "wi-name"}, title,
    note([project.key_prefix, project.archived ? "Archived" : "Active"].filter(Boolean).join(" · "), "wi-state")));
}

function formatPart(section, name, value, retry) {
  section.querySelector("h3")?.replaceWith(heading(2, titles[name], name));
  for (const sub of section.querySelectorAll("h4")) sub.replaceWith(heading(3, sub.textContent));
  if (value.data && name === "taxonomy") {
    for (const badge of section.querySelectorAll(".taxon .badge")) {
      badge.textContent = badge.textContent.replace(/^Category: /, "");
      if (badge.textContent === badge.closest(".taxon").querySelector(".title").textContent) badge.remove();
    }
    const {statuses, tags} = value.data.item;
    const records = [...statuses, ...tags];
    section.querySelectorAll(".taxon .meta").forEach((node, index) => {
      if (records[index].retired) node.textContent = "Retired";
      else node.remove();
    });
    if (!statuses.length) section.querySelector(".taxa")?.replaceWith(note("No statuses.", "hint"));
  }
  if (value.error || value.stale) section.append(infoRetry(name, retry, value.stale));
  return section;
}

export function infoRetry(name, retry, stale) {
  return el("div", {className: "wi-retry"},
    stale && note("Showing earlier information.", "hint"),
    button("Retry", () => retry(name), {data: {key: "retry:" + name},
      attrs: {"aria-label": "Retry " + titles[name].toLowerCase()}}));
}

/** Compose the shared Info sections without exposing settings or a policy editor. */
function workspaceInfoView(values, shelf, options) {
  const {desktop, retry, expanded} = options;
  const sections = infoView(values, shelf).map((node, index) => {
    const name = parts[index];
    return values[name] ? formatPart(node, name, values[name], retry) :
      el("section", {className: "info-section"}, heading(2, titles[name], name), node);
  });
  const project = values.project?.data?.item;
  const header = project ? projectHeader(sections[0], project, options) : el("header", {}, heading(1, "Project Info", "project-name"));
  if (desktop?.openSettings) header.append(button("Project settings", () => desktop.openSettings(options.project),
    {data: {key: "settings"}}));
  if (options.refresh) header.append(button("Refresh", options.refresh, {className: "link", data: {key: "refresh"}}));
  const gates = project?.required_gates;
  const rules = values.policy?.data?.item.rules;
  if (gates?.length && rules?.length && rules.every(rule => gates.includes(rule))) sections[1].querySelector(".decisions")?.remove();
  const additions = [extraList("Required gates", gates), extraList("Overrides", project?.overrides)].filter(Boolean);
  sections[1].append(...additions);
  return el("div", {className: "workspace-info"}, header, el("div", {className: "wi-sections"}, ...sections),
    desktop && details(values, expanded));
}

/** Selected-project page for the workspace registry. A failed or pending read owns just its own section. */
export function workspaceInfo(root, {project, reader, desktop, openProject, onAccessLost, onMediaError, onFailed, minimum = {}}) {
  const shelf = new MediaShelf(onMediaError), values = {}, revisions = {...minimum}, lanes = new Map();
  const status = el("p", {className: "visually-hidden", attrs: {role: "status"}});
  const retries = new Map(parts.map(name => [name, retryOnce()]));
  let closed = false;
  function dispose() {
    closed = true;
    for (const lane of lanes.values()) lane.abort();
    for (const retry of retries.values()) retry.cancel();
    for (const name of parts) delete values[name];
    shelf.clear();
    root.replaceChildren();
  }
  function draw(passive) {
    const page = workspaceInfoView(values, shelf, {project, desktop, openProject, refresh, retry: load,
      expanded: root.querySelector("details")?.open});
    replace(root, [page, status], {passive, announce: message => { status.textContent = message; }});
    if (!passive) page.querySelector("h1").focus();
  }
  function update(name, part, how) {
    const previous = values[name];
    const stale = part.retryable && previous?.data;
    values[name] = stale ? {data: previous.data, stale: true} : part.value;
    if (part.value.data) revisions[name] = part.value.data.item.revision;
    if (name === "project" && !values[name].data) shelf.clear();
    draw(true);
    if (part.value.error) status.textContent = stale ? "Some information may be out of date." : `${titles[name]} unavailable.`;
    else if (!Object.values(values).some(value => value.error || value.stale)) status.textContent = "";
    again(name, part, how);
    return part.failure ?? true;
  }
  /** After a press one retry comes soon. From then on, and after a refresh of theirs, the live updates of the workspace read the section again. */
  function again(name, part, how) {
    if (part.failure && how === "retry") onFailed?.(part.failure);
    else if (part.retryable && how === "press") retries.get(name).schedule(() => load(name, "retry"));
  }
  function load(name, how = "press") {
    if (closed) return;
    retries.get(name).cancel();
    const lane = lanes.get(name) ?? new Lane();
    lanes.set(name, lane);
    return lane.run(async signal => {
      try {
        const part = await readInfoPart(reader, project, name, signal, {minimum: revisions[name]});
        if (closed || cancelled(signal)) return;
        return update(name, part, how);
      } catch (error) {
        if (closed || cancelled(signal)) return;
        if (!(error instanceof AccessRequired)) throw error;
        dispose();
        onAccessLost?.(error);
      }
    });
  }
  const refresh = () => Promise.all(parts.map(name => load(name, "live"))).then(results => failureOfAll(results.filter(result => result instanceof Error)) ?? true);
  draw(false);
  return {ready: refresh(), refresh, dispose, revoke: id => { if (project === id) dispose(); }};
}
