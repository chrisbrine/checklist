/* Ticket list source badge, source:* tag deduplication and sources-facet filter controls (CL-E14). */
import {el} from "./dom.js";
import {categoryGlyph, formatLocalDate, integrationGlyph} from "./integrations-model.js";

const stateOptions = [
  ["", "Any"],
  ["open", "Open"],
  ["closed", "Closed"],
  ["update_failed", "Update failed"],
];

const stateLabels = {
  open: "Open",
  closed: "Closed",
  update_failed: "Update failed",
};

/** Remove `source:*` tags when a structured external badge or card is displayed. */
export function hideSourceTags(tags, hasExternalSource) {
  if (!Array.isArray(tags)) return [];
  if (!hasExternalSource) return tags;
  return tags.filter(tag => !String(tag?.name ?? "").toLowerCase().startsWith("source:"));
}

function badgeTooltip(source, provider, ref, stateWord) {
  const observed = formatLocalDate(source.observed_at);
  return [
    `${provider} ${source.external_key || ref}`.trim(),
    stateWord,
    observed ? `as of ${observed}` : null,
    source.update_failed ? "update failed" : null,
  ].filter(Boolean).join(", ");
}

function badgeSpoken(source, provider, ref, moreCount, stateWord) {
  return [
    `From ${provider}`,
    ref || null,
    moreCount > 0 ? `and ${moreCount} more` : null,
    stateWord || null,
    source.update_failed ? "update failed" : null,
  ].filter(Boolean).join(", ");
}

/** Quiet inline source badge for a ticket row's metadata line (no pill, preserves 46 px row height). */
export function sourceBadge(source) {
  if (!source || typeof source !== "object") return null;
  const provider = source.provider_name || "External source";
  const ref = source.short_ref || source.external_key || "";
  const moreCount = Number(source.more_count ?? 0);
  const visible = `${provider} ${ref}${moreCount > 0 ? ` +${moreCount}` : ""}`.trim();
  const stateWord = source.state_label ? source.state_label.toLowerCase() : "";
  const sign = source.update_failed ? integrationGlyph("warning") : categoryGlyph(source.category);
  return el("span", {
    className: source.update_failed ? "ext-row-badge ext-row-failed" : "ext-row-badge",
    attrs: {title: badgeTooltip(source, provider, ref, stateWord)},
  },
  sign,
  el("span", {className: "ext-row-badge-text", text: visible, attrs: {"aria-hidden": "true"}}),
  el("span", {className: "visually-hidden", text: badgeSpoken(source, provider, ref, moreCount, stateWord)}));
}

/** True when the server returned a non-empty `sources` facet or a source filter is currently active. */
export function hasSourcesFacet(facets, filters) {
  const list = facets?.sources;
  return (Array.isArray(list) && list.length > 0) || Boolean(filters?.source_provider) || Boolean(filters?.external_state);
}

function sourceSelect(name, label, options, current, onChange) {
  const values = new Set(options.map(([value]) => value));
  const full = current && !values.has(current) ? [...options, [current, "Selected source"]] : options;
  const control = el("select", {
    attrs: {name, id: `filter-${name}`},
    data: {key: `filter:${name}`},
    on: {change: event => onChange(event.currentTarget.value)},
  }, ...full.map(([value, text]) => el("option", {text, attrs: {value, selected: value === (current ?? "")}})));
  return el("label", {className: "field"}, el("span", {text: label}), control);
}

/** Source and optional External state selects for `ticketToolbar`, hidden when no sources facet exists. */
export function sourceFilterControls(filters, facets, onFilter) {
  if (!hasSourcesFacet(facets, filters)) return [];
  const sourceItems = (Array.isArray(facets?.sources) ? facets.sources : []).map(item => [
    item.id,
    item.count != null ? `${item.name} (${item.count})` : item.name,
  ]);
  const providerOptions = [["", "Any source"], ["none", "No external source"], ...sourceItems];
  const currentProvider = filters?.source_provider || "";
  const controls = [
    sourceSelect("source_provider", "Source", providerOptions, currentProvider, value => {
      const next = {...filters, source_provider: value};
      if (!value || value === "none") next.external_state = "";
      onFilter(next);
    }),
  ];
  if (currentProvider && currentProvider !== "none") {
    controls.push(sourceSelect("external_state", "External state", stateOptions, filters?.external_state || "", value => {
      onFilter({...filters, external_state: value});
    }));
  }
  return controls;
}

/** Human-readable active source filter summary (e.g. "Source: GitHub · Open"), or null if inactive. */
export function activeSourceLabel(filters, facets) {
  const provider = filters?.source_provider;
  if (!provider) return null;
  if (provider === "none") return "Source: No external source";
  const found = (Array.isArray(facets?.sources) ? facets.sources : []).find(item => item.id === provider);
  const name = found?.name || provider;
  const state = stateLabels[filters?.external_state];
  return state ? `Source: ${name} · ${state}` : `Source: ${name}`;
}

function projectState(raw) {
  if (raw === "open") return "open";
  if (raw === "closed" || raw === "resolved" || raw === "ignored") return "closed";
  return "unknown";
}

function ticketHasProvider(ticket, providerId) {
  if (ticket.source?.provider_id === providerId) return true;
  if (Array.isArray(ticket.external_refs) && ticket.external_refs.some(ref => ref.provider_id === providerId)) return true;
  return (ticket.tags ?? []).some(tag => String(tag?.name ?? "").toLowerCase() === `source:${providerId.toLowerCase()}`);
}

function ticketMatchesExternalState(ticket, wanted) {
  if (!wanted) return true;
  if (wanted === "update_failed") {
    return Boolean(ticket.source?.update_failed)
      || Boolean(ticket.external_refs?.some(ref => ref.last_receipt?.state === "failed"));
  }
  if (ticket.source?.normalized_state) return projectState(ticket.source.normalized_state) === wanted;
  if (Array.isArray(ticket.external_refs) && ticket.external_refs.length) {
    return ticket.external_refs.some(ref => projectState(ref.normalized_state) === wanted);
  }
  return false;
}

function sourceFilterActive(filters) {
  const provider = filters?.source_provider;
  return Boolean((provider && provider !== "none") || filters?.external_state);
}

function singleSourceHasFields(source, filters) {
  if (filters.source_provider && filters.source_provider !== "none" && !source.provider_id) return false;
  const state = filters.external_state;
  if (state === "update_failed") return typeof source.update_failed === "boolean";
  return (state !== "open" && state !== "closed") || Boolean(source.normalized_state);
}

/** True when a ticket row carries enough structured fields to evaluate active source filters locally. */
export function hasSourceFilterFields(ticket, filters) {
  if (!sourceFilterActive(filters) || !ticket?.source) return true;
  const more = Number(ticket.source.more_count ?? 0);
  if (Array.isArray(ticket.external_refs) && ticket.external_refs.length > more) return true;
  return more <= 0 && singleSourceHasFields(ticket.source, filters);
}

/** Local source-filter predicate used by `ticketMatchesFilters`. */
export function matchesSourceFilters(ticket, filters) {
  const provider = filters?.source_provider;
  if (!provider) return true;
  if (provider === "none") return !ticket.source && !(ticket.external_refs?.length);
  if (!ticketHasProvider(ticket, provider)) return false;
  return ticketMatchesExternalState(ticket, filters?.external_state || "");
}
