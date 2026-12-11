import {badge, el, facts, note, paragraphs} from "./dom.js";
import {projectIcon} from "./media-view.js";
import {categoryLabels} from "./tickets-view.js";

const hexColor = /^#[0-9a-fA-F]{6}$/;

function swatch(color) {
  const node = el("span", {className: "swatch", attrs: {"aria-hidden": "true"}});
  if (hexColor.test(color ?? "")) node.style.backgroundColor = color;
  return node;
}

function taxonItem(item) {
  const category = item.category ? categoryLabels[item.category] ?? item.category : null;
  return el("li", {className: "taxon"},
    swatch(item.color),
    el("span", {className: "title", text: item.name}),
    category ? badge(`Category: ${category}`, item.category) : null,
    el("span", {className: "meta", text: [item.color ? `Color ${item.color}` : "No color", item.retired ? "Retired" : null]
      .filter(Boolean).join(" · ")}));
}

function section(title, ...children) {
  return el("section", {className: "info-section"}, el("h3", {text: title}), ...children);
}

function projectSection(project, shelf) {
  const icon = projectIcon(shelf, "info", project, project.icon);
  return section("Project",
    icon ? el("p", {className: "info-icon"}, icon, el("span", {text: `Icon version ${project.icon.version}`})) : null,
    facts([["Name", project.name], ["Revision", project.revision], ["State", project.archived ? "Archived" : "Active"]]),
    project.brief ? paragraphs(project.brief) : note("No project brief.", "hint"),
    el("h4", {text: "Pinned decisions"}),
    project.pinned_decisions.length
      ? el("ul", {className: "decisions"}, ...project.pinned_decisions.map(decision => el("li", {text: decision.text})))
      : note("No pinned decisions.", "hint"));
}

function policySection(policy) {
  const roles = policy.roles.map(role => [role.role, [role.providers.join(", ") || "Any provider",
    role.preferred_provider && `prefers ${role.preferred_provider}`].filter(Boolean).join(", ")]);
  return section(`Effective policy · revision ${policy.revision}`,
    policy.text ? paragraphs(policy.text) : note("No policy text.", "hint"),
    policy.rules.length ? el("ul", {className: "decisions"}, ...policy.rules.map(rule => el("li", {text: rule}))) : null,
    facts([["Routing preset", policy.routing_preset], ["Review batches", policy.review_batch_policy],
      ["Allowed providers", policy.allowed_providers.join(", ") || "Any"], ...roles]));
}

function taxonomySection(taxonomy) {
  return section(`Statuses and tags · revision ${taxonomy.revision}`,
    el("h4", {text: "Statuses"}),
    el("ul", {className: "taxa"}, ...taxonomy.statuses.map(taxonItem)),
    el("h4", {text: "Tags"}),
    taxonomy.tags.length ? el("ul", {className: "taxa"}, ...taxonomy.tags.map(taxonItem)) : note("No tags.", "hint"));
}

/** Info tab: each part renders on its own so one refused capability does not hide the rest. */
export function infoView(parts, shelf) {
  const render = [["project", projectSection], ["policy", policySection], ["taxonomy", taxonomySection]];
  return render.map(([name, draw]) => {
    const part = parts[name];
    if (!part) return note("Loading…", "hint");
    return part.error ? section(name[0].toUpperCase() + name.slice(1), note(part.error, "warning")) : draw(part.data.item, shelf);
  });
}
