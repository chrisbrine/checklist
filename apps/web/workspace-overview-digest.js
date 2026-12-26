import {ticketKey} from "./workspace-overview-model.js";

/** Create once for a browser installation/account session. The desktop supplies its own visit with
 * the same interface, so neither advance nor clear sends a page-chosen timestamp to the host. */
export function overviewDigest(now = Date.now) {
  const saved = new Map();
  function begin(project) {
    const entry = now(), previous = saved.get(project);
    const since = Math.min(previous?.time ?? entry - 86400000, entry);
    // Hold the first window even if several days pass before a clipped digest is opened again.
    const baseline = previous ?? {time: since};
    saved.set(project, baseline);
    function record(time) {
      if (saved.get(project) === baseline) baseline.time = Math.max(baseline.time, time);
    }
    return {
      since: new Date(since).toISOString(),
      first: !previous,
      advance: () => record(entry),
      clear() {
        record(now());
        return begin(project);
      },
    };
  }
  return {begin, revoke: project => saved.delete(project), reset: () => saved.clear()};
}

export function digestTitle(visit) {
  if (visit.first) return "Completed · Last 24 hours";
  const date = new Date(visit.since);
  return "Completed since " + date.toLocaleString(undefined, {month: "short", day: "numeric", hour: "numeric", minute: "2-digit"});
}

/** Count only pages reached consecutively from the beginning. A missing middle page cannot enable Clear. */
export function trackDigest(trail, cursor, page) {
  const keys = page.rows.map(ticketKey);
  const part = {keys, total: page.total, next: page.next_cursor};
  if (!cursor) return [part];
  // Previous cursors may differ from forward cursors. A revisit must reproduce that whole page.
  const same = trail.findIndex(old => old.total === page.total && old.keys.length === keys.length &&
    old.keys.every((key, index) => key === keys[index]));
  if (same >= 0) return [...trail.slice(0, same), part];
  const previous = trail.findIndex(old => old.next === cursor && old.total === page.total);
  if (previous < 0) return [];
  return [...trail.slice(0, previous + 1), part];
}

export function canClear(trail, page) {
  if (page.total === "0" || page.has_more || !page.rows.length) return false;
  const displayed = trail.flatMap(part => part.keys);
  return page.total === String(displayed.length) && new Set(displayed).size === displayed.length;
}

const sessions = new WeakMap();
export function sessionDigest(session) {
  if (!sessions.has(session)) sessions.set(session, overviewDigest());
  return sessions.get(session);
}
