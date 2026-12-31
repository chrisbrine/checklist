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
  test(`${chrome ?? "web"} keeps one visible capture action, compact navigation and direct ticket actions`, {skip}, async t => {
    const {tab, sent} = await openPage(t, "tickets", chrome);
    await tab.until("ticket toolbar", () => Boolean(document.querySelector(".ticket-toolbar")));
    for (const width of [1280, 960, 375, 320]) {
      await resize(tab, width);
      await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: width < 380 ? "dark" : "light"}]});
      const actual = await tab.run(() => {
        const controls = [...document.querySelectorAll('.owner-controls .primary, [data-key="toolbar:new-ticket"]')].filter(n => n.getClientRects().length);
        const main = document.querySelector("#main");
        return [controls.length, main.scrollWidth <= main.clientWidth, document.documentElement.scrollWidth <= innerWidth,
          controls.every(n => n.getBoundingClientRect().height >= (innerWidth < 450 ? 44 : 24))];
      });
      assert.deepEqual(actual, [1, true, true, true], String(width));
      if (width === 960) {
        await click(tab, ".owner-compact");
        assert.ok(await tab.run(() => document.querySelector("dialog .rail-archived-toggle .nav-name").offsetWidth > 50));
        await press(tab, "Close");
        await tab.until("restored controls", () => document.querySelector(".rail .owner-controls"));
      }
    }
    await click(tab, '[data-key="toolbar:new-ticket"]');
    await tab.until("title ready", () => document.activeElement.name === "title");
    assert.ok(await tab.run(() => {
      const dialog = document.querySelector("dialog[open]");
      return dialog.scrollWidth <= dialog.clientWidth && dialog.querySelector('[type="submit"]').getBoundingClientRect().bottom <= innerHeight;
    }));
    await press(tab, "Close");
    await click(tab, 'button[data-key^="triage:"]');
    await click(tab, 'button.ticket[data-key*="ticket-one"]');
    await click(tab, '[data-key="detail:note"]');
    await tab.until("direct note", () => document.querySelector('dialog[open] form[data-owner="message_send"] textarea'));
    await press(tab, "Close");
    await click(tab, '[data-key="next-step:open_request"]');
    await tab.until("inbox", () => document.querySelector('#shell[data-surface="inbox"][data-view="detail"]'));
    assert.deepEqual(sent, []);
    assert.deepEqual(tab.problems, []);
  });
}
