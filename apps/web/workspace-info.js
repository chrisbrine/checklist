import {button, el, facts, heading, note, replace} from "./dom.js";
import {interrupted, Lane, settledFailure} from "./loader.js";
import {infoView, MediaShelf} from "./project-view.js";
import {AccessRequired} from "./read.js";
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

/** The three revisions are independent. Only compare the same part of the same project. */
export async function readInfoPart(reader, project, name, signal, {extended = true, minimum = "0"} = {}) {
  const path = paths[name](project) + (extended && name === "project" ? "?view=info" : "");
  try {
    const value = await reader.json(path, decoders[name], {project_id: project}, signal);
    signal.throwIfAborted();
    const {item} = value.data;
    checkPart(item, name, project, minimum);
    return {value};
  } catch (error) {
    if (interrupted(error)) throw error;
    const denied = settledFailure(error);
    return {value: {error: denied ? "This information isn’t available." : "Couldn’t load this section."},
      failure: denied ? null : error};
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

function projectHeader(section, project, options) {
  // Keep the existing verified icon and brief. The standalone page has a single heading with the name.
  const icon = section.querySelector(".media-slot") ?? el("span", {className: "wi-symbol",
    text: project.symbol || [...project.name][0], attrs: {"aria-hidden": true}});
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
  if (value.error) {
    section.append(button("Retry", () => retry(name), {data: {key: "retry:" + name},
      attrs: {"aria-label": "Retry " + titles[name].toLowerCase()}}));
  } else if (name === "taxonomy") {
    const {statuses, tags} = value.data.item;
    const records = [...statuses, ...tags];
    section.querySelectorAll(".taxon .meta").forEach((node, index) => {
      if (records[index].retired) node.textContent = "Retired";
      else node.remove();
    });
    if (!statuses.length) section.querySelector(".taxa")?.replaceWith(note("No statuses.", "hint"));
  }
  return section;
}

/** Compose the shared Info sections without exposing settings or a policy editor. */
export function workspaceInfoView(values, shelf, options) {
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
  const additions = [extraList("Required gates", project?.required_gates), extraList("Overrides", project?.overrides)].filter(Boolean);
  sections[1].append(...additions);
  return el("div", {className: "workspace-info"}, header, el("div", {className: "wi-sections"}, ...sections),
    desktop && details(values, expanded));
}

/** Selected-project page for the workspace registry. A failed or pending read owns just its own section. */
export function workspaceInfo(root, {project, reader, desktop, openProject, onAccessLost, minimum = {}}) {
  const shelf = new MediaShelf(), values = {}, revisions = {...minimum}, lanes = new Map();
  const status = el("p", {className: "visually-hidden", attrs: {role: "status"}});
  let closed = false;
  function dispose() {
    closed = true;
    for (const lane of lanes.values()) lane.abort();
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
  function load(name) {
    if (closed) return;
    const lane = lanes.get(name) ?? new Lane();
    lanes.set(name, lane);
    return lane.run(async signal => {
      try {
        const {value} = await readInfoPart(reader, project, name, signal, {minimum: revisions[name]});
        if (closed || signal.aborted) return;
        values[name] = value;
        if (value.data) revisions[name] = value.data.item.revision;
        draw(true);
        status.textContent = value.error ? `${titles[name]} unavailable.` : "Project information updated.";
        return !value.error;
      } catch (error) {
        if (closed || signal.aborted) return;
        if (!(error instanceof AccessRequired)) throw error;
        dispose();
        onAccessLost?.(error);
      }
    });
  }
  const refresh = () => Promise.all(parts.map(load)).then(results => results.every(Boolean));
  draw(false);
  return {ready: refresh(), refresh, dispose, revoke: id => { if (project === id) dispose(); }};
}
