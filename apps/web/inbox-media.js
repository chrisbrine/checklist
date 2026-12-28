/* A waiting media review as a server without the reads of rounds lists it: plain facts and its originals. The page of rounds is in media-page.js. */
import {el, facts, note} from "./dom.js";
import {record, when} from "./detail-view.js";
import {mediaCards, originalItem} from "./media-view.js";
import {waitingReviewNotice} from "./project-view.js";

function originals(row, media) {
  const items = (row.originals ?? []).map(original => originalItem(row, original, media.selector));
  if (!items.length) return note("No originals are available for this review target.", "hint");
  const cards = mediaCards(items, media);
  return el("ul", {className: "records"}, ...items.map((item, index) => record({
    title: item.label,
    pairs: [["Type", item.mime ?? "Unknown type"], ["Size", item.size ? `${item.size} bytes` : null], ["Version", item.version],
      ["SHA-256", item.sha256]],
    children: [cards[index]],
  })));
}

/** A media review target: read-only facts plus its verified originals for inspection and comparison. */
export function mediaSummary(row, ctx, media) {
  return [
    waitingReviewNotice("Read-only. Decide in the Checklist Mac app: open the project, then Media review.", "notice"),
    facts([["Project", ctx.projectName(row.project_id)], ["Status", row.status], ["Round", row.round_id], ["Target", row.target_id],
      ["Created", when(row.created_at)]]),
    el("h3", {text: "Originals"}),
    originals(row, media),
  ];
}
