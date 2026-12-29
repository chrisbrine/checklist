/* What the pages of a Mac app release read and show (CL-1028).
 *
 * app/lists has the page-names.json of its commit. A test of the app keeps that file equal to the app. Two commits can have the same app and different files, so there can be more
 * than one. The releases before 29 December 2026 have none. For them the fields come from the Swift source, and older-reads.json says what they ask. Remove that part and the
 * file when no such release can come back. */
import {existsSync, readFileSync, readdirSync} from "node:fs";
import {join} from "node:path";

const json = (...path) => JSON.parse(readFileSync(join(...path), "utf8"));
const older = {
  media: ["ChecklistSharedWeb/MediaSurface.swift", "fields"], needs_you: ["ChecklistSharedNeedsYou/NeedsYouReads.swift", "fields"], tickets: ["ChecklistSharedTickets/TicketsReads.swift", "fields"],
  overview: ["ChecklistWorkspaceSummary/SummaryReads.swift", "overviewFields"], project_info: ["ChecklistWorkspaceSummary/SummaryReads.swift", "projectInfoFields"],
  agents: ["ChecklistWorkspacePeople/PeopleReads.swift", "agentsFields"], activity: ["ChecklistWorkspacePeople/PeopleReads.swift", "activityFields"],
};

/** The names in `static let NAME = [...]`, or in lists that are joined with `union` and `subtracting`. */
export function namesOf(source, name) {
  const start = source.search(new RegExp(`static let ${name}\\b`));
  let rest = source.slice(source.indexOf("=", start) + 1).replace(/\/\/.*/g, "");
  const take = pattern => { const found = pattern.exec(rest); if (found) rest = rest.slice(found[0].length); return found; };
  const value = () => {
    const list = take(/^\s*\[([^\]]*)\]/), other = list ? null : take(/^\s*([a-z]\w*)/);
    if (start < 0 || !list && !other) throw new Error(`the list ${name} of this older app cannot be read`);
    let found = list ? new Set([...list[1].matchAll(/"([a-z0-9_.]+)"/g)].map(([, one]) => one)) : namesOf(source, other[1]);
    for (let call; (call = take(/^\s*\.(union|subtracting)\(/)); take(/^\s*\)/)) found = call[1] === "union" ? found.union(value()) : found.difference(value());
    return found;
  };
  return value();
}

/** The lists of the app in this folder. `closes`: it does not leave out a name that it does not list, it closes the page (before CL-993). */
export function lists(app) {
  const own = join(app, "lists");
  if (existsSync(own)) return {closes: false, all: readdirSync(own).sort().map(name => json(own, name).pages)};
  const source = file => readFileSync(join(app, "Sources", file), "utf8");
  return {
    closes: !source("ChecklistSharedWeb/DesktopProjection.swift").includes("leftOut("),
    all: [Object.fromEntries(Object.entries(json(import.meta.dirname, "older-reads.json").reads).map(([page, reads]) => {
      const [file, name] = older[page];
      return [page, {fields: [...namesOf(source(file), name)], reads}];
    }))],
  };
}
