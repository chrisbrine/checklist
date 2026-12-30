/* What the Needs You page reads: the requests, Your tickets, one request, and the three lists that can be long. `more=1` says that the page knows every field.
 * A server or an edge that refuses it is asked without it until the page is loaded again, and there the three long lists do not exist. */
import {Lane} from "./loader.js";
import {ReadRefused} from "./read.js";
import {base64url, paths, query, requestKey} from "./routes.js";
import {cleaned} from "./needs-you-text.js";
import {textEncoder} from "./web-helpers.js";
import {PagedList, answered, isGone} from "./workspace-agents-reads.js";

const limit = "50";
/** The tickets of the owner, byte for byte as the Mac app asks for them. The desktop host accepts only this filter. */
export const ownTickets = base64url(textEncoder.encode(
  '{"view":{"group_by":"status","order_by":"manual","planned_assignee":"human","status_filter":"all","surface":"tickets","tag_filter":"all"}}'));

export {requestKey};

/** A list whose replies get one shape first: rows that can be told apart by `project_id` and `id`, and whether more of them follow. */
class ShapedList extends PagedList {
  constructor(app, source, shape, rules) {
    const page = async (...asked) => {
      const result = await app.reader.page(...asked);
      asked.at(-1).throwIfAborted(); // An answer for the projects of before has no number to tell either.
      return {...result, data: cleaned(shape(result.data))};
    };
    super({run: (lane, read) => app.run(lane, read), reader: {page}}, source, rules);
  }
}

/** A row of a project that the reader lost stays out, also when an answer brings it late. */
const granted = (app, onDenied) => ({keeps: row => app.state.projects.some(project => project.id === row.project_id), onDenied});

/** Search counts matches. For the badges ask for one unfiltered row in the same project scope. */
export const totalsPath = filter => paths.inbox({project: filter.project, status: "open"}, null, "1");

/** The rows and their totals share a cancellation signal, including across changes of project or grants. */
export function requestList(app, filterOf, onCounts, onDenied) {
  const source = () => {
    const filter = filterOf(), allowed = app.state.projects.map(project => project.id);
    return {build: cursor => paths.inbox(filter, cursor), decoder: "decodeNeedsYou", scope: filter.project ? {project_id: filter.project} : {allowed_projects: allowed}};
  };
  const page = async (build, cursor, decoder, scope, signal) => {
    const filter = filterOf(), rows = app.reader.page(build, cursor, decoder, scope, signal);
    const totals = () => app.reader.json(totalsPath(filter), decoder, scope, signal);
    const [result, first] = await Promise.all([rows, filter.text && !cursor ? totals() : null]);
    // A stale cursor restarts at page one, possibly with a different number of open requests.
    const counts = filter.text && result.reset ? await totals() : first;
    signal.throwIfAborted();
    if (!filter.text || counts) onCounts((counts ?? result).data);
    return {...result, data: cleaned(result.data)};
  };
  return new PagedList({run: (lane, read) => app.run(lane, read), reader: {page}}, source, granted(app, onDenied));
}

/** The open tickets that are assigned to the owner. `onCount` hears how many there are. */
export function ticketList(app, onCount, onDenied) {
  const source = () => ({
    build: cursor => `/v1/tickets${query({limit, cursor, filter: ownTickets, facets: "none"})}`, decoder: "decodeAllTickets", scope: {allowed_projects: app.state.projects.map(project => project.id)},
  });
  return new ShapedList(app, source, ({tickets_page: page}) => {
    onCount(page.counts.matched);
    return {rows: page.units.flatMap(unit => unit.ticket ?? []), has_more: page.has_more, next_cursor: page.next_cursor};
  }, granted(app, onDenied));
}

const partPath = ({project, id}, part, values) => `${paths.request(project, id)}/${part}${query(values)}`;
function formOf(forms, answer) {
  if (answer.form !== "kept") return null;
  const matching = forms.filter(form => form.revision === answer.form_revision);
  return matching.length === 1 ? matching[0].fields : null;
}

/** Each answer with the questions that it answered. Answers of one form share them, and an answer never gets those of another form. */
export const withForms = (answers, forms) => answers.map(answer => ({...answer, fields: formOf(forms ?? [], answer)}));

/** Every answer of a request, to the first one. */
export function answerList(app, request, onDenied) {
  const source = () => ({build: cursor => partPath(request, "answers", {limit, cursor}), decoder: "decodeRequestAnswers", scope: {project_id: request.project, parent_id: request.id}});
  return new ShapedList(app, source, data => ({...data, rows: withForms(data.rows, data.forms)}), {isOver: isGone, onDenied});
}

/** The files of one kind: `submitted`, `earlier_request` or `earlier_review`. The place of a row in the reply is its number for the desktop app. */
export function fileList(app, request, kind, onDenied) {
  const source = () => ({build: cursor => partPath(request, "files", {kind, limit, cursor}), decoder: "decodeRequestFiles", scope: {project_id: request.project, parent_id: request.id, kind}});
  const named = file => ({...file, id: JSON.stringify([file.attachment_id, file.version, file.form_revision, file.recorded_at])});
  return new ShapedList(app, source, data => ({...data, rows: data.rows.map(named)}), {isOver: isGone, onDenied});
}

/** Every receiver of one answer. */
export function receiverList(app, request, answer, onDenied) {
  const source = () => ({build: cursor => partPath(request, "recipients", {answer, limit, cursor}), decoder: "decodeRequestRecipients", scope: {project_id: request.project, parent_id: request.id, answer_id: answer}});
  return new ShapedList(app, source, data => ({...data, rows: data.rows.map(row => ({...row, id: row.place}))}), {isOver: isGone, onDenied});
}

const isUnknown = error => error instanceof ReadRefused && (error.status === 400 || error.status === 404);

/** The read of one request at a time. */
export class RequestRead {
  /** The server or the edge does not know `more=1`. */
  isOld = false;
  #lane = new Lane();

  constructor(app) { this.app = app; }

  path({project, id}) { return `${paths.request(project, id)}${this.isOld ? "" : "?more=1"}`; }

  read(request) { return this.app.run(this.#lane, signal => this.#ask(request, signal)); }

  async #ask(request, signal) {
    const scope = {project_id: request.project, parent_id: request.id}, get = async path => cleaned((await answered(signal, () => this.app.reader.json(path, "decodeRequestDetail", scope, signal))).data.item);
    try {
      return await get(this.path(request));
    } catch (error) {
      if (this.isOld || !isUnknown(error)) throw error;
      const item = await get(paths.request(request.project, request.id)); // A request that is gone is refused here too, and says nothing about the server.
      this.isOld = true;
      return item;
    }
  }

  abort() { this.#lane.abort(); }
}
