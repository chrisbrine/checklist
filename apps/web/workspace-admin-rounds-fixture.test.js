// The synthetic desk consumes each version once. No real network or project is involved.
export async function syntheticRound(scenario) {
  const {mountAdmin} = await import("/workspace-admin-rounds-page.js");
  let version = 0, fields = {}, preview = [], receipts = [], section = "", stage = scenario;
  const drafts = Object.fromEntries(("section mode items group filter decision note operation successors carry title rework epic " +
    "direction reason context_reason query ticket item").split(" ").map(name => [name, name === "note" ? 32 : 1024]));
  const items = [
    {ref: "a", title: "Harbour at dawn", detail: "North · Pending", canCarry: false},
    {ref: "b", title: "Breakwater", detail: "South · Changes requested", canRework: true, canCarry: true},
    {ref: "c", title: "Signal tower", detail: "North · Pending"},
  ];
  const calls = window.calls = [];
  let paged = "";
  function variation(display, controls) {
    if (stage === "page") {
      display.moves = ["items_next", "tickets_next", "epics_next"];
      controls.navigate = {...drafts, move: 20};
      if (!fields.query) display.tickets = [];
      if (paged) display[paged] = [{ref: "other", title: "Another choice"}];
      if (paged === "items") display.groups = [{ref: "other", title: "Another group"}];
    }
    if (stage === "facts") display.blockers = [calls.length ? "Pending decisions · 17" : "Pending decisions · 1"];
    if (stage === "moved") display.target = calls.length ? "other" : "original";
    if (stage === "changed") display.fields = {...fields, reason: "Previous reason"};
  }
  function snapshot(status = "ready") {
    const display = {title: "Coastal studies", state: "Open", section, fields, preview, receipts,
      items: stage === "empty" ? [] : items, groups: [{ref: "n", title: "North"}],
      epics: [{ref: "e", title: "Backgrounds"}], tickets: [{ref: "t", title: "ART-2 · Palette"}],
      context: ["<b>Check silhouettes</b>"], links: ["ART-2 · Palette"], blockers: stage === "blocked" ? ["Pending decisions · 1"] : []};
    const controls = {edit_round: drafts, preview_group: drafts, preview_rework: drafts, find_tickets: drafts, load_operation: drafts};
    variation(display, controls);
    const proposals = ["approve_context", "approve_direction", "keep_context", "migrate_context", "create_successor",
      "close_round", "cancel_round", "link_ticket", "clear_link", "send_result"];
    if (stage === "history") proposals.push("archive_round", "delete_round");
    if (preview.length) proposals.push(section === "rework" ? "create_rework" : "prepare_group");
    if (stage === "pending") proposals.push("check_receipt", "resume_group");
    if (stage === "failed") proposals.push("retry_failed");
    if (preview.length || receipts.length) controls.back = {section: 32};
    return {version: String(++version), display, status, drafts: controls, proposals};
  }
  function consume(key, name, values) {
    if (key !== String(version)) throw Error("stale snapshot");
    calls.push([name, values]);
  }
  const port = {
    area: "rounds",
    async read() {
      if (stage === "absent") throw Error("offline");
      if (stage === "slow") await new Promise(resolve => { window.release = resolve; });
      return snapshot();
    },
    async draft(key, name, values) {
      consume(key, name, values);
      if (stage === "stale" || stage === "refused") return snapshot(stage);
      if (stage === "blank") return {...snapshot("stale"), display: {}, drafts: {}, proposals: []};
      if (name === "navigate") paged = values.move.split("_")[0];
      section = values.section;
      fields = {...fields, ...values};
      if (name === "preview_group") preview = ["2 selected · Needs a look", "Harbour at dawn", "Signal tower"];
      if (name === "preview_rework") preview = ["Breakwater · Reuse ART-2"];
      if (name === "back") preview = receipts = [];
      return snapshot("saved");
    },
    async propose(...args) {
      if (args.length !== 2) throw Error("unexpected proposal data");
      const [key, name] = args;
      consume(key, name);
      if (stage === "cancelled") return snapshot("cancelled");
      if (stage === "lost") { stage = "pending"; receipts = ["Checking the original request"]; throw Error("lost"); }
      if (name === "prepare_group") { stage = "pending"; preview = []; receipts = ["2 unsent"]; }
      if (name === "resume_group") { stage = "failed"; receipts = ["Harbour at dawn · Recorded", "Signal tower · Failed"]; }
      if (name === "retry_failed") { stage = "retry"; receipts = []; preview = ["Signal tower · Failed"]; }
      return snapshot(stage === "pending" ? "pending" : "recorded");
    },
  };
  window.round = mountAdmin(document.querySelector("main"), port);
}
