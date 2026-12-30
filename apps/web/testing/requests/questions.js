/* What list.js asks the web app for (CL-992). The addresses come from the app. Here are only IDs, texts and choices to fill them with, and the choices come from
 * the app's own tables where it has some. When requests.test.js names a place that no question knows, add the question here, in the same commit. */

export const about = {
  queryIn: "routes.js",
  modules: ["routes.js", "ticket-routes.js", "media-routes.js", "needs-you-reads.js", "needs-you-place.js", "needs-you-files.js", "workspace-agents-reads.js",
    "workspace-overview-reads.js", "workspace-overview-model.js", "workspace-pages.js", "workspace-info.js", "workspace-activity.js", "ticket-filter.js", "ticket-panels.js", "integrations-model.js",
    "detail-view.js", "detail-segments.js", "group-pane.js", "host.js", "read.js", "events.js", "take-canvas.js"],
  builders: {"routes.js": ["paths", "mediaPaths"], "ticket-routes.js": ["ticketReads"], "media-routes.js": ["mediaReads"]},
  /** A call of a builder, and code that puts an address together. */
  builds: /\b(?:paths|ticketReads|mediaReads|mediaPaths)\.\w+\(/g,
  joins: /(?<!function )\b(?:query|projectPath)\(|\$\{(?:paths|ticketReads|mediaReads|mediaPaths)\./g,
  /** The desktop app puts this before its addresses, and the page only counts its length. */
  notAddresses: ['"/v1/owner/web".length'],
  /** These leave no `/`, `?` or `&` of a value in the address. The scripts below put other parts into one, so many times. */
  escapes: /^(?:encodeURIComponent|segment|projectSelector|query|ticketQuery|deltaQuery)\(/,
  openParts: {"routes.js": 4, "host.js": 4, "write-view.js": 1},
  /** The history can be asked for one kind of entry, and no page does it. */
  unusedNames: ["ticket-routes.js kind"],
  /** These send files, or are the host itself. `ways` asks each of them how it sends. */
  senders: ["host.js", "read.js", "events.js", "detail-view.js", "take-canvas.js", "checklist_web_core.js"],
  /** Builders that take any word from the page that calls them. A new call needs a look: ask for its word below, then count it here. */
  words: [
    {call: "paths.section", takes: "the name of a section", files: {"detail-pane.js": 2, "detail-work.js": 2, "ticket-panels.js": 1}},
    {call: "paths.overview", takes: "a group, a time and a number of rows", files: {"workspace-pages.js": 2}},
    {call: "paths.overviewSummary", takes: "a number of rows", files: {"workspace-pages.js": 2}},
    {call: "paths.activity", takes: "a number of rows", files: {"workspace-pages.js": 1}},
    {call: "ticketReads.triages", takes: "a state", files: {"past-triages.js": 1, "triage-detail.js": 1}},
    {call: "ticketReads.history", takes: "a kind", files: {"detail-notes.js": 1, "triage-detail.js": 2}},
    {call: "historyRouteFor", takes: "a kind", files: {"group-pane.js": 1}},
    {call: "triagePaths.notes", takes: "a kind", files: {}},
    {call: "triagePaths.events", takes: "a kind", files: {}},
    {call: "mediaReads.rounds", takes: "a state", files: {"round-menus.js": 1, "round-reads.js": 2}},
    {call: ".listRounds", takes: "a state", files: {"round-menus.js": 1, "round-reads.js": 1}},
    {call: "mediaReads.round", takes: "the name of a long list", files: {"round-reads.js": 2}},
    {call: ".readHeader", takes: "the name of a long list", files: {"round-details.js": 1, "round-reads.js": 2}},
    // A builder by a name from elsewhere. `info` asks for each part in the table of that script, and `groups` for each segment.
    {call: "paths[", takes: "the name of a builder", files: {"workspace-info.js": 1}},
    {call: "triagePaths[", takes: "the name of a builder", files: {"group-pane.js": 1}},
  ],
};

/* With everything that the path and query grammar lets through. */
const project = "project.dotted/v1 é", id = "it's (a) test ~!$é", cursor = "A".repeat(59), text = "two words; & more + ä*~'\"", since = "2026-12-28T21:50:32.739Z";
export const values = {project, id};
/** An address as a person reads it. */
export const plain = path => path.replace(/p1_[0-9a-f]+/g, "PROJECT").replace(/it(?:'|%27)s[^/?&]*/g, "ID").replace(/A{59}/g, "CURSOR");
const paged = build => [build(null), build(cursor)], denied = () => {}, request = {project, id}, bothProjects = [null, project];
const rows = (page, ...found) => found.flat(Infinity).map(path => ({page, path}));
/** The words that stand behind a name in the scripts that call a builder, such as `state: "past"`. */
const wordsNear = (read, call, word) => new Set(read(word).filter(({source}) => call.test(source)).map(({hit}) => hit[1]));

/** Runs one of the app's own lists and takes the addresses that it builds. */
async function asked(start, stopped) {
  const seen = [], stop = () => Promise.reject(stopped());
  const reader = {page: build => { seen.push(...paged(build)); return stop(); }, json: path => { seen.push(path); return stop(); }};
  const page = {state: {projects: [{id: project}]}, reader, run: async (_lane, read) => read(new AbortController().signal)};
  try { await start(page); } catch (error) { if (error?.name !== "AbortError") throw error; }
  return seen;
}

export const questions = {
  start: ({ticketReads}) => [
    ...rows("start", "/v1/web/session", "/v1/workspace/bootstrap", "/v1/projects", `/v1/projects?cursor=${cursor}`), {page: "start", path: "/v1/events", way: "events"},
    ...rows("archived projects", paged(c => ticketReads.projects({archived: true, cursor: c}))),
  ],

  async tickets({app, paths, ticketReads, read, stopped}) {
    const {defaultFilters} = app["routes.js"], empty = defaultFilters(), found = [];
    const full = {...empty, text, status: "done", tag_ids: ["t1", "t2"], tag_mode: "all", planned_assignee: "Robin ä", actual_assignee: "x", epic: '["p","e"]', triage: '["p","g"]',
      source_provider: "github", external_state: "open"};
    for (const given of [empty, full, {...full, archived: true}, {...empty, trash: true}]) {
      for (const options of [null, {facets: "none"}]) {
        for (const reads of [paths, ticketReads]) found.push(paged(c => reads.allTickets(given, c, options)), paged(c => reads.tickets(project, given, c, options)));
      }
      found.push(paths.ticketDelta(project, ["a", "b"], given), paths.allTicketDelta(["a", "b"], given));
    }
    const workers = c => asked(page => new app["ticket-filter.js"].WorkerCatalog().load(page, project, c), stopped);
    const states = wordsNear(read, /ticketReads\.triages\(/, /\bstate: "(\w+)"/g);
    return [
      ...rows("tickets", found), ...rows("tickets: default view", ticketReads.projectMore(project)),
      ...rows("tickets: filters", paths.taxonomy(project), paged(c => paths.epics(project, c)), paged(c => paths.triages(project, c)), await workers(null), await workers(cursor)),
      ...rows("tickets: Triages", paged(c => paths.triage(project, id, c)), [...states].flatMap(state => ["", text].map(search => paged(c => ticketReads.triages(project, {state, text: search}, c))))),
    ];
  },

  groups({app, ticketReads, inner}) {
    const epics = [false, true].map(archived => rows("Epics", ["", text].map(search => paged(c => ticketReads.epics(project, {text: search, archived}, c)))));
    const epic = [false, true].map(archived => paged(c => ticketReads.tickets(project, {epic: JSON.stringify([project, id]), archived}, c, {facets: "none"})));
    const {triageDetailSegments} = app["detail-segments.js"], {groupFor} = app["group-pane.js"];
    const pane = (kind, segment) => groupFor({view: {kind, project, id}, extras: {}, app: {}, segmentState: {activeFor: () => segment}}).paths();
    // Every word in a list of the module is tried. The builder refuses those that are not for it.
    const words = Object.values(app["ticket-routes.js"].$inner()).filter(one => one instanceof Set).flatMap(one => [...one]);
    const stays = [null, ...words].flatMap(state => { try { return paged(c => ticketReads.triageStays(project, id, {state}, c)); } catch { return []; } });
    return [
      ...epics.flat(), ...rows("Epic", epic, ticketReads.epics(project, {epicId: id}), pane("epic")),
      ...rows("Triage", triageDetailSegments.map(one => pane("triage", one.id)), paged(c => ticketReads.triages(project, {triageId: id}, c)), paged(c => ticketReads.triageBatches(project, id, c)),
        paged(c => ticketReads.history(project, {triageId: id}, c)), stays),
      ...rows("batch", paged(c => ticketReads.batchDetail(project, id, c)), pane("batch")),
    ];
  },

  ticket({app, paths, ticketReads, read}) {
    const {panelPaths} = app["ticket-panels.js"], own = new Set(["history", "attachments"]); // The pane has builders of their own for these two.
    const sections = new Set([...app["detail-view.js"].sections.map(one => one.id), ...read(/paths\.section\([^()]*?,\s*"([\w-]+)"/g).map(({hit}) => hit[1])]);
    return [
      ...rows("ticket", paths.ticket(project, id), [...sections].filter(one => !own.has(one)).map(one => paged(c => paths.section(project, id, one, c)))),
      ...app["detail-segments.js"].ticketDetailSegments.flatMap(one => rows(`ticket: ${one.label}`, panelPaths({project, id}, one.id))),
      ...rows("ticket", [ticketReads.ticketRequests, ticketReads.earlierFiles, ticketReads.ticketSources, ticketReads.attachmentsMore].map(build => paged(c => build(project, id, c)))),
      ...rows("ticket: notes", paged(c => paths.history(project, id, c)), paged(c => ticketReads.history(project, {taskId: id}, c)), ticketReads.note(project, id), paged(c => ticketReads.noteDeliveries(project, id, c))),
      ...rows("ticket: work", ticketReads.ticketHealth(project, id), paged(c => ticketReads.submissions(project, id, c)), ticketReads.submissionDetail(project, id, id)),
    ];
  },

  /** Overview asks through its own reader, so its groups, their page size and the time of the last visit are the app's. */
  async workspace({app, paths, inner}) {
    const {overviewRead, requestRead} = app["workspace-overview-reads.js"], {signal} = new AbortController(), found = [];
    const address = inner("workspace-pages.js", "function that gives Overview its addresses", one => /paths\.overviewSummary\(\w+\)/.test(Function.prototype.toString.call(one)) && one.length === 1);
    const activity = inner("workspace-activity.js", "function that gives Activity its address", one => one.length === 2 && one({project: null, text: ""}, null).startsWith("/v1/workspace/activity"));
    const overview = async read => { const seen = []; try { await read(async given => { seen.push(address(given)); return {}; }); } catch { /* No answer has rows here. */ } return seen; };
    for (const one of bothProjects) for (const c of [null, cursor]) {
      for (const group of [null, ...Object.keys(app["workspace-overview-model.js"].names)]) for (const search of group ? [""] : ["", text]) {
        const given = {project: one, allowed: new Map(), group, cursor: c, text: search, visit: {since}};
        found.push(...rows(group ? "Overview: one group" : "Overview", await overview(read => overviewRead(read, signal, given))));
      }
      for (const search of ["", text]) found.push(...rows("Activity", activity({project: one, text: search}, c), paths.activity({project_id: one, text: search, limit: 50, cursor: c})));
    }
    return [...found, ...rows("Overview: preview", await overview(read => requestRead(read, {project_id: project, id}, signal))),
      ...rows("Overview: start", paths.overview({surface: "overview"}), paths.overviewSummary({})), ...rows("Activity: start", paths.activity({})),
      ...rows("Info", paths.projectInfo(project), paths.project(project), paths.policy(project), paths.taxonomy(project))];
  },

  /** The parts of the project information are the ones in the table of its script, so a new part is asked for by itself. */
  async info({app, inner, stopped}) {
    const parts = inner("workspace-info.js", "table of the parts and their decoders", one => Object.values(one).every(name => name.startsWith("decode")) && Object.hasOwn(one, "policy"));
    const found = [], reader = {json: path => { found.push(path); return Promise.reject(stopped()); }}, {signal} = new AbortController();
    for (const name of Object.keys(parts)) for (const extended of [true, false]) {
      const before = found.length;
      try { await app["workspace-info.js"].readInfoPart(reader, project, name, signal, {extended}); } catch (error) { if (error?.name !== "AbortError") throw error; }
      if (found.length === before) throw new Error(`the part "${name}" asks for nothing`);
    }
    return rows("Info", found);
  },

  agents({app, paths}) {
    const {sources} = app["workspace-agents-reads.js"], found = [];
    for (const isOn of [false, true]) for (const hasWork of [true, false]) {
      for (const one of bothProjects) found.push(paged(sources.roster({project: one, isQuiet: isOn, hasWork}, [project]).build));
      found.push(paged(sources.sessions({project, machine: id, isEnded: isOn, hasWork}).build));
    }
    return rows("Agents", found, paged(sources.received(project, id).build), paths.message(project, id, id), paged(c => paths.received(project, id, c)), paged(c => paths.roster(c)), paged(c => paths.agents(project, id, c)));
  },

  async "Needs You"({app, paths, inner, stopped}) {
    const needs = app["needs-you-reads.js"], found = [];
    const statuses = inner("needs-you-place.js", "list of the states of a request", one => one instanceof Set && one.has("open"));
    const kinds = inner("needs-you-files.js", "table of the kinds of files", one => Object.hasOwn(one, "submitted"));
    for (const status of statuses) for (const one of ["", project]) for (const search of ["", text]) {
      const filter = {status, project: one, text: search};
      found.push(paged(c => paths.inbox(filter, c)), await asked(page => needs.requestList(page, () => filter, denied, denied).read(), stopped));
    }
    const lists = [page => needs.ticketList(page, denied, denied), page => needs.answerList(page, request, denied), page => needs.receiverList(page, request, id, denied),
      ...Object.keys(kinds).map(kind => page => needs.fileList(page, request, kind, denied))];
    for (const list of lists) found.push(await asked(page => list(page).read(), stopped));
    return rows("Needs You", found, new needs.RequestRead({}).path(request), paths.request(project, id));
  },

  "Media review"({paths, mediaReads, read}) {
    const view = {text: "x".repeat(3000), has_note: true}, match = ["character", "x".repeat(1500)], states = wordsNear(read, /\b(?:mediaReads\.rounds|listRounds)\(/, /\bstate: "(\w+)"/g);
    return rows("Media review", paged(c => paths.mediaReviews(project, c)), paged(c => mediaReads.types(project, c)), mediaReads.round(project, id), mediaReads.item(project, id, id),
      [...states].flatMap(state => [null, id].map(type => paged(c => mediaReads.rounds(project, {type, state}, c)))),
      ["directions", "tickets"].map(name => mediaReads.round(project, id, {name, cursor})),
      [null, view].map(given => [paged(c => mediaReads.items(project, id, given, c)), [null, id].map(item => mediaReads.counts(project, id, given, item))]),
      [[], match].map(given => paged(c => mediaReads.examples(project, id, id, given, c))));
  },

  integrations({app, paths}) {
    const {integrationsPath} = app["integrations-model.js"];
    return rows("Integrations", paged(c => integrationsPath(c)), integrationsPath(null, 1), paged(c => paths.integrations(c, 25)));
  },

  /** Files have a rule of their own in the edge. The browser asks for them as a picture and as a download, and two scripts read them. */
  files({app, mediaPaths}) {
    const object = {selector: app["routes.js"].projectSelector(project), version: "12", sha256: "a".repeat(64)};
    const file = {...object, ticket: id, attachment: id, representation: "original"}, original = {...object, round: id, item: id, target: id, reference: id};
    const shown = [mediaPaths.attachment(file), mediaPaths.original(original), mediaPaths.attachment({...file, representation: "preview"}), mediaPaths.icon({...object, object: id})];
    return [
      ...shown.map(path => ({page: "files", path, way: "picture"})),
      ...[mediaPaths.attachment(file, true), mediaPaths.original(original, true)].map(path => ({page: "files", path, way: "download"})),
      {page: "files: read by the ticket", path: shown[0], way: "file"}, {page: "files: read by a take", path: shown[1], way: "clip"},
    ];
  },

  writes: ({app}) => [
    ...[...app["host.js"].writeMethods, "task_create"].map(method => ({page: "owner commands", path: `/v1/commands/${method}`, way: "write"})),
    {page: "owner queries", path: "/v1/queries/integration_providers", way: "read"},
    {page: "owner queries", path: "/v1/queries/integration_providers?project_id=p1_61", way: "read"},
    {page: "owner queries", path: "/v1/owner/workspace?surface=admission", way: "read"},
    {page: "owner queries", path: "/v1/orchestrator", way: "read"},
    {page: "owner queries", path: "/v1/service", way: "read"},
    {page: "owner queries", path: "/v1/commands/11111111-2222-4333-8444-555555555555", way: "read"},
    {page: "owner queries", path: "/v1/commands/11111111-2222-4333-8444-555555555555?project_id=p1_61", way: "read"},
    {page: "owner queries", path: "/v1/operations/11111111-2222-4333-8444-555555555555", way: "read"},
    {page: "owner queries", path: "/v1/operations/11111111-2222-4333-8444-555555555555?project_id=p1_61", way: "read"},
    {page: "owner queries", path: "/v1/operations/11111111-2222-4333-8444-555555555555/wait?wait_seconds=10", way: "read"},
    {page: "owner queries", path: "/v1/operations/11111111-2222-4333-8444-555555555555/wait?project_id=p1_61&wait_seconds=10", way: "read"},
  ],
};

/** What the app asks for among its own files after it was loaded. The browser asks for all others itself. */
export const ownFiles = async ({app, howSent}) => [{page: "whether the page is older than the web release", path: "/checklist_web_core_bg.wasm", ...await howSent(() => app["read.js"].askRelease())}];

/** How the app sends each kind: one real call, up to the browser. The edge judges the method, the mode and the headers too. */
export async function ways({app, howSent}) {
  const {signal} = new AbortController(), item = {path: "/x", src: "/x", size: "1", sha256: "a".repeat(64)};
  const note = {method: "message_send", projectId: project, args: {}, commandId: "c", csrf: `${"C".repeat(42)}A`, signal};
  return {
    picture: {method: "GET", mode: "no-cors", dest: "image", headers: {}}, download: {method: "GET", mode: "navigate", dest: "document", headers: {}},
    read: await howSent(() => app["read.js"].readPage("/x", signal)), events: await howSent(() => app["events.js"].readEvents("A", signal, () => {})),
    file: await howSent(() => app["detail-view.js"].verifyFileBytes(item, {signal})), clip: await howSent(() => new app["take-canvas.js"].ClipBytes().get(item, signal)),
    write: await howSent(() => app["host.js"].host().write(note)),
  };
}
