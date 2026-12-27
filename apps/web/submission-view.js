/* Submissions chooser, checks, measures, playtest bundle, submission sources and all source runs (CL-864 T7, rows 148, 155, 156).
 * Keeps manifest IDs, digests and technical facts inside folded Verification info; never sends raw file paths or IDs to lookup intents. */
import {button, disclosure, el, facts, note} from "./dom.js";
import {formatWhen, plainText, scrubWorkPayload, workStateMark} from "./conversations-view.js";

function fileHandleFor(handles, attachmentId) {
  if (!handles || !attachmentId) return null;
  if (handles instanceof Map) return handles.get(attachmentId) ?? null;
  if (handles.files instanceof Map) return handles.files.get(attachmentId) ?? null;
  if (Array.isArray(handles.files)) return handles.files.find(entry => entry.id === attachmentId)?.handle ?? null;
  return handles[attachmentId] ?? null;
}

function submissionOptionLabel(row, index) {
  const when = formatWhen(row.created_at);
  const tag = row.is_current ? "Current" : `Earlier ${index}`;
  const kind = row.kind === "decision" ? "Decision" : "Files";
  return [tag, kind, when].filter(Boolean).join(" · ");
}

function chooserBar(rows, selectedId, onSelect) {
  if (rows.length <= 1) return null;
  return el("div", {className: "work-chooser", attrs: {role: "group", "aria-label": "Submissions"}},
    ...rows.map((row, index) => {
      const active = row.id === selectedId;
      return button(submissionOptionLabel(row, index), () => onSelect?.(row.id), {
        className: active ? "work-pill work-pill-active" : "work-pill",
        attrs: {"aria-pressed": active ? "true" : "false"},
        data: {key: `work:sub:${row.id}`},
      });
    }));
}

function fileActionButton(clean, available, {projectId, host, handles, onInspectFile, fileAction, onAsk}) {
  if (!available) return null;
  const handle = fileHandleFor(handles, clean.attachment_id);
  const keyId = clean.attachment_id ?? clean.name;
  if (host?.can("hand_out") && handle) {
    return button("Open / Show in Finder…", () => {
      const payload = {project_id: projectId, handle};
      if (onAsk) return onAsk("hand_out", payload);
      return void host.ask("hand_out", payload).catch(() => {});
    }, {className: "work-btn work-quiet-btn", data: {key: `work:file:${keyId}`}});
  }
  if (fileAction) return fileAction(clean);
  if (!onInspectFile) return null;
  return button("Inspect", e => onInspectFile(clean, e.currentTarget), {className: "work-btn work-quiet-btn", data: {key: `work:inspect:${keyId}`}});
}

function submissionFileRow(file, fileCtx) {
  const clean = scrubWorkPayload(file);
  const available = clean.availability === "available";
  const meta = [plainText(clean.role), available ? null : `Unavailable (${plainText(clean.availability)})`].filter(Boolean).join(" · ");
  return el("li", {className: "work-compact-row work-file-row"},
    el("div", {className: "work-row-head"},
      el("span", {className: "work-row-title", text: plainText(clean.name)}),
      meta ? el("span", {className: available ? "micro quiet" : "micro change", text: meta}) : null,
      fileActionButton(clean, available, fileCtx)));
}

function measuresTable(measures) {
  if (!Array.isArray(measures) || !measures.length) return null;
  const cols = ["Measure", "Before", "After", "Limit"];
  const head = el("thead", {}, el("tr", {}, ...cols.map(c => el("th", {text: c, attrs: {scope: "col"}}))));
  const rows = measures.map(m => {
    const unit = m.unit ? ` ${plainText(m.unit)}` : "";
    const cell = v => (v !== null && v !== undefined && v !== "" ? `${plainText(v)}${unit}` : "—");
    return el("tr", {}, el("td", {text: plainText(m.name)}), el("td", {text: cell(m.before)}),
      el("td", {text: cell(m.after)}), el("td", {text: cell(m.limit)}));
  });
  return el("div", {className: "work-subsection"},
    el("h4", {text: "Measures"}),
    el("div", {className: "work-table-wrap"}, el("table", {className: "work-table"}, head, el("tbody", {}, ...rows))));
}

