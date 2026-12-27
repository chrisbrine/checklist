import assert from "node:assert/strict";
import {installDom} from "./fake-dom.js";
import {defaultProject as project, loadExampleReply} from "./ticket-server.js";
import {loadWebCore} from "./web-core.js";
import {projectSelector} from "../routes.js";

installDom();
const {core, skip} = await loadWebCore();
const {App} = await import("../app.js");
export {skip, project};

export const projects = [{id: project, name: "Demo", tickets_readable: true, selector: projectSelector(project)}];
const names = {
  decodeRichTickets: "tickets-page", decodeEpics: "epics-page", decodeTriages: "triage-members",
  decodeTicketHistory: "triage-history", decodeTriageStays: "triage-stays",
  decodeTriageBatches: "triage-batches", decodeBatchDetail: "batch-detail", decodeProjectDetail: "project-more",
  decodeTicketDetail: "ticket-detail", decodeTicketRelations: "ticket-relations", decodeTicketRequests: "ticket-requests",
  decodeTicketAttachments: "ticket-attachments-more", decodeEarlierFiles: "earlier-files", decodeTicketHealth: "ticket-health",
  decodeTicketAttempts: "ticket-attempts", decodeTicketReview: "ticket-review", decodeTicketSources: "ticket-sources",
  decodeSubmissions: "submissions", decodeSubmissionDetail: "submission-detail",
};

/** Drive the production panes and Wasm decoders with the service's example replies. */
export function ticketApp(t, {capabilities = [], place, reply, adapt} = {}) {
  const calls = [], reads = [];
  if (capabilities.length) window.__checklistHost = {version: 1, capabilities, place, request(kind, payload) {
    calls.push({kind, payload});
    return reply?.(kind, payload) ?? {};
  }};
  const app = new App(core, assert.fail);
  app.session = {protect: (_signal, fn) => fn(), active: true};
  Object.assign(app.state, {surface: "project", project, projects, tab: "tickets"});
  app.loadReviews = async () => true;
  app.reader.json = async (path, decoder, scope) => {
    reads.push(path);
    const fixture = loadExampleReply(names[decoder]);
    assert.ok(fixture, decoder);
    await adapt?.(fixture, decoder, scope, path);
    return {data: JSON.parse(core[decoder](JSON.stringify(fixture), JSON.stringify(scope)))};
  };
  t.after(() => {
    clearTimeout(app.main.filterPop.debounce.timer);
    app.abort(); app.detail.clear(); app.main.clear();
    delete window.__checklistHost;
    delete window.__checklistPage;
  });
  return {app, calls, reads, pane: app.detail};
}
