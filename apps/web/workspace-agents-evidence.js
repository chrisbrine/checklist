/* What the reads of one visit say about where each session is. A list can fail, be folded, or be closed with its session, and what it said counts on here. So nothing but a
 * newer read that finds the session makes its computer certain again. The lists on the page are for reading, and this is for acting. */
import {computerKey, latestRead, readOf, sessionKey} from "./workspace-agents-reads.js";
import {scopedParts} from "./routes.js";
import {isCurrent} from "./workspace-agents-roster.js";

/** The project in the key of a computer or of one of its lists. */
export const projectOf = key => scopedParts(key.slice(key.indexOf("["), key.lastIndexOf("]") + 1))?.[0];

const placeOf = agent => computerKey({project_id: agent.project_id, id: agent.machine_id ?? "unknown"});
/** Which sessions a list has when it is complete. Of the others it says nothing. */
const covers = {
  all: () => true,
  current: isCurrent,
  active: agent => isCurrent(agent) && ![agent.activity, agent.lifecycle].includes("quiet"),
};
const scopeOf = isQuiet => (isQuiet ? covers.current : covers.active);
const nobody = new Set();
/** The computer that a list belongs to, and the lists of a computer that were read. */
const computerOf = key => key.replace(/:ended$/, "");
const listsOf = (key, parts) => [...parts].filter(([part, list]) => computerOf(part) === key && list.isRead).map(([, list]) => list);

export class Evidence {
  /** The newest entry of each session that any list had: `agent`, the `number` of the read that it came with, and `at`, the newest read when it came. */
  #entries = new Map();
  /**
   * For each computer what the last complete answer of each kind had. Reads that ran at the same time can be answered in any order, so a read that began before this answer
   * came, up to `at`, proves nothing about a session that it lacks. An answer that leaves somebody out never takes the place of one that does not.
   */
  #censuses = new Map();
  /** For each project, and under null for all of them: the reads up to this number prove nothing, because something failed after they began. */
  #failures = new Map();
  /** For each computer the last number of sessions, once with and once without the quiet ones. See `#compare`. */
  #counts = new Map();
  /** What was heard already: the number of the last answer of a list, and the lists that fail now. */
  #heard = new WeakMap();
  #failing = new WeakSet();

  /** Takes in what came since the last time. This has to happen after each read, before a list can leave the page. */
  hear(roster, parts, isQuiet) {
    let isNew = false;
    for (const [key, list] of [[null, roster], ...parts]) {
      this.#hearFailure(key, list);
      const heard = this.#heard.get(list) ?? 0;
      if (!list.isRead || heard === list.number) continue;
      this.#heard.set(list, list.number);
      isNew = true;
      if (key === null) this.#hearRoster(list, isQuiet, heard);
      else this.#hearSessions(key, list, heard);
    }
    if (isNew) for (const [key, numbers] of this.#counts) this.#compare(numbers.get(isQuiet), listsOf(key, parts), isQuiet);
  }

  /** A list that fails again and again failed once: it blocks as long as it fails, and what was read after it began to fail is new. */
  #hearFailure(key, list) {
    if (!list.error) this.#failing.delete(list);
    else if (!this.#failing.has(list)) {
      this.#failing.add(list);
      this.#failures.set(key && projectOf(key), latestRead());
    }
  }

