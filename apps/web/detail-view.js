import {dispatchFactChange, dispatchNextStep, indexHostHandles, openRequestInInbox} from "./detail-links.js";
import {renderTicketDetail} from "./detail-ticket.js";
import {badge, button, disclosure, el, facts, note, paragraphs} from "./dom.js";
import {applicationFetch, host} from "./host.js";
import {InspectorModel} from "./inspector-model.js";
import {failureText, interrupted, settledFailure} from "./loader.js";
import {attachmentItem, dismissInspectorDialog, downloadLink, mediaCards, restoreInspectorFocus} from "./media-view.js";
import {renderRichText} from "./rich-draw.js";
import {decodeUtf8Preview, stripBidi} from "./rich-text.js";
import {scopedKey} from "./routes.js";
import {isTestResultFileName, maxResultBytes, parseTestResults, renderTestResults} from "./test-results.js";
import {ticketReads} from "./ticket-routes.js";

const maxPreviewTextBytes = 128 * 1024;

export function when(value) {
  const date = value ? new Date(value) : null;
  return !date ? null : Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

const digest = value => (value ? `${value.slice(0, 12)}…${value.slice(-8)}` : null);

/** One read-only record: title, badges, facts and optional plain text. */
export function record({title, badges = [], pairs = [], text, truncated, children = []}) {
  return el("li", {className: "record"},
    el("div", {className: "record-head"}, el("span", {className: "record-title", text: title}), ...badges.filter(Boolean)),
    pairs.length ? facts(pairs) : null, text ? paragraphs(text, "prose excerpt") : null,
    truncated ? note("Preview truncated.", "hint") : null, ...children);
}

const attempt = row => record({
  title: `${row.phase} · ${row.state}`, badges: [row.outcome && badge(row.outcome, "neutral")],
  pairs: [["Holder", row.holder], ["Started", when(row.started_at)], ["Ended", when(row.ended_at)], ["Last checkpoint", when(row.last_checkpoint_at)]],
  text: row.checkpoint,
});

const relation = row => record({
  title: `${row.relation} · ${row.target_key}`,
  badges: [badge(row.state, "neutral"), row.required === null ? null : badge(row.required ? "Required" : "Ordering only", "neutral")],
  pairs: [["Direction", row.source_id === row.task_id ? "This ticket → target" : "Source → this ticket"]],
});

const attachment = (row, card) => record({
  title: row.display_name, badges: [badge(row.preview_available ? "Preview available" : "No preview", "neutral"), badge(row.availability, "neutral")],
  pairs: [["Type", row.media_type]], children: [card],
});

function attachmentRows(rows, ctx) {
  const cards = mediaCards(rows.map(row => attachmentItem(row, ctx.media.selector)), ctx.media);
  return rows.map((row, index) => attachment(row, cards[index]));
}

const PURPOSE_LABELS = {
  status_update: "Status update", question: "Question", blocker: "Blocker", handoff: "Handoff",
  dependency_ready: "Dependency ready", review_ready: "Review ready", decision: "Decision", action_required: "Action required",
};

export const purposeLabel = purpose => PURPOSE_LABELS[purpose] ?? purpose;

const history = row => record({
  title: `${row.kind === "message" ? "Message" : "Event"} · ${row.event}`,
  badges: [
    row.purpose && badge(purposeLabel(row.purpose), row.purpose === "blocker" ? "warning" : "neutral"),
    row.expected_response_state && badge(`Reply: ${row.expected_response_state.replaceAll("_", " ")}`, "neutral"),
    row.delivery_state && badge(`Delivery: ${row.delivery_state}`, "neutral"),
  ],
  pairs: [
    ["Actor", row.actor], ["Origin", row.origin], ["Action requested", row.action_requested],
    ["Provenance", row.origin === "agent" && ["decision", "action_required", "handoff"].includes(row.purpose) ? "Agent note (non-authoritative)" : null],
    ["When", when(row.occurred_at)],
  ],
  text: row.text_preview,
  truncated: row.truncated,
});

function verificationFold(pairs) {
  const kept = pairs.filter(([, value]) => value !== null && value !== undefined && value !== "");
  return kept.length ? el("details", {className: "detail-verification"}, el("summary", {text: "Verification info"}), facts(kept)) : null;
}

const finding = row => record({
  title: `Finding · ${row.severity}`,
  badges: [badge(`Disposition: ${row.disposition}`, "neutral")],
  pairs: [["Waived reason", row.waived_reason], ["Resolution", row.resolution]],
  text: row.text,
  children: [verificationFold([["Revision", row.revision], ["Target manifest", row.manifest_id], ["Target digest", digest(row.sha256)]])],
});

const findingList = findings => (findings.length ? [el("ul", {className: "records nested", attrs: {"aria-label": "Findings"}}, ...findings.map(finding))] : []);

const gate = (row, findings) => record({
  title: `Gate ${row.gate} · ${row.state}`,
  badges: [badge(row.verdict ? `Verdict: ${row.verdict}` : "No verdict", row.verdict === "pass" ? "done" : "neutral")],
  pairs: [["Reviewer", row.reviewer], ["Decided", when(row.decided_at)], ["Rationale", row.rationale], ["Report", row.report]],
  children: [verificationFold([["Target manifest", row.manifest_id], ["Target digest", digest(row.sha256)], ["Revision", row.revision]]), ...findingList(findings)],
});

const parentGate = (parent, findings) => record({
  title: `Gate ${parent.gate}`,
  badges: [badge("Gate details not loaded", "neutral")],
  children: [verificationFold([["Target manifest", parent.manifest_id], ["Target digest", digest(parent.sha256)]]), ...findingList(findings)],
});

/** Gates with their findings in first-seen order across loaded pages. */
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
  return [...groups.values()].map(group => (group.gate ? gate(group.gate, group.findings) : parentGate(group.parent, group.findings)));
}