function checksList(checks) {
  if (!Array.isArray(checks) || !checks.length) return null;
  return el("div", {className: "work-subsection"},
    el("h4", {text: "Checks"}),
    el("ul", {className: "work-compact-list"}, ...checks.map(check => {
      const ok = ["pass", "passed", "ok", "clean"].includes(plainText(check.result).toLowerCase());
      return el("li", {className: "work-compact-row"},
        el("div", {className: "work-row-head"},
          el("span", {className: "work-row-title", text: plainText(check.name)}),
          workStateMark(ok ? "accept" : "change", ok ? "accept" : "change", plainText(check.result))),
        check.detail ? el("p", {className: "small quiet work-subline", text: plainText(check.detail)}) : null);
    })));
}

function playtestBlock(playtest, fileCtx) {
  if (!playtest) return null;
  const files = Array.isArray(playtest.files) ? playtest.files : [];
  return el("div", {className: "work-subsection"},
    el("h4", {text: "Playtest bundle"}),
    facts([
      ["Scenario", plainText(playtest.scenario)], ["Build", plainText(playtest.build)],
      ["Version", plainText(playtest.version)], ["Platform", plainText(playtest.platform)],
    ]),
    files.length ? el("ul", {className: "work-compact-list"}, ...files.map(f => submissionFileRow(f, fileCtx))) : null);
}

function verifyFactsDisclosure(key, items, expanded, onToggle) {
  if (!Array.isArray(items) || !items.length) return null;
  return disclosure({
    label: "Verification info", key, expanded: expanded.has(key), onToggle: (k, next) => onToggle?.(k, next),
    content: () => [facts(items.map(f => [plainText(f.name), plainText(f.value)]))],
  });
}

function sourceRunRow(run, {expanded, onToggle}) {
  const clean = scrubWorkPayload(run);
  const ok = ["clean", "pass", "passed", "completed"].includes(plainText(clean.result || clean.state).toLowerCase());
  const title = plainText(clean.kind).replaceAll("_", " ") || "Source run";
  const meta = [clean.submission_id ? null : "Without a submission", formatWhen(clean.finished_at || clean.started_at)].filter(Boolean).join(" · ");
  return el("li", {className: "work-compact-row"},
    el("div", {className: "work-row-head"},
      el("span", {className: "work-row-title", text: title}),
      workStateMark(ok ? "accept" : "wait", ok ? "accept" : "wait", plainText(clean.result || clean.state)),
      meta ? el("span", {className: "micro quiet", text: meta}) : null),
    verifyFactsDisclosure(`work:src-facts:${clean.id}`, clean.facts, expanded, onToggle));
}

function submissionMetaLine(sum) {
  return [
    sum.is_current ? "Current submission" : "Earlier submission",
    sum.kind === "decision" ? "Recorded decision" : "Files submission",
    sum.author ? plainText(sum.author) : null,
    formatWhen(sum.created_at),
  ].filter(Boolean).join(" · ");
}

function submissionBody(detail, fileCtx, {expanded, onToggle}) {
  const clean = scrubWorkPayload(detail);
  const sum = clean.summary ?? {};
  const files = Array.isArray(clean.files) ? clean.files : [];
  const sources = Array.isArray(clean.sources) ? clean.sources : [];
  const filesNode = files.length ? el("div", {className: "work-subsection"}, el("h4", {text: "Evidence files"}),
    el("ul", {className: "work-compact-list"}, ...files.map(f => submissionFileRow(f, fileCtx)))) : null;
  const sourcesNode = sources.length ? el("div", {className: "work-subsection"}, el("h4", {text: "Submission sources"}),
    el("ul", {className: "work-compact-list"}, ...sources.map(r => sourceRunRow(r, {expanded, onToggle})))) : null;
  return el("div", {className: "work-card work-submission-detail"},
    el("p", {className: "small quiet work-subline", text: submissionMetaLine(sum)}),
    clean.decision?.text ? el("blockquote", {className: "work-decision-quote", text: plainText(clean.decision.text)}) : null,
    filesNode, checksList(clean.checks), measuresTable(clean.measures), playtestBlock(clean.playtest, fileCtx),
    sourcesNode, verifyFactsDisclosure(`work:sub-facts:${sum.id ?? "current"}`, clean.facts, expanded, onToggle));
}

