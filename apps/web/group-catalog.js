import {clampText} from "./routes.js";
import {renderEpicsView} from "./epics-view.js";
import {ticketReads} from "./ticket-routes.js";

export function epicFilters(app) {
  const {main, state} = app;
  if (main.epicFilters?.project !== state.project) {
    clearTimeout(main.epicFilters?.timer);
    main.epicFilters = {project: state.project, text: "", archived: false};
  }
  return main.epicFilters;
}

export function epicSpec(app, title) {
  const {project, text, archived} = epicFilters(app);
  return {kind: "epics", title, build: c => ticketReads.epics(project, {text, archived}, c),
    decoder: "decodeEpics", scope: {project_id: project}};
}

export function epicCatalog(data, app) {
  const {state, main} = app;
  const filters = epicFilters(app);
  const refresh = () => {
    if (state.surface !== "project" || state.tab !== "epics" || state.project !== filters.project) return;
    void app.reread("filter");
  };
  const page = renderEpicsView({...filters, rows: data.rows}, {
    host: main.host, projectArchived: state.projects.find(p => p.id === state.project)?.archived,
    selectedKey: state.selected,
    onSelectEpic: (epic, trigger) => app.open({
      kind: "epic", project: epic.project_id, id: epic.id, title: epic.title, row: epic,
    }, trigger),
    onSearch: (value, {immediate} = {}) => {
      filters.text = clampText(value);
      main.rememberWindow();
      clearTimeout(filters.timer);
      if (immediate) refresh();
      else filters.timer = setTimeout(refresh, 300);
    },
    onToggleArchived: value => { clearTimeout(filters.timer); filters.archived = value; main.rememberWindow(); refresh(); },
  });
  return {nodes: [page], next: data.has_more ? data.next_cursor : null};
}
