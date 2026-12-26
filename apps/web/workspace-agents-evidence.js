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
const nobody = new Set();

export class Evidence {
  /** The newest entry of each session that any list had: `agent`, and the `number` of the read that it came with. */
  #entries = new Map();
  /** For each computer what the last complete answer of each kind had. A read up to `at` that found somebody else there proves nothing. */
  #censuses = new Map();
  /** For each project, and under null for all of them: the reads up to this number prove nothing, because something failed after they began. */
  #failures = new Map();
  /** How many sessions a computer had, by the number of the answer and by whether quiet ones count. */
  #counts = new Map();
  /** What was heard already: the number of the last answer of a list, and the lists that fail now. */
  #heard = new WeakMap();
  #failing = new WeakSet();

  /** Takes in what came since the last time. This has to happen after each read, before a list can leave the page. */
  hear(roster, parts, isQuiet) {
    for (const [key, list] of [[null, roster], ...parts]) {
      this.#hearFailure(key, list);
      const heard = this.#heard.get(list) ?? 0;
      if (!list.isRead || heard === list.number) continue;
      this.#heard.set(list, list.number);
      if (key === null) this.#hearRoster(list, isQuiet, heard);
      else this.#hearSessions(key, list);
    }
  }

  /** A list that fails again and again failed once: it blocks as long as it fails, and what was read after it began to fail is new. */
  #hearFailure(key, list) {
    if (!list.error) this.#failing.delete(list);
    else if (!this.#failing.has(list)) {
      this.#failing.add(list);
      this.#failures.set(key && projectOf(key), latestRead());
    }
  }

  #hearSessions(key, list) {
    for (const agent of list.rows) this.#place(agent, readOf(agent));
    const isEnded = key.endsWith(":ended");
    if (!list.next) this.#count(key.replace(/:ended$/, ""), isEnded ? "ended" : "current", {has: list.rows, who: isEnded ? covers.all : covers.current});
  }

  #hearRoster(roster, isQuiet, heard) {
    const who = isQuiet ? covers.current : covers.active, here = new Set(roster.rows.map(computerKey));
    for (const computer of roster.rows.filter(row => readOf(row) > heard)) {
      const key = computerKey(computer), {sessions, session_count: count} = computer, number = readOf(computer), known = this.#counts.get(key);
      for (const agent of sessions ?? []) this.#place(agent, number);
      if (sessions && BigInt(count) === BigInt(sessions.length)) this.#count(key, "roster", {has: sessions, who});
      // Without the names a new count still says that somebody came or left since the lists before it.
      else if (known?.isQuiet === isQuiet && known.count !== count) this.#count(key, "number", {at: number - 1});
      this.#counts.set(key, {count, isQuiet});
    }
    if (roster.next) return;
    const known = new Set([...this.#censuses.keys(), ...[...this.#entries.values()].map(({agent}) => placeOf(agent))]);
    for (const key of known) if (!here.has(key)) this.#count(key, "roster", {who}); // A computer that nobody works on is not in the list.
  }

  #place(agent, number) {
    const key = sessionKey(agent), known = this.#entries.get(key);
    if (!known || number >= known.number) this.#entries.set(key, {agent, number});
  }

  #count(key, kind, {has = [], who = covers.all, at = latestRead()}) {
    if (!this.#censuses.has(key)) this.#censuses.set(key, new Map());
    this.#censuses.get(key).set(kind, {at, who, has: has.length ? new Set(has.map(sessionKey)) : nobody});
  }

  /** A list leaves the page while its computer stays. If it failed, or had a session where that is not any more, only a newer read settles that now. */
  letGo(key, list) {
    if (list.error) this.#failures.set(projectOf(key), latestRead());
    for (const row of list.rows) {
      const own = sessionKey(row), now = placeOf(this.#entries.get(own)?.agent ?? row);
      if (now !== placeOf(row)) this.#count(now, own, {who: agent => sessionKey(agent) === own});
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
    return isLater(null) && isLater(agent.project_id) && [...(this.#censuses.get(place)?.values() ?? [])].every(({at, who, has}) => number > at || has.has(key) || !who(agent));
  }
}