  #hearSessions(key, list, heard) {
    for (const agent of list.rows.filter(row => readOf(row) > heard)) this.#place(agent, readOf(agent));
    const isEnded = key.endsWith(":ended");
    if (!list.next) this.#count(computerOf(key), isEnded ? "ended" : "current", {has: list.rows, who: isEnded ? covers.all : covers.current});
  }

  #hearRoster(roster, isQuiet, heard) {
    const who = scopeOf(isQuiet), kind = `roster:${isQuiet}`, here = new Set(roster.rows.map(computerKey));
    for (const computer of roster.rows.filter(row => readOf(row) > heard)) {
      const key = computerKey(computer), {sessions, session_count: value} = computer, isNamed = Boolean(sessions) && BigInt(value) === BigInt(sessions.length);
      for (const agent of sessions ?? []) this.#place(agent, readOf(computer));
      if (isNamed) this.#count(key, kind, {has: sessions, who});
      this.#hearNumber(key, isQuiet, {value, isNamed, canHaveEnded: isQuiet && !sessions});
    }
    if (roster.next) return;
    const known = new Set([...this.#censuses.keys(), ...[...this.#entries.values()].map(({agent}) => placeOf(agent))]);
    for (const key of known) if (!here.has(key)) this.#count(key, kind, {who}); // A computer that nobody works on is not in the list.
  }

  /** A newer number does not settle a doubt that the one before it raised. */
  #hearNumber(key, isQuiet, number) {
    if (!this.#counts.has(key)) this.#counts.set(key, new Map());
    const numbers = this.#counts.get(key), last = numbers.get(isQuiet);
    if (last?.isDoubted) this.#count(key, "number", {at: last.at});
    numbers.set(isQuiet, {...number, at: latestRead(), isDoubted: false, isSame: last?.value === number.value, ended: last?.ended ?? (number.canHaveEnded ? null : 0)});
  }

  /**
   * The number of sessions of a computer has to fit its lists. When one of them does not, one of the two is older, and nobody knows which: the number can come last and be
   * right, or come first. That is a doubt until all lists that were read with this number fit it, or until they were read again after it came. The server of the older view
   * counts ended sessions with the quiet ones and does not say how many. That is unknown, and so nothing fits, until a list that was read again has shown the difference.
   */
  #compare(number, lists, isQuiet) {
    if (!number || number.isNamed || !lists.length) return;
    const who = scopeOf(isQuiet), rest = list => Number(number.value) - list.rows.filter(who).length;
    const before = lists.filter(list => list.number <= number.at);
    if (before.some(list => (list.next ? !number.isSame : rest(list) !== number.ended))) number.isDoubted = true;
    else if (number.isDoubted) {
      number.isDoubted = false;
      if (!before.length && number.canHaveEnded && !lists[0].next) number.ended = Math.max(0, rest(lists[0]));
    }
  }

  /** The lists to read once more: all of that computer are there, and the number still does not fit them. */
  unsettled(parts, isQuiet) {
    return [...this.#counts].flatMap(([key, numbers]) => {
      const number = numbers.get(isQuiet), own = [...parts].filter(([part]) => computerOf(part) === key);
      if (!number?.isDoubted || own.some(([, list]) => list.isRunning || list.error)) return [];
      return own.filter(([, list]) => list.isRead && list.number <= number.at).map(([part]) => part);
    });
  }

  /** The entry of the newest read counts. Two that ran at the same time and disagree prove nothing for either computer. */
  #place(agent, number) {
    const key = sessionKey(agent), known = this.#entries.get(key), isNewest = !known || number >= known.number;
    if (known && number <= known.at && placeOf(known.agent) !== placeOf(agent)) this.#doubt(isNewest ? agent : known.agent);
    if (isNewest) this.#entries.set(key, {agent, number, at: latestRead()});
  }

  /** Only a newer read makes the computer of this one session certain again. */
  #doubt(agent) {
    const own = sessionKey(agent);
    this.#count(placeOf(agent), own, {who: one => sessionKey(one) === own});
  }

  #count(key, kind, {has = [], who = covers.all, at = latestRead()}) {
    if (!this.#censuses.has(key)) this.#censuses.set(key, new Map());
    this.#censuses.get(key).set(kind, {at, who, has: has.length ? new Set(has.map(sessionKey)) : nobody});
  }

  /** A list leaves the page while its computer stays. If it failed, did not fit, or had a session where that is not any more, only a newer read settles that now. */
  letGo(key, list) {
    if (list.error) this.#failures.set(projectOf(key), latestRead());
    if ([...(this.#counts.get(computerOf(key))?.values() ?? [])].some(({isDoubted}) => isDoubted)) this.#count(computerOf(key), "number", {});
    for (const row of list.rows) {
      const {agent} = this.#entries.get(sessionKey(row)) ?? {agent: row};
      if (placeOf(agent) !== placeOf(row)) this.#doubt(agent);
    }
  }

  /** Forgets the projects that the reader may no longer see. */
  keep(isKept) {
    for (const map of [this.#censuses, this.#counts]) for (const key of [...map.keys()]) if (!isKept(projectOf(key))) map.delete(key);
    for (const project of [...this.#failures.keys()]) if (project !== null && !isKept(project)) this.#failures.delete(project);
    for (const [key, {agent}] of [...this.#entries]) if (!isKept(agent.project_id)) this.#entries.delete(key);
  }

  /**
   * What is known about a session: its newest entry, whether a list on the page still has it there, and whether its computer is certain. For that no list of its project may
   * fail, all rows on the page have to name the same computer, and nothing that was heard may be newer than the entry and speak against it.
   */
  about(key, roster, parts) {
    const entry = this.#entries.get(key);
    if (!entry) return null;
    const {agent} = entry, place = placeOf(agent), lists = [...parts].filter(([part]) => projectOf(part) === agent.project_id).map(([, list]) => list);
    const rows = [...roster.rows.flatMap(computer => computer.sessions ?? []), ...lists.flatMap(list => list.rows)].filter(row => sessionKey(row) === key).map(placeOf);
    const isListed = rows.includes(place);
    return {agent, isListed, isCertain: isListed && rows.every(row => row === place) && ![roster, ...lists].some(list => list.error) && this.#isProven(key, place, entry)};
  }

  #isProven(key, place, {agent, number}) {
    const isLater = project => number > (this.#failures.get(project) ?? 0);
    return isLater(null) && isLater(agent.project_id) && [...(this.#counts.get(place)?.values() ?? [])].every(({at, isDoubted}) => number > at || !isDoubted)
      && [...(this.#censuses.get(place)?.values() ?? [])].every(({at, who, has}) => number > at || has.has(key) || !who(agent));
  }
}
