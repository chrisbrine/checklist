import {badge, button, el, facts, note, paragraphs, released, releaseMedia} from "./dom.js";
import {host} from "./host.js";
import {requestKey} from "./needs-you-reads.js";
import {nextCursor} from "./loader.js";
import {downloadLink, isStill, projectIcon, takePieces, typeFromName, unavailableText} from "./media-view.js";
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

const suggested = {accepted: "Accept", changes_requested: "Changes requested", needs_look: "Needs look"};

/** What an agent suggests. It is free text and advice, never a decision. */
function suggestion(given) {
  if (!given) return null;
  return el("div", {className: "take-advice"},
    el("p", {}, badge(`Suggested: ${suggested[given.disposition] ?? given.disposition}`, given.disposition === "accepted" ? "ready" : "review"),
      el("span", {className: "hint", text: ` ${given.source === "check" ? "From checks by" : "By"} the agent that prepared this round. This is advice, not a decision.`})),
    given.note ? el("p", {className: "take-note", text: given.note}) : null);
}

/** The pictures of a take, each in its own place or why it has none, and the files that only the details have. */
function pictures(row, key, app) {
  const {main, others, rest} = takePieces(row, app.media(row.project_id).selector), more = [...others, ...rest].map(file => file.label), rate = row.review?.frame_rate;
  if (!main.length && !more.length) return [note(row.originals ? "No originals are available for this review target." : unavailableText, "warning")];
  const pieces = main.map(({file, label}) => ({label, name: file.label, src: file.reason ? null : file.src, reason: file.reason, video: file.kind === "video",
    help: () => downloadLink(file)}));
  // Alone, an earlier take would look like the new one.
  if (row.review && main.every(({file}) => file.reference)) pieces.unshift({label: "New take", name: "", src: null, reason: "This item came without a separate file of the new take."});
  const slot = [key, row.target_id, rate, ...pieces.flatMap(piece => [piece.label, piece.src ?? piece.name])].join("|");
  return [app.deck.slot(slot, pieces, {rate, name: row.title}),
    more.length ? note(`More in the details: ${more.join(", ")}`, "hint") : null];
}

function takeCard(row, app, ctx) {
  const key = requestKey(row);
  return el("li", {className: "take-card"},
    el("div", {className: "take-head"},
      button(row.title, event => ctx.onSelect(row, event.currentTarget), {className: "link title", data: {key},
        attrs: {"aria-current": ctx.selected === key ? "true" : null}})),
    ...pictures(row, key, app), suggestion(row.review?.suggestion));
}

/** Stops or plays every take of the page. A card has its own button too. */
function takesToolbar(deck) {
  const words = () => (deck.paused ? "Play all takes" : "Pause all takes");
  return el("div", {className: "toolbar"}, button(words(), event => {
    deck.pause(!deck.paused);
    event.currentTarget.textContent = words();
  }, {data: {key: "takes:pause"}}));
}

/** The rounds of a page with their items. Still pictures stand in the order of the Mac app, whose server sorts by the bytes of the title and then of the ID, and takes as the server lists them. */
function rounds(rows) {
  const found = new Map(), bytes = ({title, id}) => String.fromCharCode(...new TextEncoder().encode(`${title}\0${id}`));
  for (const row of rows) found.set(row.round_id, [...(found.get(row.round_id) ?? []), row]);
  return [...found.values()].map(items => (items.every(isStill) ? items.sort((a, b) => (bytes(a) < bytes(b) ? -1 : Number(bytes(a) > bytes(b)))) : items));
}

/** What the tab of the project shows: the reviews that wait, however many items each has. An older server does not count them or name the review types. */
export function waitingReviews(data) {
  const count = Number(data.review_count ?? new Set(data.rows.map(row => row.round_id)).size);
  return {count, isShown: count > 0 || data.review_type_count !== "0"};
}

/** The open item of the detail pane, after its list was read again. When its round was canceled or decided, it does not wait any more. */
export function followReview(detail, {rows, has_more: hasMore}) {
  const {view} = detail;
  if (view?.row?.kind !== "media" || hasMore) return;
  const status = rows.find(row => row.id === view.id)?.status ?? "no longer waits";
  if (status === view.row.status) return;
  view.row = {...view.row, status};
  void detail.load("passive");
}

function waitingText(data) {
  const {count} = waitingReviews(data), some = (number, word) => `${number} ${word}${number === 1 ? "" : "s"}`;
  return count ? `${some(count, "review")} · ${some(Number(data.open_count), "item")}` : "";
}

/** Older servers expose only the waiting list. There is no separate desktop page to switch to. */
export function waitingReviewNotice(browserText, style) {
  return note(host().kind === "web" ? browserText : "Read-only. Decisions need a server that supports full Media review.", style);
}

/** The Media review page of a project: every item that waits for an owner decision, with its pictures side by side. */
export function mediaPage(data, app) {
  const ctx = app.listContext(), {rows} = data, moves = rows.some(row => row.originals?.some(file => typeFromName(file.filename)?.startsWith("video/")));
  return {
    toolbar: moves ? takesToolbar(app.deck) : null,
    nodes: rows.length ? [waitingReviewNotice("To decide, open Media review in the Checklist Mac app.", "hint"), ...rounds(rows).map(items => el("section", {className: "round"},
      el("h3", {text: items[0].review?.round_title || "Review"}), el("ul", {className: "takes"}, ...items.map(row => takeCard(row, app, ctx)))))]
      : [note("No review waits for your decision.")],
    next: nextCursor("media", data), status: waitingText(data),
  };
}

/** Page-memory thumbnails and icons: one reusable element per stable key and one passive load at a time. */
export class MediaShelf {
  #nodes = new Map();
  #waiting = new Set();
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
      if (released(image) || !image.getAttribute("src")) return;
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

  /** Drops each picture that is not on the page now, from memory too. */
  forgetHidden() {
    for (const [key, slot] of [...this.#nodes]) {
      if (slot.isConnected) continue;
      releaseMedia(slot);
      this.#nodes.delete(key);
    }
  }

  #queue(image, src) {
    image.dataset.pending = src;
    this.#waiting.add(image);
    queueMicrotask(() => this.#next());
  }

  #releaseStaleActive() {
    if (!this.#active || (!released(this.#active) && this.#active.isConnected)) return;
    const stale = this.#active;
    this.#active = null;
    const src = !released(stale) && !stale.complete ? stale.getAttribute("src") : null;
    if (src) {
      stale.dataset.pending = src;
      stale.removeAttribute("src");
    }
  }

  #next() {
    this.#releaseStaleActive();
    for (const image of this.#waiting) {
      if (this.#active) return;
      this.#waiting.delete(image);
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
    for (const image of slot.querySelectorAll("img")) {
      this.#waiting.delete(image);
      this.#done(image);
    }
  }

  clear() {
    for (const [key, slot] of this.#nodes) this.#drop(key, slot);
    this.#waiting.clear();
    this.#active = null;
  }
}
