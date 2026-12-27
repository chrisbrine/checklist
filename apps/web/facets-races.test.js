import assert from "node:assert/strict";
import {test} from "node:test";
import {emptyFacets, jsonHeaders, makeFacets, makeLiveHarness, makeTicket, makeTicketPage, okJson, project, skip, ui, waitFor} from "./testing/facets-fixture.js";

test("CL-694/CL-695 F1 B1: SSE reset refreshes main facets before open detail pane even when list is slower", {skip}, async t => {
  let facets = makeFacets("v1"), delayList = false;
  const order = [];
  const row = makeTicket(1, {triage_id: "tr-1"});
  const {app, workspace, send, bootCount} = makeLiveHarness(t, async path => {
    if (/\/tickets\/t-1$/.test(path.split("?")[0])) {
      order.push("detail");
      return okJson({schema_version: 1, item: {summary: row, brief: "", acceptance: [], evidence: null}});
    }
    if (path.includes("/tickets/t-1/")) return new Response("", {status: 404});
    if (path.startsWith("/v1/workspace")) return new Response("", {status: 404}); // The count of the Media review tab.
    if (delayList) await new Promise(resolve => setTimeout(resolve, 40));
    order.push("list");
    return okJson(makeTicketPage([{kind: "ticket", ticket: row}], {facets: path.includes("facets=none") ? emptyFacets : facets}));
  });
  try {
    await workspace.bootstrap(true);
    await app.detail.show({kind: "ticket", project, id: "t-1", title: "FC-1", row}, "ticket:t-1");
    assert.match(ui.detailBody.textContent, /Epic v1/);
    assert.match(ui.detailBody.textContent, /Triage v1/);

    order.length = 0;
    delayList = true;
    facets = makeFacets("v2");
    send(`event: reset\ndata: {"reason":"restart"}\n\n`);
    await waitFor(() => bootCount() === 2 && order.length >= 2);
    assert.deepEqual(order, ["list", "detail"]);
    assert.match(ui.detailBody.textContent, /Epic v2/);
    assert.match(ui.detailBody.textContent, /Triage v2/);
    assert.doesNotMatch(ui.detailBody.textContent, /Epic v1/);
  } finally { workspace.stop(); }
});

test("CL-694/CL-695 F1 B2: mid-flight invalidateFacets during filter does not wipe facets to empty", {skip}, async t => {
  let facets = makeFacets("v1"), releaseFilter = null, filterInFlight = null;
  const row = makeTicket(1, {triage_id: "tr-1"});
  const {app, workspace, calls, send} = makeLiveHarness(t, async path => {
    if (path.includes("facets=none")) {
      filterInFlight?.();
      await new Promise(resolve => { releaseFilter = resolve; });
      return okJson(makeTicketPage([{kind: "ticket", ticket: row}], {facets: emptyFacets}));
    }
    return okJson(makeTicketPage([{kind: "ticket", ticket: row}], {facets}));
  });
  try {
    await workspace.bootstrap(true);
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic v1"));

    calls.length = 0;
    facets = makeFacets("Fresh");
    const started = new Promise(resolve => { filterInFlight = resolve; });
    const pendingFilter = app.filter({...app.state.filters, status: "queued"});
    await started;
    send(`event: change\nid: p-1\ndata: ${JSON.stringify({project_id: project, projection: "projects"})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "p-1");
    releaseFilter();
    await pendingFilter;

    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")), "re-reads fresh facets");
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic Fresh"));
    assert.equal(app.main.page.data.tickets_page.facets.epics[0]?.name, "Epic Fresh");
  } finally { workspace.stop(); }
});

test("CL-694/CL-695 F1 B2: mid-flight invalidateFacets during loadMore 409 CURSOR_RESET re-reads fresh facets", {skip}, async t => {
  let facets = makeFacets("v1"), holdReset = false, resetInFlight = null, releaseReset = null;
  const row = makeTicket(1, {triage_id: "tr-1"});
  const {app, workspace, calls} = makeLiveHarness(t, async path => {
    if (path.includes("cursor=c2")) {
      return new Response(JSON.stringify({error: {code: "CURSOR_RESET", message: "List changed"}}), {status: 409, headers: jsonHeaders});
    }
    if (holdReset && path.includes("facets=none")) {
      resetInFlight?.();
      await new Promise(resolve => { releaseReset = resolve; });
      return okJson(makeTicketPage([{kind: "ticket", ticket: row}], {facets: emptyFacets}));
    }
    return okJson(makeTicketPage([{kind: "ticket", ticket: row}], {
      hasMore: !path.includes("facets=none"), cursor: !path.includes("facets=none") ? "c2" : null, facets: path.includes("facets=none") ? emptyFacets : facets,
    }));
  });
  try {
    await workspace.bootstrap(true);
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic v1"));

    calls.length = 0;
    holdReset = true;
    facets = makeFacets("ResetFresh");
    const started = new Promise(resolve => { resetInFlight = resolve; });
    const pendingMore = app.main.loadMore(true);
    await started;
    app.main.invalidateFacets(project);
    releaseReset();
    await pendingMore;

    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("cursor=") && !p.includes("facets=none")));
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic ResetFresh"));
    assert.equal(app.main.page.data.tickets_page.facets.epics[0]?.name, "Epic ResetFresh");
  } finally { workspace.stop(); }
});
