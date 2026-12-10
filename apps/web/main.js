const projects = document.querySelector("#projects");
const tickets = document.querySelector("#tickets");
const status = document.querySelector("#status");
const next = document.querySelector("#next");
const previous = document.querySelector("#previous");
const heading = document.querySelector("#tickets-heading");
const refresh = document.querySelector("#refresh");
const deadlineMilliseconds = 15000;
let selected = null;
let nextCursor = null;
let previousCursor = null;
let currentRequest = null;
let decodeProjects;
let decodeTickets;
let AccessRequired;
let readPage;

function setCursors(page) {
  nextCursor = page?.has_more ? page.next_cursor : null;
  previousCursor = page?.previous_cursor ?? null;
  next.hidden = nextCursor === null;
  previous.hidden = previousCursor === null;
}

function clearRows() {
  projects.replaceChildren();
  tickets.replaceChildren();
  setCursors(null);
}

function start(operation) {
  currentRequest?.abort();
  const request = new AbortController();
  currentRequest = request;
  const timer = setTimeout(() => request.abort(), deadlineMilliseconds);
  next.disabled = true;
  previous.disabled = true;
  void operation(request.signal).catch(error => {
    if (currentRequest !== request) return;
    selected = null;
    clearRows();
    status.textContent = error instanceof AccessRequired
      ? "Checklist access is required."
      : "Checklist could not load this page. Try Refresh.";
  }).finally(() => {
    clearTimeout(timer);
    if (currentRequest === request) {
      next.disabled = false;
      previous.disabled = false;
    }
  });
}

function highlightProject() {
  for (const button of projects.querySelectorAll("button")) {
    if (button.dataset.project === selected) button.setAttribute("aria-current", "true");
    else button.removeAttribute("aria-current");
  }
}

function renderProjects(items) {
  projects.replaceChildren(...items.map(project => {
    const item = document.createElement("li");
    const button = document.createElement("button");
    button.type = "button";
    button.dataset.project = project.id;
    button.textContent = project.name;
    button.addEventListener("click", () => start(signal => selectProject(project.id, signal)));
    item.append(button);
    return item;
  }));
}

function renderTicket(ticket) {
  const item = document.createElement("li");
  const key = document.createElement("span");
  const title = document.createElement("span");
  const state = document.createElement("span");
  key.textContent = ticket.key;
  title.textContent = ticket.title;
  state.textContent = ticket.status_name ?? "";
  item.append(key, title, state);
  return item;
}

async function readTickets(project, cursor, signal) {
  const query = new URLSearchParams({limit: "50"});
  if (cursor) query.set("cursor", cursor);
  const path = `/v1/projects/${encodeURIComponent(project)}/tickets?${query}`;
  const page = JSON.parse(decodeTickets(await readPage(path, signal), project));
  if (signal.aborted || selected !== project) return;
  tickets.replaceChildren(...page.tasks.map(renderTicket));
  setCursors(page);
  status.textContent = page.tasks.length ? `${page.tasks.length} tickets` : "No tickets in this project.";
  if (cursor) heading.focus();
}

async function selectProject(project, signal) {
  selected = project;
  setCursors(null);
  highlightProject();
  tickets.replaceChildren();
  status.textContent = "Loading tickets…";
  await readTickets(project, null, signal);
}

async function reload(signal) {
  clearRows();
  status.textContent = "Loading projects…";
  const data = JSON.parse(decodeProjects(await readPage("/v1/projects", signal)));
  if (signal.aborted) return;
  renderProjects(data.projects);
  const project = data.projects.find(project => project.id === selected) ?? data.projects[0];
  if (project) await selectProject(project.id, signal);
  else {
    selected = null;
    status.textContent = "No projects are available.";
  }
}

async function loadModules(signal) {
  const [binding, transport] = await Promise.all([
    import("./checklist_web_core.js"),
    import("./read.js"),
  ]);
  signal.throwIfAborted();
  const url = new URL("./checklist_web_core_bg.wasm", import.meta.url);
  const response = await fetch(url, {signal, redirect: "error"});
  if (!response.ok) throw new Error("WebAssembly download failed");
  await binding.default({module_or_path: response});
  return {binding, transport};
}

async function startApp() {
  const request = new AbortController();
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => {
      request.abort();
      reject(request.signal.reason);
    }, deadlineMilliseconds);
  });
  try {
    return await Promise.race([loadModules(request.signal), timeout]);
  } finally {
    clearTimeout(timer);
    request.abort();
  }
}

try {
  status.textContent = "Loading Checklist…";
  const {binding, transport} = await startApp();
  ({decodeProjects, decodeTickets} = binding);
  ({AccessRequired, readPage} = transport);
  refresh.disabled = false;
  refresh.addEventListener("click", () => start(reload));
  next.addEventListener("click", () => {
    if (selected && nextCursor) start(signal => readTickets(selected, nextCursor, signal));
  });
  previous.addEventListener("click", () => {
    if (selected && previousCursor) start(signal => readTickets(selected, previousCursor, signal));
  });
  start(reload);
} catch {
  status.textContent = "Checklist could not start. Reload the page to try again.";
}
