/* The field lists of a Mac app release (CL-1028).
 *
 * Tests/Shared/page-names.json says what each page reads and shows, and a test of the app keeps it equal to the app. The releases before 29 December 2026 have no such
 * file. For them the lists come from the Swift source, and what the pages ask comes from the file of today. Remove that part when no such release can come back. */
import {existsSync, readFileSync} from "node:fs";
import {join} from "node:path";

const pages = file => JSON.parse(readFileSync(file, "utf8")).pages;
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

/** The pages of the app in this copy of its apps/macos. `today`: the page-names.json of this commit. `closes`: it does not leave out a name that it does not list, it closes the page (before CL-993). */
export function lists(app, today) {
  const own = join(app, "Tests/Shared/page-names.json");
  if (existsSync(own)) return {closes: false, pages: pages(own)};
  const source = file => readFileSync(join(app, "Sources", file), "utf8");
  return {
    closes: !source("ChecklistSharedWeb/DesktopProjection.swift").includes("leftOut("),
    pages: Object.fromEntries(Object.entries(pages(today)).filter(([page]) => older[page]).map(([page, {reads}]) => {
      const [file, name] = older[page];
      return [page, {fields: [...namesOf(source(file), name)], reads: reads.map(({fields: _, ...read}) => read)}];
    })),
  };
}
