import {badge, el, facts, note, paragraphs, released, releaseMedia} from "./dom.js";
import {projectIcon} from "./media-view.js";
import {scopedKey} from "./routes.js";
import {categoryLabels} from "./tickets-view.js";

const shelfLimit = 64;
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

/** Epic rows for the Epics tab. Selecting one filters Tickets by its exact ID. */
export function epicRows(page, ctx) {
  if (!page.rows.length) return [note("This project has no Epics.")];
  return [el("ul", {className: "rows"}, ...page.rows.map(epic => el("li", {},
    el("button", {
      className: "row epic",
      attrs: {type: "button"},
      data: {key: `epic:${scopedKey(epic.project_id, epic.id)}`},
      on: {click: () => ctx.onEpic(epic)},
    },
    el("span", {className: "key", text: epic.key}),
    el("span", {className: "title", text: epic.title}),
    badge(epic.archived ? `Archived · ${epic.status}` : epic.status, "neutral"),
    el("span", {className: "meta", text: [`${epic.ticket_count} tickets`, epic.summary].filter(Boolean).join(" · ")})))))];
}

/** Page-memory thumbnails and icons: one reusable element per stable key and one passive load at a time. */
export class MediaShelf {
  #nodes = new Map();
  #waiting = [];
  #active = null;
  #onError;

  /** `onError()` runs after any refused or failed load, so the page can recheck its session. */
  constructor(onError = () => {}) {
    this.#onError = onError;
  }

  get size() { return this.#nodes.size; }

  /** A wrapper that shows the image at `src`, or `fallback()` when the load fails. */
  image(key, src, attrs, fallback) {
    const known = this.#nodes.get(key);
    if (known) return this.#revisit(key, known);
    const {className, ...rest} = attrs;
    const image = el("img", {className, attrs: {...rest, decoding: "async"}});
    image.addEventListener("load", () => this.#done(image));
    image.addEventListener("error", () => {
      this.#done(image);
      if (released(image)) return;
      image.replaceWith(fallback());
      this.#onError();
    });
    const slot = el("span", {className: "media-slot"}, image);
    this.#nodes.set(key, slot);
    this.#evict();
    this.#queue(image, src);
    return slot;
  }

  #revisit(key, slot) {
    this.#nodes.delete(key);
    this.#nodes.set(key, slot);
    const image = slot.querySelector("img[data-pending]");
    if (image) this.#queue(image, image.dataset.pending);
    return slot;
  }

  #queue(image, src) {
    image.dataset.pending = src;
    this.#waiting.push(image);
    queueMicrotask(() => this.#next());
  }

  #next() {
    while (!this.#active && this.#waiting.length) {
      const image = this.#waiting.shift();
      if (released(image) || !image.isConnected || !image.dataset.pending) continue;
      this.#active = image;
      image.setAttribute("src", image.dataset.pending);
      delete image.dataset.pending;
    }
  }

  #done(image) {
    if (this.#active !== image) return;
    this.#active = null;
    this.#next();
  }

  #evict() {
    for (const [key, slot] of this.#nodes) {
      if (this.#nodes.size <= shelfLimit) return;
      this.#drop(key, slot);
    }
  }

  #drop(key, slot) {
    releaseMedia(slot);
    this.#nodes.delete(key);
    for (const image of slot.querySelectorAll("img")) this.#done(image);
  }

  clear() {
    for (const [key, slot] of this.#nodes) this.#drop(key, slot);
    this.#waiting = [];
    this.#active = null;
  }
}
