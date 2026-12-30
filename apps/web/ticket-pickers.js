import {button, el, note} from "./dom.js";
import {paths} from "./routes.js";
import {ticketReads} from "./ticket-routes.js";
import {isCurrent} from "./workspace-agents-roster.js";

function candidates(page) {
  const {units} = page.tickets_page ?? page;
  return units.flatMap(unit => unit.ticket ? [unit.ticket] : unit.tickets ?? []);
}

export function linkPicker(row) {
  return (form, dialog, work) => {
    const {target_task_id: target, relation, required} = form.elements;
    const search = el("input", {attrs: {type: "search", "aria-label": "Find a ticket", placeholder: "Search ticket key, title, brief or notes"}});
    const list = el("div", {className: "owner-picker"});
    const status = el("span", {attrs: {role: "status"}});
    const more = button("Load more tickets", () => void load(cursor));
    target.closest("label").before(search, status, list, more);
    let cursor, timer, turn = 0;
    async function load(after) {
      const request = ++turn;
      more.hidden = true;
      status.textContent = "Searching…";
      try {
        const path = ticketReads.tickets(row.project_id, {text: search.value.trim()}, after);
        const page = await work.page(path);
        if (request !== turn) return;
        for (const ticket of candidates(page)) {
          if (ticket.project_id !== row.project_id || ticket.id === row.id) continue;
          list.append(button(ticket.key + " · " + ticket.title, () => {
            target.value = ticket.id;
            status.textContent = "Selected " + ticket.key;
            relation.focus();
          }, {className: "owner-option"}));
        }
        cursor = (page.tickets_page ?? page).next_cursor;
        more.hidden = !cursor;
        status.textContent = list.childElementCount ? "" : "No other tickets found.";
      } catch { if (request === turn) status.textContent = "Search unavailable. Enter a ticket key or ID."; }
    }
    search.oninput = () => {
      turn++;
      clearTimeout(timer);
      list.replaceChildren();
      more.hidden = true;
      target.value = "";
      timer = setTimeout(() => void load(), 200);
    };
    dialog.addEventListener("close", () => clearTimeout(timer), {once: true});
    relation.onchange = () => {
      required.closest("label").hidden = relation.value !== "depends_on";
      if (relation.value !== "depends_on") required.checked = false;
    };
    void load();
  };
}

function providers({policy, revision}) {
  // policy_get with a task ID already applies the stored ticket kind. The
  // displayed summary may omit that kind or predate a policy change.
  const effective = policy?.roles?.implementer?.providers;
  if (!Number.isSafeInteger(revision) || revision < 1 || !Array.isArray(effective)) {
    throw new Error("Could not verify the effective ticket policy.");
  }
  return effective;
}

export function workerPicker(row, known) {
  return (form, _dialog, work) => {
    const {session_id: session, planned_assignee: type, assignment_reason: reason} = form.elements;
    const picker = el("select", {attrs: {"aria-label": "Eligible worker"}}, new Option("Choose a worker", ""));
    const more = button("Load more workers", () => void load());
    const status = note("", "hint");
    const controls = el("div", {}, picker, more, status);
    session.closest("label").hidden = true;
    session.closest("label").after(controls);
    let cursor;
    function update() {
      const agent = type.value === "agent";
      controls.hidden = !agent;
      reason.required = agent;
      picker.value = session.value;
      picker.required = agent;
      if (!agent) picker.value = "";
      if (agent && session.value && !known.has(session.value)) status.textContent = "Check the saved worker or choose another.";
    }
    type.onchange = update;
    form.addEventListener("checklist:restored", update);
    picker.onchange = () => { session.value = picker.value; status.textContent = ""; };
    const policy = work.part("policy").readFresh("policy_get", {project_id: row.project_id, task_id: row.id});
    async function load() {
      more.disabled = true;
      try {
        const [data, rules] = await Promise.all([work.page(paths.agents(row.project_id, null, cursor)), policy]);
        const allowed = providers(rules);
        for (const agent of data.rows) {
          if (agent.project_id !== row.project_id || agent.role !== "worker" || !isCurrent(agent)) continue;
          if (!allowed?.includes(agent.provider) || known.has(agent.id)) continue;
          known.set(agent.id, agent.provider);
          picker.add(new Option(agent.label + " · " + agent.provider, agent.id));
        }
        cursor = data.next_cursor;
        more.hidden = !cursor;
        status.textContent = known.size ? "" : "No eligible workers on this page.";
        update();
      } catch { status.textContent = "Could not verify eligible workers. Reopen the ticket to retry."; }
      finally { more.disabled = false; }
    }
    update();
    void load();
  };
}
