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
let pageCursor = null;
let currentRequest = null;
const stream = {applied: null, pending: null, generation: 0, controller: null, retry: null, retryDelay: 1000};
let decodeProjects;
let decodeTickets;
let AccessRequired;
let CursorReset;
let TemporaryReadFailure;
let readPage;
let readEvents;

function setCursors(page) {
  nextCursor = page?.has_more ? page.next_cursor : null;
  previousCursor = page?.previous_cursor ?? null;
  next.hidden = nextCursor === null;
  previous.hidden = previousCursor === null;
}

function clearRows() {
  projects.replaceChildren();
  tickets.replaceChildren();
  pageCursor = null;
  setCursors(null);
}

function showError(error) {
  selected = null;
  clearRows();
  status.textContent = error instanceof AccessRequired
    ? "Checklist access is required."
    : "Checklist could not load this page. Try Refresh.";
}

function start(operation, frontier = null) {
  currentRequest?.abort();
  const request = new AbortController();
  currentRequest = request;
  const timer = setTimeout(() => request.abort(), deadlineMilliseconds);
  next.disabled = true;
  previous.disabled = true;
  let reconciled = false;
  void operation(request.signal).then(() => {
    if (!request.signal.aborted && frontier?.generation === stream.generation) {
      reconciled = true;
      stream.applied = frontier.cursor;
      stream.retryDelay = 1000;
      if (stream.pending === frontier) stream.pending = null;
    }
  }).catch(error => {
    if (currentRequest !== request) return;
    if (error instanceof AccessRequired) {
      stopLive();
    } else if (frontier && (error instanceof TemporaryReadFailure || request.signal.aborted)) {
      status.textContent = "Checklist could not refresh. Retrying…";
      return;
    }
    showError(error);
  }).finally(() => {
    clearTimeout(timer);
    if (currentRequest === request) {
      currentRequest = null;
      next.disabled = false;
      previous.disabled = false;
      if (frontier && !reconciled && stream.pending) retryLive();
      else reconcileLive();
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
  const current = [...projects.querySelectorAll("button")];
  if (items.length === current.length && items.every((item, index) =>
    current[index].dataset.project === item.id && current[index].textContent === item.name)) return;
  const focused = document.activeElement?.dataset.project;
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
  if (focused) [...projects.querySelectorAll("button")].find(button => button.dataset.project === focused)?.focus();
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

async function readTickets(project, cursor, signal, moveFocus = false) {
  const query = new URLSearchParams({limit: "50"});
  if (cursor) query.set("cursor", cursor);
  const path = `/v1/projects/${encodeURIComponent(project)}/tickets?${query}`;
  let body;
  try {
    body = await readPage(path, signal);
  } catch (error) {
    if (cursor && error instanceof CursorReset) return readTickets(project, null, signal, moveFocus);
    throw error;
  }
  const page = JSON.parse(decodeTickets(body, project));
  if (signal.aborted || selected !== project) return;
  tickets.replaceChildren(...page.tasks.map(renderTicket));
  pageCursor = cursor;
  setCursors(page);
  status.textContent = page.tasks.length ? `${page.tasks.length} tickets` : "No tickets in this project.";
  if (moveFocus) heading.focus();
}

async function selectProject(project, signal) {
  selected = project;
  pageCursor = null;
  setCursors(null);
  highlightProject();
  tickets.replaceChildren();
  status.textContent = "Loading tickets…";
  await readTickets(project, null, signal);
}

async function reload(signal, live = false) {
  if (!live) {
    clearRows();
    status.textContent = "Loading projects…";
  }
  const data = JSON.parse(decodeProjects(await readPage("/v1/projects", signal)));
  if (signal.aborted) return;
  renderProjects(data.projects);
  const project = data.projects.find(project => project.id === selected) ?? data.projects[0];
  if (project && live && project.id === selected) {
    highlightProject();
    await readTickets(project.id, pageCursor, signal);
  } else if (project) await selectProject(project.id, signal);
  else {
    selected = null;
    tickets.replaceChildren();
    pageCursor = null;
    setCursors(null);
    status.textContent = "No projects are available.";
  }
}

function reconcileLive() {
  if (currentRequest || stream.retry !== null || !stream.pending) return;
  start(signal => reload(signal, true), stream.pending);
}

function retryLive() {
  stream.retry = setTimeout(() => {
    stream.retry = null;
    reconcileLive();
  }, stream.retryDelay);
  stream.retryDelay = Math.min(stream.retryDelay * 2, 10000);
}

function resetFrontier() {
  clearTimeout(stream.retry);
  stream.retry = null;
  stream.retryDelay = 1000;
  stream.applied = null;
  stream.pending = null;
  stream.generation += 1;
}

function receiveFrame(frame) {
  if (frame.type === "reset") {
    currentRequest?.abort();
    currentRequest = null;
    clearRows();
    status.textContent = "Reconnecting to Checklist…";
    resetFrontier();
    return false;
  }
  stream.pending = {cursor: frame.cursor, generation: stream.generation};
  reconcileLive();
  return true;
}

function stopLive() {
  stream.controller?.abort();
  stream.controller = null;
  resetFrontier();
}

async function followEvents(signal) {
  let delay = 1000;
  while (!signal.aborted) {
    try {
      await readEvents(stream.applied, signal, frame => {
        delay = 1000;
        return receiveFrame(frame);
      });
    } catch (error) {
      if (signal.aborted) return;
      if (error instanceof AccessRequired) {
        currentRequest?.abort();
        currentRequest = null;
        stopLive();
        showError(error);
        return;
      }
    }
    if (signal.aborted) return;
    await new Promise(resolve => setTimeout(resolve, delay));
    delay = Math.min(delay * 2, 10000);
  }
}

function startLive() {
  if (stream.controller) return;
  stream.controller = new AbortController();
  void followEvents(stream.controller.signal);
}

async function loadModules(signal) {
  const [binding, transport, events] = await Promise.all([
    import("./checklist_web_core.js"), import("./read.js"), import("./events.js"),
  ]);
  signal.throwIfAborted();
  const url = new URL("./checklist_web_core_bg.wasm", import.meta.url);
  const response = await fetch(url, {signal, redirect: "error"});
  if (!response.ok) throw new Error("WebAssembly download failed");
  await binding.default({module_or_path: response});
  return {binding, transport, events};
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
  const {binding, transport, events} = await startApp();
  ({decodeProjects, decodeTickets} = binding);
  ({AccessRequired, CursorReset, TemporaryReadFailure, readPage} = transport);
  ({readEvents} = events);
  refresh.disabled = false;
  refresh.addEventListener("click", () => {
    start(reload);
    startLive();
  });
  next.addEventListener("click", () => {
    if (selected && nextCursor) start(signal => readTickets(selected, nextCursor, signal, true));
  });
  previous.addEventListener("click", () => {
    if (selected && previousCursor) start(signal => readTickets(selected, previousCursor, signal, true));
  });
  window.addEventListener("pagehide", stopLive);
  window.addEventListener("pageshow", event => { if (event.persisted) startLive(); });
  start(reload);
  startLive();
} catch {
  status.textContent = "Checklist could not start. Reload the page to try again.";
}
