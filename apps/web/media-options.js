/* How the owner wants to see a round: the filter, the order, groups and columns of its list, and a few settings of the page. */

export const maxColumns = 8;
/** `disposition` is one state or "" for all. `sort` is order, title or a field ID after "field:", with "-" in front for the other way round. */
export const defaultOptions = Object.freeze({disposition: "", sort: "", group: "", subgroup: "", suggestions: "", columns: Object.freeze([]), hasNote: false});
export const suggestionFilters = [["", "All"], ["has", "Has suggestions"], ["none", "No suggestions"], ["no_changes_requested", "No changes requested"]];

const filterNames = ["disposition", "suggestions", "hasNote"];
export const hasFilter = options => filterNames.some(name => Boolean(options[name]));

export const filtersOf = options => Object.fromEntries(filterNames.map(name => [name, options[name]]));

/** The same order, groups and columns with the filters of `other`. */
export const filteredLike = (options, other) => ({...options, ...filtersOf(other)});

const sortField = sort => /^-?field:(.+)$/s.exec(sort)?.[1] ?? null;
const text = value => (typeof value === "string" ? value : "");

/** Saved options without the fields that the review type no longer has. */
export function validated(saved, fields, states) {
  const known = new Set(fields.map(field => field.id)), field = value => (known.has(value) ? value : "");
  const sort = text(saved?.sort), columns = Array.isArray(saved?.columns) ? saved.columns : [];
  return {
    disposition: states.includes(saved?.disposition) ? saved.disposition : "",
    sort: /^-?(order|title)$/.test(sort) || known.has(sortField(sort)) ? sort : "",
    group: field(saved?.group), subgroup: field(saved?.subgroup),
    suggestions: suggestionFilters.some(([value]) => value === saved?.suggestions) ? saved.suggestions : "",
    columns: [...new Set(columns)].filter(id => known.has(id)).slice(0, maxColumns), hasNote: saved?.hasNote === true,
  };
}

function sorting(sort) {
  const order = sort.startsWith("-") ? "descending" : "ascending", field = sortField(sort);
  return field ? {field_id: field, order} : {key: sort.replace("-", ""), order};
}

/** The filter record of the server for these options. `sameAs` names the item whose direction group is shown. */
export function listView(options, {sort = "order", sameAs = null} = {}) {
  return {
    dispositions: options.disposition ? [options.disposition] : [], same_as: sameAs, suggestions: options.suggestions, has_note: options.hasNote,
    columns: options.columns, group_by: [...new Set([options.group, options.subgroup])].filter(Boolean), sort: [sorting(options.sort || sort)],
  };
}

export function toggledColumn(options, id) {
  const columns = options.columns.includes(id) ? options.columns.filter(column => column !== id) : [...options.columns, id];
  return {...options, columns: columns.slice(0, maxColumns)};
}

function storage() {
  try { return globalThis.window?.localStorage ?? null; } catch { return null; }
}

function stored(key) {
  try { return JSON.parse(storage()?.getItem(key) ?? "null") ?? {}; } catch { return {}; }
}

const listKey = "checklist.media.lists.v1", pageKey = "checklist.media.page.v1";
const placeKey = (project, type) => JSON.stringify([project, type]);

/**
 * The saved list options of each review type. Other windows save here too, so each save reads the present record again
 * and changes only its own type. Nothing here comes back into a page that is open: its visit has its own options.
 */
export const savedLists = {
  read: (project, type) => stored(listKey)[placeKey(project, type)] ?? null,
  write(project, type, options) {
    try { storage()?.setItem(listKey, JSON.stringify({...stored(listKey), [placeKey(project, type)]: options})); } catch { /* Without room the visit still has them. */ }
  },
};

const backdrops = new Set(["neutral", "light", "dark"]);

/** Settings of the page on this computer. */
export class PageSettings {
  constructor() {
    const saved = stored(pageKey);
    this.backdrop = backdrops.has(saved.backdrop) ? saved.backdrop : "neutral";
    this.hasKeys = saved.hasKeys !== false;
  }

  set(change) {
    Object.assign(this, change);
    const {backdrop, hasKeys} = this;
    try { storage()?.setItem(pageKey, JSON.stringify({backdrop, hasKeys})); } catch { /* They stay for this visit. */ }
  }
}
