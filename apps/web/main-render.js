import {replace} from "./dom.js";
import {buildSharedToolbar} from "./filters-view.js";
import {announce, ui} from "./layout.js";
import {views} from "./list-page.js";
import {activeScrollBox, keepScroll} from "./row-heights.js";
import {offerHostCommands} from "./ticket-select.js";
import {finishTicketsRender, prepareTicketsRender} from "./ticket-views.js";
import {buildSharedRowContext, ticketSections} from "./tickets-view.js";

export function refreshTicketToolbar(pane) {
  if (pane.page?.kind !== "tickets") return;
  const toolbar = buildSharedToolbar(pane, pane.page.data, pane.orderedTickets, announce);
  paintToolbar(pane, toolbar, "passive", true);
}

function keepToolbar(pane, mode) {
  if (mode !== "passive") return mode === "scroll";
  // Media appends late groups to the focused picker and sorts them only on blur.
  if (pane.page.kind === "rounds") return ui.toolbar.contains(document.activeElement);
  return document.activeElement?.dataset?.key === "filter:text";
}

function buildView(pane, viewport, withToolbar = true, scrollList = null) {
  if (pane.page.kind !== "tickets") return views[pane.page.kind](pane.page.data, pane.app, viewport);
  const {ctx, ordered} = buildSharedRowContext(pane, pane.page.data, viewport, announce);
  pane.orderedTickets = ordered;
  const data = pane.page.data;
  return {
    toolbar: withToolbar ? buildSharedToolbar(pane, data, ordered, announce) : null,
    nodes: ticketSections(data, ctx, scrollList),
    next: data.tickets_page.has_more ? data.tickets_page.next_cursor : null,
  };
}

function placeRows(pane, seen, drawn) {
  const now = pane.viewport();
  if (Math.abs(now.triagesHeight - seen.triagesHeight) >= 2 && ui.list.querySelector(".virtual-spacer")) replace(ui.list, buildView(pane, now, false).nodes, {passive: true, scroll: true, ...drawn});
}

function paintToolbar(pane, toolbar, mode, passive) {
  if (!toolbar || keepToolbar(pane, mode)) return;
  const el = document.activeElement?.dataset?.key === "filter:text" ? document.activeElement : null, caret = el ? [el.selectionStart, el.selectionEnd] : null;
  replace(ui.toolbar, [toolbar], {passive, announce});
  const next = caret ? ui.toolbar.querySelector?.('[data-key="filter:text"]') : null;
  if (next) { next.focus?.(); next.setSelectionRange?.(caret[0], caret[1]); }
}

function prepareCatalog(pane) {
  if (pane.page.kind !== "epics") return;
  ui.toolbar.replaceChildren();
  if (pane.host.available && (!pane._offeredPage || globalThis.window?.__checklistPage !== pane._offeredPage)) offerHostCommands(pane);
}

export function renderMainPane(pane, mode) {
  const scroll = mode === "scroll", passive = mode !== "enter" && mode !== "initial";
  const seen = pane.viewport(), box = activeScrollBox(ui.main), isTickets = pane.page.kind === "tickets";
  prepareCatalog(pane);
  const anchor = isTickets ? prepareTicketsRender(pane, mode, seen, ui.list, box, offerHostCommands) : null;
  const view = buildView(pane, seen, !keepToolbar(pane, mode), scroll ? {list: ui.list, box} : null), drawn = {announce, placed: () => pane.app.deck.place()};
  paintToolbar(pane, view.toolbar, mode, passive);
  if (view.nodes) keepScroll(ui.list, box, () => {
    replace(ui.list, view.nodes, {passive, scroll, ...drawn});
    placeRows(pane, seen, drawn);
  }, {scroll});
  else drawn.placed();
  if (isTickets) finishTicketsRender(pane, anchor, ui.list, box, !view.nodes);
  else if (pane.page.kind === "rounds") pane.app.reviewPage.placed();
  return view;
}
