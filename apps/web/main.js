import {AccessRequired, BrowserSession, CursorReset, TemporaryReadFailure, chooseProject, loadWebCore, readPage} from "./read.js";
import {readEvents} from "./events.js";

const projects = document.querySelector("#projects");
const tickets = document.querySelector("#tickets");
const status = document.querySelector("#status");
const next = document.querySelector("#next");
const previous = document.querySelector("#previous");
const heading = document.querySelector("#tickets-heading");
const refresh = document.querySelector("#refresh");
const deadlineMilliseconds = 15000;
let selected = null;
const projectInfo = new Map();
let nextCursor = null;
let previousCursor = null;
let pageCursor = null;
let currentRequest = null;
const stream = {applied: null, pending: null, generation: 0, controller: null, retry: null, retryDelay: 1000};
let decodeBootstrap;
let decodeProjects;
let decodeTickets;
const session = new BrowserSession(clearAccess);

function setCursors(page) {
  nextCursor = page?.has_more ? page.next_cursor : null;
  previousCursor = page?.previous_cursor ?? null;
  next.hidden = nextCursor === null;
  previous.hidden = previousCursor === null;
}

function clearRows() {
  projects.replaceChildren();
  tickets.replaceChildren();
  projectInfo.clear();
  pageCursor = null;
  setCursors(null);
}

function clearAccess() {
  currentRequest?.abort();
  stopLive();
  selected = null;
  clearRows();
  status.textContent = "Checklist access is required. Use Refresh after signing in.";
}

function start(operation, frontier = null) {
  currentRequest?.abort();
  const request = new AbortController();
  currentRequest = request;
  const timer = setTimeout(() => request.abort(), deadlineMilliseconds);
  next.disabled = true;
  previous.disabled = true;
  let reconciled = false;
  void session.protect(request.signal, () => operation(request.signal)).then(() => {
    if (!request.signal.aborted && frontier?.generation === stream.generation) {
      reconciled = true;
      stream.applied = frontier.cursor;
      stream.retryDelay = 1000;
      if (stream.pending === frontier) stream.pending = null;
    }
  }).catch(error => {
    if (currentRequest !== request) return;
    if (error instanceof AccessRequired) return;
    if (frontier) {
      status.textContent = "Checklist could not refresh. Retrying…";
    } else {
      status.textContent = error instanceof TemporaryReadFailure
        ? "Checklist is temporarily unavailable. Try Refresh."
        : "Checklist could not load this page. Try Refresh.";
    }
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
  projectInfo.clear();
  for (const project of items) {
    projectInfo.set(project.id, {
      selector: project.selector,
      ticketsReadable: Boolean(project.tickets_readable),
    });
  }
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
  const info = projectInfo.get(project);
  if (!info?.selector) return;
  const query = new URLSearchParams({limit: "50"});
  if (cursor) query.set("cursor", cursor);
  const path = `/v1/projects/${info.selector}/tickets?${query}`;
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
  if (!projectInfo.get(project)?.ticketsReadable) {
    status.textContent = "Ticket reading is not granted for this project.";
    return;
  }
  status.textContent = "Loading tickets…";
  await readTickets(project, null, signal);
}

async function showProjects(data, signal) {
  signal.throwIfAborted();
  renderProjects(data.projects);
  const project = chooseProject(data.projects, selected);
  if (project && project.id === selected) {
    highlightProject();
    if (project.tickets_readable) {
      await readTickets(project.id, pageCursor, signal);
    } else {
      tickets.replaceChildren();
      pageCursor = null;
      setCursors(null);
      status.textContent = "Ticket reading is not granted for this project.";
    }
  } else if (project) await selectProject(project.id, signal);
  else {
    selected = null;
    tickets.replaceChildren();
    pageCursor = null;
    setCursors(null);
    status.textContent = "No projects are available.";
  }
}

async function reload(signal) {
  const data = JSON.parse(decodeProjects(await readPage("/v1/projects", signal)));
  await showProjects(data, signal);
}

function bootstrap() {
  stopLive();
  selected = null;
  clearRows();
  status.textContent = "Loading projects…";
  start(async signal => {
    const snapshot = await session.bootstrap(signal, decodeBootstrap);
    signal.throwIfAborted();
    renderProjects(snapshot.projects);
    const initial = chooseProject(snapshot.projects);
    if (initial) {
      await selectProject(initial.id, signal);
    } else {
      status.textContent = "No projects are available.";
    }
    signal.throwIfAborted();
    if (snapshot.events_covered && snapshot.event_cursor !== null) {
      stream.applied = snapshot.event_cursor;
      startLive();
    } else {
      stream.applied = null;
    }
  });
}

function reconcileLive() {
  if (currentRequest || stream.retry !== null || !stream.pending) return;
  start(reload, stream.pending);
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
    bootstrap();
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
      await session.protect(signal, () => readEvents(stream.applied, signal, frame => {
        delay = 1000;
        return receiveFrame(frame);
      }));
    } catch (error) {
      if (signal.aborted || error instanceof AccessRequired) return;
      if (error instanceof TemporaryReadFailure && !currentRequest) {
        status.textContent = "Live updates are temporarily unavailable. Retrying…";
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

try {
  status.textContent = "Loading Checklist…";
  ({decodeBootstrap, decodeProjects, decodeTickets} = await loadWebCore(deadlineMilliseconds));
  refresh.disabled = false;
  refresh.addEventListener("click", bootstrap);
  next.addEventListener("click", () => {
    if (selected && nextCursor) start(signal => readTickets(selected, nextCursor, signal, true));
  });
  previous.addEventListener("click", () => {
    if (selected && previousCursor) start(signal => readTickets(selected, previousCursor, signal, true));
  });
  window.addEventListener("pagehide", () => {
    currentRequest?.abort();
    session.clear();
    stopLive();
    selected = null;
    clearRows();
  });
  window.addEventListener("pageshow", event => { if (event.persisted) bootstrap(); });
  bootstrap();
} catch {
  status.textContent = "Checklist could not start. Reload the page to try again.";
}
