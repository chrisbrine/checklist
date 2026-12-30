import {button, el} from "./dom.js";
import {ownerAllowed} from "./owner-actions.js";
import {openActions} from "./owner-dialog.js";
import {decisionStatus, mediaState} from "./owner-media-desk.js";
import {decisionForm, dismissFlag} from "./owner-media-inspection.js";

function willing(ctx, row) {
  return row && ctx.header.summary.state === "open" && !ctx.header.summary.type_retired
    && row.published && !row.missing.length && ownerAllowed(ctx.app, row.project_id);
}

function keepChoice(suggestion, draft) {
  if (draft.note != null || draft.winner_id) {
    return {disposition: suggestion.disposition, place: draft.winner_id ? null : suggestion.candidate};
  }
  return {suggestion: suggestion.id};
}

function preset(row, kind, draft = {}) {
  const suggestion = ["pending", "stale"].includes(row.disposition) ? row.review.suggestion : null;
  if (typeof kind === "number") {
    const advice = suggestion?.candidate === kind ? suggestion.id : null;
    return {place: kind, disposition: "accepted", advice};
  }
  if (kind === "note") return {focusNote: true};
  if (kind === "changes") return {disposition: "changes_requested", focusNote: true};
  if (kind === "flag") return {disposition: "needs_look"};
  if (kind === "suggestions") return {suggestion: suggestion?.id, next: true};
  if (kind === "keep" && suggestion) return keepChoice(suggestion, draft);
  return {disposition: "accepted"};
}

export function quickChoice(ctx, row, kind) {
  if (!willing(ctx, row)) return false;
  const {app, rounds, header} = ctx;
  const state = mediaState(app, row);
  if (state.busy || state.sent || state.group) return false;
  if (typeof kind === "number" && (kind > row.review.candidates || row.review.candidates < 2)) return false;
  const choice = preset(row, kind, state.draft);
  if (choice.next && !choice.suggestion) return false;
  rounds.select(row.id);
  const form = kind === "clear" ? dismissFlag(header.summary, row, row.review.suggestion.id)
    : decisionForm(header.summary, row, Boolean(choice.suggestion), choice);
  openActions(app, row.project_id, row.title, [form]);
  return true;
}

function pickButton(ctx, row, shown, place) {
  const name = shown.main.find(piece => !piece.file?.reference && piece.file?.candidate === place)?.label;
  const label = "Pick " + (name ?? "Candidate " + place);
  const suggested = row.advised_candidates.includes(place);
  return button(label, () => quickChoice(ctx, row, place), {
    data: {key: "pick:" + row.id + ":" + place},
    attrs: {"aria-label": label + (suggested ? ", suggested" : "") + " for " + shown.label,
      "aria-keyshortcuts": place <= 9 ? String(place) : null},
  });
}

function shortcuts(ctx, row, shown) {
  const make = (kind, text, key) => button(text, () => quickChoice(ctx, row, kind), {
    data: {key: kind + ":" + row.id}, attrs: {"aria-label": text + " · " + shown.label,
      "aria-keyshortcuts": ["K", "F"].includes(key) ? key + " Control+Shift+" + key + " Meta+Shift+" + key : key},
  });
  const count = row.review.candidates, keep = preset(row, "keep").suggestion;
  const clear = ["needs_look", "changes_requested"].includes(row.review.suggestion?.disposition);
  const still = !ctx.layout.loops && shown.main.some(piece => piece.kind === "image");
  return el("div", {className: "links", attrs: {role: "group", "aria-label": "Review " + shown.label}},
    ...Array.from({length: count > 1 ? count : 0}, (_, i) => pickButton(ctx, row, shown, i + 1)),
    keep && !(still && row.review.suggestion.candidate && count > 1) ? make("keep", "Keep suggestion", "K") : null,
    count < 2 ? make("accept", "Accept", "A") : null,
    make("changes", "Changes requested", "C"), make("flag", "Flag", "F"),
    clear ? make("clear", "Clear flags") : null);
}

export function reviewControls(ctx, row, shown) {
  if (!ownerAllowed(ctx.app, row.project_id)) return null;
  const state = mediaState(ctx.app, row);
  const active = willing(ctx, row) && !state.busy && !state.sent && !state.group;
  const status = decisionStatus(ctx.app, state);
  if (!active && !status) return null;
  return el("section", {className: "review-actions"}, status, active ? shortcuts(ctx, row, shown) : null);
}
