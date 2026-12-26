import {badge, button, disclosure, el, facts, note, paragraphs} from "./dom.js";
import {externalItemsCard} from "./integrations-card.js";
import {hideSourceTags} from "./integrations-filter.js";
import {attachmentItem, mediaCards} from "./media-view.js";
import {scopedKey} from "./routes.js";
import {displayCategory} from "./tickets-view.js";

export function when(value) {
  if (!value) return null;
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

function digest(value) {
  return value ? `${value.slice(0, 12)}…${value.slice(-8)}` : null;
}

/** One read-only record: title, badges, facts and optional plain text. */
export function record({title, badges = [], pairs = [], text, truncated, children = []}) {
  return el("li", {className: "record"},
    el("div", {className: "record-head"}, el("span", {className: "record-title", text: title}), ...badges.filter(Boolean)),
    pairs.length ? facts(pairs) : null,
    text ? paragraphs(text, "prose excerpt") : null,
    truncated ? note("Preview truncated.", "hint") : null,
    ...children);
}

const attempt = row => record({
  title: `${row.phase} · ${row.state}`,
  badges: [row.outcome && badge(row.outcome, "neutral")],
  pairs: [["Holder", row.holder], ["Revision", row.revision], ["Started", when(row.started_at)], ["Ended", when(row.ended_at)],
    ["Last checkpoint", when(row.last_checkpoint_at)], ["Parent attempt", row.parent_attempt_id]],
  text: row.checkpoint,
});

const relation = row => record({
  title: `${row.relation} · ${row.target_key}`,
  badges: [badge(row.state, "neutral"), row.required === null ? null : badge(row.required ? "Required" : "Ordering only", "neutral")],
  pairs: [["Direction", row.source_id === row.task_id ? "This ticket → target" : "Source → this ticket"], ["Revision", row.revision]],
});

const attachment = (row, card) => record({
  title: row.display_name,
  badges: [badge(row.preview_available ? "Preview available" : "No preview", "neutral"), badge(row.availability, "neutral")],
  pairs: [["Type", row.media_type], ["Version", row.version], ["SHA-256", row.sha256]],
  children: [card],
});

/** Attachment records with verified thumbnails, Inspect/Compare and Download for the exact bytes. */
function attachmentRows(rows, ctx) {
  const cards = mediaCards(rows.map(row => attachmentItem(row, ctx.media.selector)), ctx.media);
  return rows.map((row, index) => attachment(row, cards[index]));
}

const PURPOSE_LABELS = {
  status_update: "Status update",
  question: "Question",
  blocker: "Blocker",
  handoff: "Handoff",
  dependency_ready: "Dependency ready",
  review_ready: "Review ready",
  decision: "Decision",
  action_required: "Action required",
};

export function purposeLabel(purpose) {
  return PURPOSE_LABELS[purpose] ?? purpose;
}

const history = row => record({
  title: `${row.kind === "message" ? "Message" : "Event"} · ${row.event}`,
  badges: [
    row.purpose && badge(purposeLabel(row.purpose), row.purpose === "blocker" ? "warning" : "neutral"),
    row.expected_response_state && badge(`Reply: ${row.expected_response_state.replaceAll("_", " ")}`, "neutral"),
    row.delivery_state && badge(`Delivery: ${row.delivery_state}`, "neutral"),
  ],
  pairs: [
    ["Actor", row.actor],
    ["Origin", row.origin],
    ["Action requested", row.action_requested],
    ["Provenance", row.origin === "agent" && ["decision", "action_required", "handoff"].includes(row.purpose)
      ? "Agent note (non-authoritative)" : null],
    ["When", when(row.occurred_at)],
  ],
  text: row.text_preview,
  truncated: row.truncated,
});

function finding(row) {
  return record({
    title: `Finding · ${row.severity}`,
    badges: [badge(`Disposition: ${row.disposition}`, "neutral")],
    pairs: [["Revision", row.revision]],
    text: row.text,
  });
}

function findingList(findings) {
  return findings.length ? [el("ul", {className: "records nested", attrs: {"aria-label": "Findings"}}, ...findings.map(finding))] : [];
}

function gate(row, findings) {
  return record({
    title: `Gate ${row.gate} · ${row.state}`,
    badges: [badge(row.verdict ? `Verdict: ${row.verdict}` : "No verdict", row.verdict === "pass" ? "done" : "neutral")],
    pairs: [["Target manifest", row.manifest_id], ["Target digest", digest(row.sha256)], ["Revision", row.revision]],
    children: findingList(findings),
  });
}

/** A gate known only from its findings' `parent_gate` context, because its own row is not loaded. */
function parentGate(parent, findings) {
  return record({
    title: `Gate ${parent.gate}`,
    badges: [badge("Gate details not loaded", "neutral")],
    pairs: [["Target manifest", parent.manifest_id], ["Target digest", digest(parent.sha256)]],
    children: findingList(findings),
  });
}

/**
 * Gates with their findings, in first-seen order across loaded pages. Every finding carries its
 * `parent_gate`, so a continuation-page finding joins its gate from an earlier page by (project, ID).
 */
export function reviewRows(rows) {
  const groups = new Map();
  for (const row of rows) {
    const parent = row.kind === "gate" ? row : row.parent_gate;
    const key = scopedKey(parent.project_id, parent.id);
    const group = groups.get(key) ?? {gate: null, parent, findings: []};
    groups.set(key, group);
    if (row.kind === "gate") group.gate = row;
    else group.findings.push(row);
  }
  return [...groups.values()].map(group => group.gate ? gate(group.gate, group.findings) : parentGate(group.parent, group.findings));
}

export const sections = [
  {id: "attempts", label: "Attempts", decoder: "decodeTicketAttempts", rows: rows => rows.map(attempt)},
  {id: "review", label: "Review", decoder: "decodeTicketReview", rows: reviewRows},
  {id: "relations", label: "Relations", decoder: "decodeTicketRelations", rows: rows => rows.map(relation)},
  {id: "attachments", label: "Attachments", decoder: "decodeTicketAttachments", rows: attachmentRows,
    hint: "PNG, JPEG, WebP, MP4, WebM, MP3, Ogg and WAV open in the inspector. Other formats only download."},
  {id: "history", label: "History", decoder: "decodeTicketHistory", rows: rows => rows.map(history)},
];

function sectionContent(section, state, ctx) {
  if (!state || state.status === "loading" && !state.rows.length) return [note("Loading…", "hint")];
  const nodes = [section.hint ? note(section.hint, "hint") : null, section.id === "history" ? ctx.composer?.() : null];
  if (state.error) nodes.push(note(state.error, "warning"));
  if (state.rows.length) nodes.push(el("ul", {className: "records"}, ...section.rows(state.rows, ctx)));
  else if (!state.error) nodes.push(note(`No ${section.label.toLowerCase()} recorded.`, "hint"));
  if (state.next) {
    nodes.push(button(state.status === "loading" ? "Loading…" : "Load more", () => ctx.onMore(section.id),
      {data: {key: `more:${section.id}`}, attrs: {disabled: state.status === "loading"}}));
  }
  return nodes;
}

function ticketFacts(summary, ctx, hasExternal = false) {
  const visibleTags = hideSourceTags(summary.tags, hasExternal);
  return facts([
    ["Status", `${summary.status_name} (${displayCategory(summary)})`],
    ["Readiness", summary.readiness],
    ["Revision", summary.revision],
    ["Assigned (actual)", summary.actual_assignee ?? "Nobody"],
    ["Planned assignee", summary.planned_assignee],
    ["Priority", summary.priority],
    ["Kind", summary.kind],
    ["Epic", summary.epic_id ? ctx.facetName("epics", summary.epic_id) : null],
    ["Triage", summary.triage_id ? ctx.facetName("triages", summary.triage_id) : null],
    ["Tags", visibleTags.map(tag => tag.name).join(", ")],
    ["Updated", when(summary.updated_at)],
    ["Archived", summary.archived ? "Yes" : null],
  ]);
}

/** Ticket detail: core header, external items, brief, acceptance and lazily loaded section disclosures. */
export function ticketDetail(detail, ctx) {
  const {summary} = detail;
  const evidence = detail.evidence;
  const refs = detail.external_refs ?? summary.external_refs ?? [];
  const isOpen = !summary.archived && !["done", "canceled"].includes(displayCategory(summary));
  const externalCard = externalItemsCard(refs, {
    providers: detail.providers ?? ctx?.providers,
    isOpen,
    cardKey: scopedKey(summary.project_id, summary.id),
  });
  return [
    el("p", {className: "eyebrow"}, el("span", {className: "key", text: summary.key}), badge(summary.status_name, displayCategory(summary))),
    ticketFacts(summary, ctx, Boolean(externalCard)),
    externalCard,
    el("h3", {text: "Brief"}),
    detail.brief ? paragraphs(detail.brief) : note("No brief.", "hint"),
    el("h3", {text: "Acceptance"}),
    detail.acceptance.length
      ? el("ol", {className: "acceptance"}, ...detail.acceptance.map(item => el("li", {text: item.text})))
      : note("No acceptance criteria.", "hint"),
    evidence ? facts([["Evidence manifest", evidence.manifest_id], ["Evidence digest", digest(evidence.sha256)],
      ["Acceptance revision", evidence.acceptance_revision]]) : null,
    ...sections.map(section => disclosure({
      label: section.label, key: `detail:${section.id}`, expanded: ctx.open.has(section.id),
      onToggle: () => ctx.onSection(section.id),
      content: () => sectionContent(section, ctx.state.get(section.id), ctx),
    })),
  ];
}