export const sections = [
  {id: "attempts", label: "Attempts", decoder: "decodeTicketAttempts", rows: rows => rows.map(attempt)},
  {id: "review", label: "Review", decoder: "decodeTicketReview", rows: reviewRows},
  {id: "relations", label: "Relations", decoder: "decodeTicketRelations", rows: rows => rows.map(relation)},
  {id: "attachments", label: "Attachments", decoder: "decodeTicketAttachments", rows: attachmentRows,
    hint: "PNG, JPEG, WebP, MP4, WebM, MP3, Ogg, WAV, Markdown, text and test results open in the inspector."},
  {id: "history", label: "History", decoder: "decodeTicketHistory", rows: rows => rows.map(history)},
];

function legacySectionBody(pane, section) {
  const state = pane.sections.get(section.id);
  if (!state || (state.status === "loading" && !state.rows.length)) return [note("Loading…", "hint")];
  const nodes = [section.id === "history" ? pane.actions.noteComposer() : null, state.error ? note(state.error, "warning") : null];
  if (state.rows.length) nodes.push(el("ul", {className: "records"}, ...section.rows(state.rows, {media: pane.app.media(pane.view.project)})));
  else if (!state.error) nodes.push(note(`No ${section.label.toLowerCase()} recorded.`, "hint"));
  if (state.next) nodes.push(button(state.status === "loading" ? "Loading…" : "Load more", () => pane.loadSection(section.id, true), {data: {key: `more:${section.id}`}}));
  return nodes;
}

/** Legacy section disclosures for Notes/Work until T4/T7 register custom panel renderers. */
export function legacySectionDisclosures(pane, ids) {
  return sections.filter(s => ids.includes(s.id)).map(section => disclosure({
    label: section.label, key: `detail:${section.id}`, expanded: pane.open.has(section.id),
    onToggle: () => pane.toggleSection(section.id), content: () => legacySectionBody(pane, section),
  }));
}

/** Ticket detail entry point delegating to CL-864 T3 `renderTicketDetail` while keeping `.ext-card` top-level. */
export const ticketDetail = (detail, ctx) => renderTicketDetail(detail, ctx);

const copyFeedback = (text, label, notify) => { void globalThis.navigator?.clipboard?.writeText?.(text)?.catch?.(() => {}); notify?.(`Copied ${label}`); };
const copyOrIntent = (pane, part, value, label, notify) => (pane.host.can("copy_text")
  ? void pane.host.ask("copy_text", {project_id: pane.view.project, task_id: pane.view.id, part}).catch(() => {})
  : copyFeedback(value, label, notify));

