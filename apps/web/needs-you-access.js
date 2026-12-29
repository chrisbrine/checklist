/* What the Needs You page does when the projects of its reader change. Everything of a project that went away leaves the screen and the memory of the page before anything is
 * read again, and an answer that was on its way changes nothing any more. */
import {isUncertain} from "./needs-you-commands.js";

/** A request of which only the place is known, without a word of it. */
export const nameless = row => ({project_id: row.project_id, id: row.id, title: "", status: null});

/** Forgets what the owner wrote for requests that are out of reach. A command without a certain outcome stays exactly as it was sent, with nothing beside it. */
function dropDrafts(writes, isLost) {
  for (const [key, form] of writes.forms) {
    if (!key.startsWith("request:") || !isLost(key)) continue;
    if (form.busy || form.retry) form.draft = {};
    else writes.forms.delete(key);
  }
}

/** The reader may not see this request. What the page said about it goes too, and so do the last words for a screen reader. */
export function dropRequest(page, {project_id: project, id}) {
  dropDrafts(page.app.writes, key => key.startsWith(`request:${project}:${id}:`));
  page.receipt.keep(one => one !== project);
  page.app.notify("");
}

/** A list keeps the rows of the other projects. Its cursor and its number were made for the old projects. */
function narrow(list, isKept) {
  list.keep(isKept);
  list.renew();
  if (!list.rows.length) list.isRead = false; // Nothing is known now, and that is not the same as nothing to do.
}

/** The drafts for requests of projects that the reader does not see any more. */
export function dropLostDrafts({writes, state}) {
  const kept = state.projects.map(({id}) => `request:${id}:`);
  dropDrafts(writes, key => !kept.some(start => key.startsWith(start)));
}

/** The projects that the page last knew, as one text. */
export const projectsOf = page => JSON.stringify(page.app.state.projects.map(({id}) => id).sort());

export function dropLost(page) {
  const isKept = id => page.maySee(id), {pane, steps} = page, {parked} = steps;
  for (const list of [page.list, page.tickets]) narrow(list, isKept);
  page.counts = {open: null, snoozed: null, tickets: null};
  page.receipt.keep(isKept);
  if (page.filter.project && !isKept(page.filter.project)) page.filter = {...page.filter, project: ""};
  if (parked && !isKept(parked.project_id)) steps.parked = isUncertain(page.app.writes, parked) ? nameless(parked) : null;
  dropLostDrafts(page.app);
  page.app.notify("");
  if (pane.row && !isKept(pane.row.project_id) && !pane.withdraw()) page.close();
}
