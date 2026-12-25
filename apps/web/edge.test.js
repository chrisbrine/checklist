import assert from "node:assert/strict";
import {test} from "node:test";
import {defaultFilters, paths, projectSelector} from "./routes.js";
import {passesEdge} from "./testing/edge.js";

/* CL-877: the page read the Media review list with a query name that the web edge did not know. The edge answered 404 by itself, so the page
 * never showed a review, and every test passed because none had an edge. */
const filters = {...defaultFilters(), text: "two words & more", assignee: "Robin", status: "done", tag: "t", epic: '["p","e"]', triage: '["p","g"]', archived: true};
const inbox = {project: "project.one", status: "snoozed", text: "ä"};
const cursor = "A".repeat(59), id = "project.dotted/v1";

const reads = {
  allTickets: [paths.allTickets(filters, cursor, {facets: "none"}), paths.allTickets(defaultFilters(), null)],
  tickets: [paths.tickets(id, filters, cursor, {facets: "none"}), paths.tickets(id, defaultFilters(), null)],
  ticketDelta: [paths.ticketDelta(id, ["a", "b"], filters)],
  allTicketDelta: [paths.allTicketDelta(["a", "b"], filters)],
  triages: [paths.triages(id, null), paths.triages(id, cursor)],
  triage: [paths.triage(id, "g", null), paths.triage(id, "g", cursor)],
  epics: [paths.epics(id, null), paths.epics(id, cursor)],
  project: [paths.project(id)],
  policy: [paths.policy(id)],
  taxonomy: [paths.taxonomy(id)],
  ticket: [paths.ticket(id, "task one")],
  section: ["attempts", "review", "relations", "attachments"].flatMap(name => [paths.section(id, "t", name, null), paths.section(id, "t", name, cursor)]),
  history: [paths.history(id, "t", null), paths.history(id, "t", cursor)],
  inbox: [paths.inbox({}, null), paths.inbox(inbox, cursor)],
  mediaReviews: [paths.mediaReviews(id, null), paths.mediaReviews(id, cursor)],
  request: [paths.request(id, "é")],
  roster: [paths.roster(null), paths.roster(cursor)],
  agents: [paths.agents(id, "m", null), paths.agents(id, "m", cursor)],
  received: [paths.received(id, "s", null), paths.received(id, "s", cursor)],
  message: [paths.message(id, "s", "m")],
};

test("the web edge lets every read of the page through", () => {
  assert.deepEqual(Object.keys(reads).sort(), Object.keys(paths).sort(), "a new read of the page needs its line here and its rule in the edge");
  for (const path of [...Object.values(reads).flat(), "/v1/web/session", "/v1/projects", "/v1/workspace/bootstrap", "/v1/events", `/v1/events?cursor=${cursor}`]) {
    assert.ok(passesEdge(path), path);
  }
});

test("the web edge refuses a query name that it does not know", () => {
  for (const path of ["/v1/workspace?surface=requests&owner_inbox_kind=approval", "/v1/workspace?surface=tickets", "/v1/tickets?project_id=bad",
    `/v1/projects/${projectSelector(id)}/policy?limit=5`, "/v1/unknown"]) assert.equal(passesEdge(path), false, path);
});