/** Build the `renderTicketDetail` context wired to `DetailPane` state, host intents and browser fallbacks. */
export function buildTicketPaneContext(pane, repaint, notify = null) {
  const flip = name => value => { pane.flags[name] = value; repaint(); };
  return {
    open: pane.open, state: pane.sections, host: pane.host, handles: pane.extras.handles, openSources: pane.openSources,
    segment: pane.segmentState.activeFor("ticket"), canBack: pane.canBack, menuOpen: pane.flags.menu, submissionLoading: pane.flags.submissionLoading,
    requests: pane.extras.requests, earlierFiles: pane.extras.earlierFiles, submissions: pane.extras.submissions,
    submission: pane.extras.submission, selectedSubmissionId: pane.extras.selectedSubmissionId,
    metaOpen: pane.flags.meta, briefSourceOpen: pane.flags.briefSource, earlierOpen: pane.flags.earlier,
    facetName: (kind, id) => pane.app.facetName(kind, pane.view.project, id), media: pane.app.media(pane.view.project),
    onSegment: id => pane.selectSegment(id), onBack: () => void pane.back(), onClose: () => pane.close(),
    onMenu: () => flip("menu")(!pane.flags.menu), onToggleMenu: flip("menu"), onOpenTicket: ref => void pane.openRelated(ref),
    onFactChange: (what, node) => dispatchFactChange(pane, what, node), onNextStepAction: (step, node) => dispatchNextStep(pane, step, node),
    onCopyKey: key => copyFeedback(key, key, notify), onCopyUrl: url => copyFeedback(url, "link", notify),
    onCopySource: raw => copyOrIntent(pane, "source", raw, "source", notify), onCopyId: (v, label) => copyOrIntent(pane, "id", v, label, notify),
    onOpenLink: handle => void pane.host.ask("hand_out", {project_id: pane.view.project, handle}).catch(() => {}),
    onOpenMedia: (ref, trigger) => void pane.openEmbeddedMedia(ref, trigger),
    onInspectText: (item, trigger) => pane.textInspector.show(item, trigger),
    onOpenRequest: req => void openRequestInInbox(pane, req),
    onRetryWork: () => void pane.loadWork(false), onMoreWork: () => void pane.loadWork(true),
    onToggleMeta: flip("meta"), onToggleBriefSource: flip("briefSource"), onToggleEarlier: flip("earlier"),
    onToggleSource: (key, next) => { if (next) pane.openSources.add(key); else pane.openSources.delete(key); repaint(); },
    onSection: id => pane.toggleSection(id), onMore: id => pane.loadSection(id, true),
    legacyNotesSections: () => legacySectionDisclosures(pane, ["history"]),
    legacyWorkSections: () => legacySectionDisclosures(pane, ["attempts", "review"]),
  };
}

async function syncActiveSubmission(pane, rows, more, scope, signal) {
  const active = rows.find(r => r.is_current) ?? rows[0] ?? null;
  pane.extras.selectedSubmissionId = active?.id ?? null;
  if (!active) { pane.extras.submission = null; return; }
  if (pane.extras.submission?.summary?.id !== active.id) pane.extras.submission = null;
  if (more && pane.extras.submission?.summary?.id === active.id) return;
  const path = ticketReads.submissionDetail(scope.project_id, scope.parent_id, active.id);
  const detail = await pane.app.reader.json(path, "decodeSubmissionDetail", {...scope, object_id: active.id}, signal);
  pane.extras.submission = detail.data.item ?? null;
}

/** Load or page Work submissions and active submission detail, clearing stale results on confirmed empty lists. */
export async function loadWorkSubmissions(pane, more, signal) {
  const {project, id} = pane.view, scope = {project_id: project, parent_id: id};
  const prev = pane.extras.submissions ?? {rows: [], next: null, status: "loading", error: null};
  try {
    const page = await pane.app.reader.page(cursor => ticketReads.submissions(project, id, cursor), more ? prev.next : null, "decodeSubmissions", scope, signal);
    const rows = more && !page.reset ? [...prev.rows, ...page.data.rows] : page.data.rows;
    pane.extras.submissions = {rows, next: page.data.has_more ? page.data.next_cursor : null, status: "ready", error: null};
    await syncActiveSubmission(pane, rows, more, scope, signal);
    return null;
  } catch (error) {
    if (interrupted(error)) throw error;
    pane.extras.submissions = {...(pane.extras.submissions ?? prev), status: "error", error: failureText(error)};
    return settledFailure(error) ? null : error;
  }
}

/** Lazily load optional CL-864 T0/T8 reads (requests, earlier files, desktop link handles); tolerates 400/404. */
export async function loadOptionalTicketReads(pane, kind, signal) {
  const {project, id} = pane.view, scope = {project_id: project, parent_id: id};
  const tryRead = async (path, decoder, sc = scope) => {
    try { return (await pane.app.reader.json(path, decoder, sc, signal)).data; }
    catch (error) { if (interrupted(error)) throw error; return null; }
  };
  if (kind === "ticket") {
    pane.extras.requests = await tryRead(ticketReads.ticketRequests(project, id), "decodeTicketRequests");
    if (pane.host.can("handles")) pane.extras.handles = indexHostHandles(await pane.host.ask("handles", {project_id: project, task_id: id}).catch(() => null));
  } else if (kind === "files") {
    pane.extras.earlierFiles = await tryRead(ticketReads.earlierFiles(project, id), "decodeEarlierFiles");
  }
}

const toHex = buffer => [...new Uint8Array(buffer)].map(b => b.toString(16).padStart(2, "0")).join("");

