/* External item card for ticket detail (CL-E14, docs/external-integrations.md §7.5–§7.6). */
import {el} from "./dom.js";
import {
  categoryGlyph, formatLocalDate, formatLocalTime, integrationGlyph,
  resolveProvider, safeExternalUrl,
} from "./integrations-model.js";

const visibleLimit = 3;
const maxOpenCards = 64;
const openCards = new Set();
const numberFormat = new Intl.NumberFormat();

/** Reset remembered "Show N more" card expansion state (for session wipe or tests). */
export function clearOpenExternalCards() {
  openCards.clear();
}

const writeBackFailureReasons = {
  credential_rejected: ({provider}) => `${provider} refused the token.`,
  credential_expired: () => "The token has expired.",
  permission_missing: () => "The account is missing write permission.",
  approval_pending: () => "The token is waiting for organization approval.",
  installation_missing: ({scope}) => `The integration is not installed on this ${scope}.`,
  vault_unavailable: () => "The saved secret could not be read.",
  scope_not_found: ({scope}) => `The linked ${scope} could not be found.`,
  rate_limited: ({provider}) => `${provider} asked Checklist to wait before retrying.`,
  provider_unreachable: ({provider}) => `${provider} could not be reached. Checklist will retry automatically.`,
  item_deleted_or_transferred: ({item}) => `The ${item} was deleted or moved.`,
  paused_after_restore: () => "Updates are paused until links are resumed in the Mac app.",
};

function writeBackFailureCopy(code, info) {
  const noun = info.itemSingular || "item";
  const builder = writeBackFailureReasons[code];
  const detail = builder
    ? builder({provider: info.name, scope: info.scopeSingular, item: noun})
    : "Checklist will retry automatically.";
  return `Could not update the ${noun}. ${detail}`;
}

const fallbackStateLabels = {
  open: "Open",
  closed: "Closed",
  unknown: "Unknown",
};

function sortExternalRefs(refs) {
  const imported = [];
  const linked = [];
  for (const ref of refs) {
    if (ref?.relation === "imported") imported.push(ref);
    else if (ref) linked.push(ref);
  }
  return [...imported, ...linked];
}

function partitionRefs(items) {
  const visible = [];
  const hidden = [];
  for (let i = 0; i < items.length; i += 1) {
    const failed = items[i].last_receipt?.state === "failed";
    if (i < visibleLimit || failed) visible.push(items[i]);
    else hidden.push(items[i]);
  }
  return {visible, hidden};
}

function sharedObservedAt(items) {
  const formatted = items.map(item => formatLocalTime(item.observed_at)).filter(Boolean);
  if (formatted.length !== items.length || !formatted.length) return null;
  return new Set(formatted).size === 1 ? formatted[0] : null;
}

function keyNode(item, info) {
  const keyText = item.external_key || item.short_ref || "";
  const safe = safeExternalUrl(item.url, info.manifest, item.host ?? null);
  if (!safe) return el("span", {className: "ext-key-plain", text: keyText});
  return el("a", {
    className: "ext-link",
    data: {key: `ext-link:${item.provider_id}:${keyText}`},
    attrs: {
      href: safe,
      target: "_blank",
      rel: "noopener noreferrer",
      "aria-label": `Open ${keyText} on ${info.name}, opens in browser`,
    },
  }, el("span", {text: keyText}), el("span", {className: "ext-arrow", text: " ↗", attrs: {"aria-hidden": "true"}}));
}

function countsLine(counts) {
  if (!counts || (counts.events == null && counts.users == null)) return null;
  const parts = [];
  if (counts.events != null) parts.push(`${numberFormat.format(Number(counts.events))} events`);
  if (counts.users != null) parts.push(`${numberFormat.format(Number(counts.users))} users`);
  const lastSeen = formatLocalDate(counts.last_seen_at);
  if (lastSeen) parts.push(`last seen ${lastSeen}`);
  return parts.length ? el("p", {className: "ext-counts small quiet", text: parts.join(" · ")}) : null;
}

function normalizePlanText(prefix, rawText) {
  const trimmed = typeof rawText === "string" ? rawText.trim() : "";
  if (!trimmed) return null;
  const lowerPrefix = `${prefix.toLowerCase()}:`;
  if (trimmed.toLowerCase().startsWith(lowerPrefix)) return trimmed;
  const cleaned = trimmed.replace(/\s+when\s+(?:done|canceled|cancelled)\.?$/i, ".");
  const sentence = cleaned.endsWith(".") ? cleaned : `${cleaned}.`;
  return `${prefix}: ${sentence.charAt(0).toLowerCase()}${sentence.slice(1)}`;
}

function plannedLines(planned, isOpen) {
  if (!isOpen || !planned) return [];
  const lines = [
    normalizePlanText("On Done", planned.on_done_text),
    normalizePlanText("On cancel", planned.on_cancel_text),
  ].filter(Boolean);
  return lines.map(text => el("p", {className: "ext-plan small quiet", text}));
}