function sourceLookupButton(projectId, taskId, host, onAsk) {
  if (!host?.can("source_lookup") || !projectId || !taskId) return null;
  return button("Find a source run by ID…", () => {
    const payload = {project_id: projectId, task_id: taskId};
    if (onAsk) return onAsk("source_lookup", payload);
    return void host.ask("source_lookup", payload).catch(() => {});
  }, {className: "work-btn work-quiet-btn", data: {key: "work:source_lookup"}});
}

function allSourcesFold({projectId, taskId, sources, host, expanded, onToggle, onAsk, onMoreSources}) {
  const allSources = (Array.isArray(sources?.rows) ? sources.rows : []).map(item => scrubWorkPayload(item));
  const lookupBtn = sourceLookupButton(projectId, taskId, host, onAsk);
  if (!allSources.length && !lookupBtn) return null;
  return disclosure({
    label: allSources.length ? `All source runs (${allSources.length})` : "All source runs",
    key: "work:all-sources", expanded: expanded.has("work:all-sources"), onToggle: (k, next) => onToggle?.(k, next),
    content: () => [
      allSources.length ? el("ul", {className: "work-compact-list"}, ...allSources.map(r => sourceRunRow(r, {expanded, onToggle}))) : note("No source runs recorded.", "small quiet"),
      sources?.next ? button("Load more source runs", () => onMoreSources?.(), {className: "work-btn", data: {key: "work:more-sources"}}) : null,
      lookupBtn,
    ],
  });
}

function chosenSubmissionId(rows, selectedSubmissionId, submission) {
  if (selectedSubmissionId) return selectedSubmissionId;
  if (submission?.summary?.id) return submission.summary.id;
  return rows.find(r => r.is_current)?.id ?? rows[0]?.id ?? null;
}

/** Render submissions chooser, selected evidence detail, and All source runs (rows 148, 155, 156). */
export function renderSubmissionsSection(opts = {}) {
  const rows = (Array.isArray(opts.submissions?.rows) ? opts.submissions.rows : []).map(item => scrubWorkPayload(item));
  const activeId = chosenSubmissionId(rows, opts.selectedSubmissionId, opts.submission);
  const expanded = opts.expanded ?? new Set();
  const fileCtx = {projectId: opts.projectId, host: opts.host, handles: opts.handles, fileAction: opts.fileAction, onInspectFile: opts.onInspectFile, onAsk: opts.onAsk};
  const body = opts.state?.error
    ? el("div", {}, note(opts.state.error, "warning"), button("Retry", opts.onRetry, {data: {key: "work:retry"}}))
    : opts.submission
    ? submissionBody(opts.submission, fileCtx, {expanded, onToggle: opts.onToggle})
    : note(opts.state?.status === "loading" ? "Loading work…" : "No submission results recorded yet.", "small quiet");
  const sourcesNode = allSourcesFold({
    projectId: opts.projectId, taskId: opts.taskId, sources: opts.sources, host: opts.host,
    expanded, onToggle: opts.onToggle, onAsk: opts.onAsk, onMoreSources: opts.onMoreSources,
  });
  return el("section", {className: "work-section", attrs: {"aria-label": "Submissions"}},
    el("div", {className: "work-section-head"}, el("h3", {text: "Submissions"})),
    chooserBar(rows, activeId, opts.onSelectSubmission), body,
    opts.submissions?.next && opts.onMore ? button("Load more submissions", opts.onMore, {data: {key: "more:submissions"}}) : null,
    sourcesNode);
}
