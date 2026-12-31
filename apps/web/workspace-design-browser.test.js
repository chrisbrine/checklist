import assert from "node:assert/strict";
import {test} from "node:test";
import {openPage, press, skip} from "./testing/owner-browser.js";

const resize = (tab, width) => tab.send("Emulation.setDeviceMetricsOverride", {width, height: 760, mobile: false, deviceScaleFactor: 1});
const click = (tab, selector) => tab.until(selector, query => {
  const target = document.querySelector(query);
  if (!target?.getClientRects().length) return false;
  target.click();
  return true;
}, selector);

for (const chrome of [undefined, "app"]) {
  test(`${chrome ?? "web"} starts on monitoring and keeps the selected scope when opening Agents`, {skip}, async t => {
    const {tab, sent} = await openPage(t, "overview", chrome, {route: ""});
    await tab.until("monitoring", () => document.querySelector('[data-group=working]'));
    assert.deepEqual(await tab.run(() => [...document.querySelectorAll("#workspace-nav .nav-name")].slice(0, 5)
      .map(label => label.textContent)), ["Overview", "Agents", "Needs You", "Activity", "All Tickets"]);
    assert.ok(await tab.run(() => {
      const group = document.querySelector(".ov-groups");
      return group.firstElementChild.dataset.group === "working" && !group.querySelector(".ov-projects").open &&
        group.querySelector(".ov-request-actions > .link").textContent === "Respond";
    }));
    await tab.run(() => {
      // The stored server answer covers all projects. Supply a valid scoped page for the drill-down.
      const fetch = window.fetch.bind(window);
      window.fetch = (path, init) => {
        const url = new URL(path, location.href);
        if (url.pathname === "/v1/workspace/overview" && url.searchParams.has("project_id")) {
          const empty = {has_more: false, rows: [], total: "0"};
          return Response.json({data: {schema_version: 1, workspace_version: 1, surface: "overview",
            groups: {needs_active: empty, needs_quiet: empty, needs_recovery: empty}}});
        }
        return fetch(path, init);
      };
      const project = document.querySelector(".workspace-overview select");
      project.value = "project-identity";
      project.dispatchEvent(new Event("change"));
    });
    await click(tab, '[data-group=working] [data-key=agents]');
    await tab.until("scoped agents", () => document.querySelector(".scope-bar select")?.value === "project-identity");
    await click(tab, '[data-key="nav:overview"]');
    await tab.until("prior scope", () => document.querySelector(".workspace-overview select")?.value === "project-identity");
    assert.deepEqual(sent, []);
  });

  test(`${chrome ?? "web"} keeps creation in Settings and direct ticket actions in the workspace`, {skip}, async t => {
    const {tab, sent} = await openPage(t, "tickets", chrome);
    await tab.until("ticket toolbar", () => Boolean(document.querySelector(".ticket-toolbar")));
    for (const width of [1280, 960, 375, 320]) {
      await resize(tab, width);
      await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: width < 380 ? "dark" : "light"}]});
      const actual = await tab.run(() => {
        const buttons = [...document.querySelectorAll(".rail button, .ticket-toolbar button")];
        const controls = buttons.filter(n => /^New (ticket|project|Triage)/.test(n.textContent.trim()));
        const main = document.querySelector("#main");
        return [controls.length, main.scrollWidth <= main.clientWidth, document.documentElement.scrollWidth <= innerWidth,
          document.querySelector('[data-key="toolbar:filter"]').offsetHeight >= (innerWidth < 450 ? 44 : 24)];
      });
      assert.deepEqual(actual, [0, true, true, true], String(width));
      if (width === 960) {
        await click(tab, ".owner-compact");
        assert.ok(await tab.run(() => document.querySelector("dialog .rail-archived-toggle .nav-name").offsetWidth > 50));
        await press(tab, "Close");
        await tab.until("restored controls", () => document.querySelector(".rail .owner-controls"));
      }
    }
    await tab.run(() => document.dispatchEvent(new KeyboardEvent("keydown", {key: "n", ctrlKey: true})));
    await tab.until("title ready", () => document.activeElement.name === "title");
    assert.ok(await tab.run(() => {
      const dialog = document.querySelector("dialog[open]");
      return dialog.scrollWidth <= dialog.clientWidth && dialog.querySelector('[type="submit"]').getBoundingClientRect().bottom <= innerHeight;
    }));
    await tab.until("Epic available", () => document.querySelector('.capture-choices select option[value=epic]'));
    for (const scale of [1.5, 1.8]) {
      assert.ok(await tab.run(value => {
        document.documentElement.style.setProperty("--text-scale", value);
        const epic = document.querySelector("dialog .capture-choices select");
        epic.value = "epic";
        epic.dispatchEvent(new Event("change"));
        const kind = document.querySelector("dialog [name=kind]");
        return epic.selectedOptions[0].textContent.includes("Spring") && epic.clientWidth > 160 &&
          epic.getBoundingClientRect().bottom < kind.getBoundingClientRect().top;
      }, scale));
    }
    await tab.run(() => document.documentElement.style.setProperty("--text-scale", 1));
    await press(tab, "Close");
    await click(tab, 'button[data-key^="triage:"]');
    await click(tab, 'button.ticket[data-key*="ticket-one"]');
    await click(tab, '[data-key="detail:note"]');
    await tab.until("direct note", () => document.querySelector('dialog[open] form[data-owner="message_send"] textarea'));
    await tab.send("Input.insertText", {text: "Check this first"});
    await tab.send("Input.dispatchKeyEvent", {type: "keyDown", key: "Escape", windowsVirtualKeyCode: 27});
    await tab.until("closed", () => !document.querySelector("dialog[open]"));
    await click(tab, '[data-key="detail:note"]');
    await tab.until("ticket draft", () => document.querySelector("dialog[open] textarea")?.value === "Check this first");
    await press(tab, "Close");
    await click(tab, '[data-key="next-step:open_request"]');
    await tab.until("inbox", () => document.querySelector('#shell[data-surface="inbox"][data-view="detail"]'));
    assert.deepEqual(sent, []);
    assert.deepEqual(tab.problems, []);
  });
}