function receiptLine(receipt, info) {
  if (!receipt) return null;
  if (receipt.state === "pending") {
    return el("p", {className: "ext-receipt small"},
      el("span", {className: "state wait"}, integrationGlyph("pending"), el("span", {text: "Update waiting to be sent"})));
  }
  if (receipt.state === "failed") {
    return el("p", {className: "ext-receipt small"},
      el("span", {className: "state change"}, integrationGlyph("warning"), el("span", {text: writeBackFailureCopy(receipt.reason_code, info)})));
  }
  if (receipt.state === "applied") {
    const when = formatLocalTime(receipt.at);
    const label = [receipt.text || "External item updated", when].filter(Boolean).join(" · ");
    return el("p", {className: "ext-receipt small"},
      el("span", {className: "state accept"}, integrationGlyph("applied"), el("span", {text: label})));
  }
  return el("p", {className: "ext-receipt small quiet", text: receipt.text || "No update needed."});
}

function singleVisibilityLine(visibility) {
  if (visibility === "public") return el("p", {className: "ext-visibility small quiet", text: "Public. Anyone can read comments here."});
  if (visibility === "unknown") return el("p", {className: "ext-visibility small quiet", text: "Visibility unknown. Treat comments as public."});
  return null;
}

function multiVisibilityFooter(items) {
  const hasPublic = items.some(item => item.visibility === "public");
  const hasUnknown = items.some(item => item.visibility === "unknown");
  if (hasPublic && hasUnknown) {
    return el("p", {className: "ext-footer small quiet", text: "Public and unknown-visibility items are marked above. Treat comments there as public."});
  }
  if (hasPublic) return el("p", {className: "ext-footer small quiet", text: "Public items are marked above. Anyone can read comments posted there."});
  if (hasUnknown) return el("p", {className: "ext-footer small quiet", text: "Visibility unknown for marked items. Treat comments as public."});
  return null;
}

function visibilityTag(visibility, multi) {
  if (!multi) return null;
  if (visibility === "public") return el("span", {className: "ext-vis-tag micro quiet", text: "Public"});
  if (visibility === "unknown") return el("span", {className: "ext-vis-tag micro quiet", text: "Visibility unknown"});
  return null;
}

function itemDetailNodes(item, info, isOpen, multi) {
  const counts = countsLine(item.counts);
  const receipt = receiptLine(item.last_receipt, info);
  const plans = plannedLines(item.planned, isOpen);
  if (multi) return [counts, receipt ?? plans[0] ?? null].filter(Boolean);
  return [counts, singleVisibilityLine(item.visibility), ...plans, receipt].filter(Boolean);
}

function renderItem(item, {providers, isOpen, multi, showObserved}) {
  const info = resolveProvider(providers, item.provider_id, item.provider_name);
  const stateText = item.state_label || fallbackStateLabels[item.normalized_state] || "Unknown";
  const observed = showObserved ? formatLocalTime(item.observed_at) : null;
  return el("li", {className: "ext-item"},
    el("div", {className: "ext-head"},
      el("span", {className: "ext-provider"}, categoryGlyph(item.category ?? info.category), el("span", {text: info.name})),
      keyNode(item, info),
      visibilityTag(item.visibility, multi),
      el("span", {className: "ext-state small quiet", text: stateText})),
    observed ? el("p", {className: "ext-observed micro quiet", text: `As of ${observed}`}) : null,
    ...itemDetailNodes(item, info, isOpen, multi));
}

function rememberOpen(cardKey, open) {
  if (open) {
    openCards.add(cardKey);
    if (openCards.size > maxOpenCards) openCards.delete(openCards.values().next().value);
  } else {
    openCards.delete(cardKey);
  }
}

function moreDisclosure(hidden, cardKey, itemCtx) {
  if (!hidden.length) return null;
  const details = el("details", {className: "ext-more-details", attrs: {open: openCards.has(cardKey)}},
    el("summary", {className: "ext-more-summary link", text: `Show ${hidden.length} more`, data: {key: `ext:more:${cardKey}`}}),
    el("ul", {className: "ext-list ext-list-more"}, ...hidden.map(item => renderItem(item, itemCtx))));
  details.addEventListener("toggle", () => rememberOpen(cardKey, Boolean(details.open)));
  return details;
}

/** Render the External item / External items card for a ticket detail pane, or null when unlinked. */
export function externalItemsCard(refs, options = {}) {
  if (!Array.isArray(refs) || !refs.length) return null;
  const sorted = sortExternalRefs(refs);
  const multi = sorted.length > 1;
  const sharedTime = sharedObservedAt(sorted);
  const cardKey = options.cardKey || `${sorted[0].provider_id}:${sorted[0].external_key || sorted[0].short_ref || "0"}`;
  const itemCtx = {
    providers: options.providers ?? null,
    isOpen: options.isOpen !== false,
    multi,
    showObserved: !sharedTime,
  };
  const {visible, hidden} = partitionRefs(sorted);
  return el("section", {className: "ext-card", attrs: {"aria-label": multi ? "External items" : "External item"}},
    el("div", {className: "ext-card-head"},
      el("h3", {text: multi ? "External items" : "External item"}),
      sharedTime ? el("span", {className: "ext-as-of micro quiet", text: `As of ${sharedTime}`}) : null),
    el("div", {className: "record ext-card-body"},
      el("ul", {className: "ext-list"}, ...visible.map(item => renderItem(item, itemCtx))),
      moreDisclosure(hidden, cardKey, itemCtx),
      multi ? multiVisibilityFooter(sorted) : null));
}