/** Fetch an exact attachment URL, enforce byte bounds, and verify listed size and SHA-256 before returning bytes. */
export async function verifyFileBytes(item, {fetcher = (p, init) => host().fetch(p, init), signal} = {}) {
  if (!item?.path || !item.sha256) throw new Error("Exact file address or digest is missing.");
  const response = await fetcher(item.path, {...applicationFetch, signal});
  if (!response.ok) throw new Error(`Could not load file (${response.status}).`);
  const bytes = new Uint8Array(await response.arrayBuffer());
  if (bytes.byteLength > maxResultBytes) throw new Error("File exceeds the 4 MiB inspection limit.");
  if (item.size !== null && item.size !== undefined && Number(item.size) !== bytes.byteLength) throw new Error("File size does not match verified metadata.");
  if (toHex(await globalThis.crypto.subtle.digest("SHA-256", bytes)) !== item.sha256.toLowerCase()) throw new Error("File digest does not match verified SHA-256.");
  return bytes;
}

const emptyInspectorState = (loading = false) => ({loading, error: null, bytes: null, text: "", truncated: false, results: null, resultError: null, showFailures: false});

/** Accessible text, Markdown and test-result inspector (rows 99 & 155) with Styled/Raw toggle and SHA-256 check. */
export class TextFileInspector {
  model = new InspectorModel(); #dialog = null; #trigger = null; #abort = null; #state = emptyInspectorState();

  get open() { return this.#dialog !== null; }

  show(item, trigger, {fetcher} = {}) {
    this.teardown(); this.model.open([{...item, kind: "text", src: item.path}], 0, "single");
    this.#trigger = {node: trigger ?? null, key: trigger?.dataset?.key ?? null};
    this.#abort = new AbortController(); this.#state = emptyInspectorState(true);
    this.#dialog = el("dialog", {className: "inspector", attrs: {role: "dialog", "aria-modal": "true", "aria-labelledby": "text-inspector-title"},
      on: {cancel: e => { e.preventDefault(); e.stopPropagation?.(); this.close(); },
        keydown: e => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); e.stopImmediatePropagation?.(); this.close(); } }}});
    document.body.append(this.#dialog); this.#dialog.showModal(); this.#render();
    void this.#load(item, fetcher);
  }

  async #load(item, fetcher) {
    try {
      const bytes = await verifyFileBytes(item, {fetcher, signal: this.#abort.signal});
      const preview = decodeUtf8Preview(bytes, maxPreviewTextBytes);
      this.#state = {...this.#state, loading: false, bytes, text: preview.text, truncated: preview.truncated};
    } catch (error) {
      if (error?.name === "AbortError") return;
      this.#state = {...this.#state, loading: false, error: error?.message ?? "Could not read file."};
    }
    if (this.#dialog) this.#render();
  }

  #readResults() {
    if (!this.#state.bytes) return;
    try { this.#state = {...this.#state, results: parseTestResults(this.#state.bytes), resultError: null}; }
    catch (error) { this.#state = {...this.#state, results: null, resultError: error?.message ?? "Could not parse test results."}; }
    this.#render();
  }

  #controls(item) {
    const modeBtn = (mode, label) => button(label, () => { this.model.setTextMode(mode); this.#render(); },
      {data: {key: `text-mode:${mode}`}, attrs: {"aria-pressed": String(this.model.textMode === mode)}});
    return el("div", {className: "inspector-text-controls"}, modeBtn("styled", "Styled"), modeBtn("raw", "Raw"),
      isTestResultFileName(item.label) && this.#state.bytes ? button("Read test results", () => this.#readResults(), {data: {key: "text:read-results"}}) : null, downloadLink(item));
  }

  #body(item) {
    if (this.#state.loading) return note("Verifying file…", "hint");
    if (this.#state.error) return note(this.#state.error, "warning");
    const content = this.model.textMode === "raw"
      ? el("pre", {className: "plain"}, el("code", {text: this.#state.text})) : renderRichText(this.#state.text, {baseHeadingLevel: 3});
    return el("div", {className: "inspector-text-stage"}, this.#controls(item),
      this.#state.results ? renderTestResults(this.#state.results, {showFailures: this.#state.showFailures, onToggleFailures: v => { this.#state.showFailures = v; this.#render(); }}) : null,
      this.#state.resultError ? note(this.#state.resultError, "warning") : null,
      this.#state.truncated ? note("Showing first 128 KiB. Download to inspect the full file.", "small quiet") : null, content);
  }

  #render() {
    const item = this.model.current;
    this.#dialog.replaceChildren(
      el("div", {className: "inspector-head"}, el("h2", {text: stripBidi(item.label), attrs: {id: "text-inspector-title", tabindex: -1}}),
        button("Close", () => this.close(), {data: {key: "text-inspector:close"}})), this.#body(item));
    this.#dialog.querySelector("[data-key='text-inspector:close']")?.focus();
  }

  close() { const trigger = this.#trigger; this.teardown(); restoreInspectorFocus(trigger); }

  teardown() {
    this.#abort?.abort(); this.#abort = null;
    const dialog = this.#dialog; this.#dialog = this.#trigger = null;
    this.model.close(); dismissInspectorDialog(dialog, false);
  }
}
