import assert from "node:assert/strict";
import {existsSync, readFileSync, writeFileSync} from "node:fs";
import http from "node:http";
import {join} from "node:path";
import {fileURLToPath} from "node:url";
import test from "node:test";
import {Tab, findBrowser} from "./testing/browser.js";

const browser = findBrowser();
const source = process.env.CHECKLIST_WEB_PACKAGE ?? fileURLToPath(new URL(".", import.meta.url));
const bundled = existsSync(join(source, "workspace-admin.css"));
const css = bundled ? ["style.css", "workspace-admin.css"] : ["tokens.css", "style.css", "workspace-admin-settings-style.css"];
const files = bundled ? [...css, "read.js", "host.js", "workspace-admin.js", "workspace-admin-settings-page.js"] :
  [...css, "web-helpers.js", "workspace-admin-controller.js", "workspace-admin-settings-page.js",
    "workspace-admin-settings-form.js", "workspace-admin-settings-drafts.js", "workspace-admin-bridge.js", "dom.js"];
const html = '<!doctype html><meta charset="utf-8">' + css.map(file => `<link rel="stylesheet" href="/${file}">`).join("") +
  '<link rel="stylesheet" href="size.css"><main></main><script type="module" src="/fixture.js"></script>';

function fixture() {
  const action = (name, label, tone) => ({name, label, tone});
  const field = (name, label, value, kind = "text") => ({name, label, value, kind});
  const choice = (name, label, options) => ({
    ...field(name, label, options[0], "choice"), choices: options.map(value => ({value, label: value})),
  });
  const group = (title, draft, fields, actions, detail) => ({title, draft, fields, actions, detail});
  const sections = ["identity", "context", "defaults", "workflow", "statuses", "tags"].map(name =>
    action("show_" + name, name[0].toUpperCase() + name.slice(1)));
  const screens = {
    show_identity: [
      group("Project identity", "edit_identity", [field("name", "Project name", "Summit"),
        field("prefix", "Future ticket prefix", "SUM"), choice("symbol", "Symbol", ["Leaf", "Film"]),
        choice("accent", "Accent", ["Teal", "Purple"])], [action("save_identity", "Save identity", "primary")]),
      group("Project icon", null, [], [action("choose_image", "Choose image…"), action("clear_image", "Clear image…")]),
      group("Workspace", null, [], [action("choose_folder", "Choose folder…"), action("copy_binding", "Copy instructions")],
        "No verified binding"),
      group("Project access", null, [], [action("archive", "Archive project…", "danger")]),
    ],
    show_context: [group("Project brief", "edit_context", [field("brief", "Brief", "Build <b>one</b> place.", "long")],
      [action("save_context", "Save context", "primary"), action("add_pin", "Add pinned decision")])],
    show_defaults: [group("Capture defaults", "edit_defaults", [field("bug", "Bug", "true", "check"),
      field("brief_bug", "Brief hint", "Reproduce"), field("grace", "Response grace in minutes", "20", "number")],
    [action("save_defaults", "Save defaults", "primary")])],
    show_workflow: [group("Agent rule changes", null, [], [action("change_rule", "Change access…")], "Owner only · Revision 7"),
      group("Routing", "edit_workflow", [choice("preset", "Routing preset", ["Shared", "Codex leads"]),
        field("review", "Independent review", "true", "check")], [action("preview_workflow", "Preview effects", "primary")])],
    show_statuses: [group("In progress", "edit_status", [field("name", "Status name", "In progress"),
      choice("color", "Color", ["Teal", "Blue"]), field("order", "Order", "3", "number")],
    [action("save_status", "Save status"), action("preview_retirement", "Review retirement…")])],
    show_tags: [],
  };
  return {screens, sections, action, group, choice, field};
}

function host({screens, sections, action, group, choice, field}) {
  const root = document.querySelector("main");
  window.screens = screens;
  let current = "show_identity", version = 0;
  const log = [];
  const snapshot = status => {
    const groups = screens[current];
    const drafts = Object.fromEntries(groups.filter(g => g.draft).map(g => [
      g.draft, Object.fromEntries(g.fields.map(f => [f.name, f.limit ?? 200])),
    ]));
    const proposals = [...sections, ...groups.flatMap(g => g.actions)].map(a => a.name);
    return {version: String(++version), status, drafts, proposals,
      display: {title: "Summit", sections, section: current, groups: structuredClone(groups)}};
  };
  const step = async (type, args) => {
    const [seen, name, values] = args;
    if (seen !== String(version)) throw Error("Replayed version");
    log.push([type, name, values ?? null, args.length]);
    if (window.pause) await new Promise(resolve => { window.resume = resolve; });
    if (window.rejectCall) throw Error("protected error");
    if (window.refuse) {
      window.onRefusal?.(screens[current]);
      return snapshot(window.refuse);
    }
    if (values) {
      const group = screens[current].find(g => g.draft === name);
      for (const field of group.fields) field.value = values[field.name];
      window.afterDraft?.(screens[current]);
      return snapshot("saved");
    }
    if (Object.hasOwn(screens, name)) current = name;
    if (name === "preview_workflow") screens[current].push(group("2 affected tickets", "edit_reason",
      [field("reason", "Reason", "")], [action("apply_workflow", "Apply workflow…")]));
    if (name === "preview_retirement") screens[current] = [group("1 affected ticket", "edit_remap",
      [choice("target", "Replacement status", ["Working", "Testing"])],
      [action("retire_status", "Retire status…", "danger")], "SUM-1 · Repair the roof")];
    return snapshot(name === "change_rule" ? "cancelled" : "ready");
  };
  const {port} = adminBridge("settings", {request: async (kind, fields) => {
    const args = [String(version), fields.control];
    if (kind === "admin_draft") args.push(JSON.parse(fields.values));
    const result = kind === "admin_read" ? snapshot("ready") : await step(kind === "admin_draft" ? "draft" : "proposal", args);
    const {version: ignored, ...payload} = result;
    return {area: "settings", schema: "1", snapshot: crypto.randomUUID(), payload: JSON.stringify({...payload, message: ""})};
  }}, () => {});
  window.mount = host => mountAdmin(root, host);
  window.desk = window.mount(port);
  window.log = log;
  window.click = key => root.querySelector('[data-key="' + key + '"]').click();
  window.edit = (name, value) => {
    const node = root.querySelector('[name="' + name + '"]');
    node.focus();
    node.value = value;
    node.dispatchEvent(new Event("input", {bubbles: true}));
  };
}

function serve(request, response) {
  const name = request.url.slice(1);
  const type = name.endsWith(".css") ? "text/css" : name.endsWith(".js") ? "text/javascript" : "text/html";
  response.setHeader("Content-Security-Policy", "default-src 'none'; style-src 'self'; script-src 'self'; base-uri 'none'");
  response.setHeader("Content-Type", type + "; charset=utf-8");
  if (!name) return response.end(html);
  if (name === "size.css") return response.end(".large{--text-scale:1.5}");
  if (name === "fixture.js") return response.end(bundled
    ? `import {mountAdmin} from "./workspace-admin-settings-page.js"; import {$m} from "./workspace-admin.js"; const {adminBridge} = $m["workspace-admin-bridge.js"]; (${host})((${fixture})());`
    : `import {mountAdmin} from "./workspace-admin-settings-page.js"; import {adminBridge} from "./workspace-admin-bridge.js"; (${host})((${fixture})());`);
  if (files.includes(name)) return response.end(readFileSync(join(source, name)));
  response.writeHead(404).end();
}

async function capture(tab, name) {
  if (process.env.SETTINGS_PROOF) writeFileSync(join(process.env.SETTINGS_PROOF, name + ".png"), await tab.picture());
}

async function open(t, width, scheme) {
  const server = http.createServer(serve);
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  t.after(() => { server.closeAllConnections(); server.close(); });
  const tab = await Tab.open(browser, {width, height: 940});
  t.after(async () => { await tab.close(); assert.deepEqual(tab.problems, []); });
  await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: scheme}]});
  await tab.send("Page.navigate", {url: `http://127.0.0.1:${server.address().port}/`});
  await tab.until("settings", () => document.querySelector("input")?.value === "Summit");
  return tab;
}

const fits = () => document.documentElement.scrollWidth <= window.innerWidth;
const idle = () => !document.querySelector("[aria-busy]");

test("Settings preserves new typing and submits once, with only the current version", {skip: !browser}, async t => {
  const tab = await open(t, 760, "light");
  await capture(tab, "identity-light");
  await tab.run(() => { window.pause = true; edit("name", "River"); });
  await tab.until("draft in flight", () => !!window.resume);
  await tab.run(() => { edit("name", "River park"); click("save_identity"); click("save_identity"); window.pause = false; resume(); });
  await tab.until("saved", idle);
  const log = await tab.run(() => window.log);
  assert.deepEqual(log.map(row => row[0]), ["draft", "draft", "proposal"]);
  assert.equal(log[1][2].name, "River park");
  assert.deepEqual(log[2], ["proposal", "save_identity", null, 2]);
  await tab.run(() => document.querySelector('[data-key="show_context"]').focus());
  for (const type of ["keyDown", "keyUp"]) await tab.send("Input.dispatchKeyEvent", {type, key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: type === "keyDown" ? "\r" : ""});
  await tab.until("keyboard navigation", () => !!document.querySelector("textarea"));
  assert.equal(await tab.run(() => document.activeElement.dataset.key), "show_context");
  assert.equal(await tab.run(() => document.querySelector("textarea").value), "Build <b>one</b> place.");
  await tab.run(() => { window.refuse = "stale"; edit("brief", "Draft"); click("save_context"); });
  await tab.until("revision warning", () => document.body.innerText.includes("Settings changed"));
  assert.equal(await tab.run(() => log.some(row => row[1] === "save_context")), false);
});

test("Settings offers Mac controls, policy and remap previews at large text in dark mode", {skip: !browser}, async t => {
  const tab = await open(t, 320, "dark");
  await tab.run(() => document.documentElement.classList.add("large"));
  for (const name of ["choose_image", "clear_image", "choose_folder", "copy_binding", "archive", "show_defaults",
    "show_workflow", "change_rule", "preview_workflow", "show_statuses", "preview_retirement", "show_tags"]) {
    await tab.run(key => click(key), name);
    await tab.until("finished " + name, idle);
    assert.ok(await tab.run(fits), name);
    assert.equal(await tab.run(() => log.at(-1)[1]), name);
    if (name === "change_rule") assert.match(await tab.run(() => document.body.innerText), /Cancelled/);
    if (name === "preview_workflow") await capture(tab, "workflow-dark");
    if (name === "preview_retirement") {
      assert.match(await tab.run(() => document.body.innerText), /SUM-1/);
      await capture(tab, "remap-dark");
    }
  }
  assert.match(await tab.run(() => document.body.innerText), /No settings/);
  assert.equal(await tab.run(() => document.querySelector('input[type="file"]') !== null), false);
});

test("Settings discards protected data on rejection, reloads without replay and ignores teardown replies", {skip: !browser}, async t => {
  const tab = await open(t, 560, "light");
  await tab.run(() => { window.rejectCall = true; click("archive"); });
  await tab.until("host unavailable", () => document.body.innerText.includes("Try again"));
  assert.doesNotMatch(await tab.run(() => document.body.innerText), /protected|Summit/);
  await tab.run(() => { window.rejectCall = false; document.querySelector("button").click(); });
  await tab.until("read again", () => document.body.innerText.includes("Summit"));
  assert.equal(await tab.run(() => log.length), 1);
  await tab.run(() => { window.pause = true; click("save_identity"); });
  await tab.until("pending", () => !!window.resume);
  await tab.run(() => { desk.destroy(); resume(); });
  assert.equal(await tab.run(() => document.body.innerText), "");
  await tab.run(() => { window.desk = mount(null); });
  assert.match(await tab.run(() => document.body.innerText), /Settings are unavailable/);
});

async function pendingEdit(tab, edit) {
  await tab.run(() => { window.pause = true; window.resume = null; });
  await tab.run(edit);
  await tab.until("draft in progress", () => !!window.resume);
}

async function release(tab) {
  await tab.run(() => { window.pause = false; resume(); });
  await tab.until("settled", idle);
}

test("stale and refused drafts keep later typing and require a new press", {skip: !browser}, async t => {
  const tab = await open(t, 620, "light");
  for (const status of ["stale", "refused"]) {
    await tab.run(status => { window.refuse = status; }, status);
    await pendingEdit(tab, () => edit("name", "River"));
    await tab.run(() => { edit("name", "River park"); click("save_identity"); });
    await release(tab);
    assert.equal(await tab.run(() => document.querySelector('[name="name"]').value), "River park");
    assert.ok(await tab.run(() => document.querySelector(".ps-status").innerText.length));
    assert.equal(await tab.run(() => log.some(row => row[0] === "proposal")), false);
  }
  await tab.run(() => { window.refuse = false; click("save_identity"); });
  await tab.until("explicit retry", idle);
  assert.equal(await tab.run(() => log.at(-2)[2].name), "River park");
});

test("changed affected tickets and replacement labels cancel a queued retirement", {skip: !browser}, async t => {
  const tab = await open(t, 600, "light");
  await tab.run(() => click("show_statuses"));
  await tab.until("statuses", idle);
  await tab.run(() => click("preview_retirement"));
  await tab.until("remap", idle);
  for (const change of ["list", "target", "same"]) {
    await pendingEdit(tab, () => edit("target", "Testing"));
    await tab.run(change => {
      window.afterDraft = ([group]) => {
        if (change === "list") group.detail += "\nSUM-2 · Added";
        if (change === "target") group.fields[0].choices[1].label = "Done";
      };
      click("retire_status");
    }, change);
    await release(tab);
    assert.equal(await tab.run(() => log.filter(row => row[1] === "retire_status").length), change === "same" ? 1 : 0);
  }
});

test("a shifted brief boundary or changed ticket type never receives the previous field’s text", {skip: !browser}, async t => {
  const tab = await open(t, 640, "dark");
  await tab.run(() => {
    const context = screens.show_context;
    context[0].fields[0].limit = 32768;
    context[0].fields[0].value = "A".repeat(32768);
    context.push({title: "Brief continued", draft: "continued", fields: [
      {name: "second", label: "Brief", kind: "long", value: "BCDEF"}], actions: []});
    click("show_context");
  });
  await tab.until("brief", idle);
  await pendingEdit(tab, () => edit("brief", "A".repeat(32767)));
  await tab.run(() => {
    window.afterDraft = groups => { groups[0].fields[0].value += "B"; groups[1].fields[0].value = "CDEF"; };
    edit("second", "BCDEF!");
    click("save_context");
  });
  await release(tab);
  assert.equal(await tab.run(() => log.at(-1)[1]), "edit_context");
  assert.equal(await tab.run(() => document.querySelector(".ps-recovery textarea").value), "BCDEF!");
  await tab.run(() => {
    screens.show_workflow[0] = {title: "Ticket type", draft: "select_kind", fields: [
      {name: "kind", label: "Kind", kind: "text", value: "Bug"}], actions: []};
    click("show_workflow");
  });
  await tab.until("workflow", idle);
  await pendingEdit(tab, () => edit("kind", "Work"));
  await tab.run(() => {
    window.afterDraft = groups => { groups[1].title = "Work routing"; };
    edit("preset", "Codex leads");
    click("preview_workflow");
  });
  await release(tab);
  assert.equal(await tab.run(() => log.at(-1)[1]), "select_kind");
  assert.equal(await tab.run(() => document.querySelector('[name="preset"]').value), "Shared");
  assert.equal(await tab.run(() => document.querySelectorAll(".ps-recovery textarea").length), 2);
});

test("successful drafts preserve keyboard undo and local UTF-8 validation keeps the version", {skip: !browser}, async t => {
  const tab = await open(t, 700, "light");
  await tab.run(() => { const field = document.querySelector("input"); field.select(); document.execCommand("insertText", false, "River"); });
  await tab.until("draft saved", () => document.querySelector(".ps-status").dataset.state === "saved");
  assert.equal(await tab.run(() => { document.execCommand("undo"); return document.querySelector("input").value; }), "Summit");
  await tab.run(() => { edit("name", "界".repeat(70)); click("save_identity"); });
  await tab.until("invalid", () => !!document.querySelector("input:invalid"));
  assert.equal(await tab.run(() => log.some(entry => entry[0] === "proposal")), false);
  await tab.run(() => { edit("name", "Valid"); click("save_identity"); });
  await tab.until("corrected", idle);
  assert.equal(await tab.run(() => log.at(-1)[1]), "save_identity");
  await tab.run(() => {
    const fields = screens.show_context[0].fields;
    fields[0].limit = 32768;
    fields.push({...fields[0], name: "other", label: "More"});
    click("show_context");
  });
  await tab.until("context", idle);
  await tab.run(() => {
    edit("brief", "A".repeat(32768));
    edit("other", "B".repeat(32768));
    click("save_context");
  });
  await tab.until("combined limit", () => !!document.querySelector("textarea:invalid"));
  assert.equal(await tab.run(() => log.at(-1)[1]), "show_context");
  await tab.run(() => edit("other", "Shorter"));
  await tab.until("combined correction saved", () => !!document.querySelector('[data-state="saved"]'));
  assert.equal(await tab.run(() => document.querySelector("textarea:invalid") == null), true);
});

async function splitBrief(tab) {
  await tab.run(() => {
    const context = screens.show_context;
    context[0].fields[0].limit = 32768;
    context[0].fields[0].value = "A".repeat(32767) + "Z";
    context[1] = {title: "Brief continued", draft: "continued", fields: [
      {name: "second", label: "Brief", kind: "long", value: "BCDEF"}], actions: []};
    window.afterDraft = groups => {
      const [first, second] = groups.map(group => group.fields[0]);
      const text = first.value + second.value;
      first.value = text.slice(0, 32768);
      second.value = text.slice(32768);
    };
    click("show_context");
  });
  await tab.until("context", idle);
}

test("an undo or retyped last character stays recoverable after a late brief split", {skip: !browser}, async t => {
  const tab = await open(t, 640, "light");
  for (const undo of [false, true]) {
    await splitBrief(tab);
    await pendingEdit(tab, () => {
      const field = document.querySelector('[name="brief"]');
      field.focus();
      field.setSelectionRange(32767, 32768);
      document.execCommand("delete");
    });
    assert.equal(await tab.run(() => log.at(-1)[2].brief.length), 32767);
    const restored = await tab.run(undo => {
      if (undo) document.execCommand("undo");
      else document.execCommand("insertText", false, "Z");
      click("save_context");
      return document.querySelector('[name="brief"]').value;
    }, undo);
    assert.equal(restored, "A".repeat(32767) + "Z");
    await release(tab);
    assert.equal(await tab.run(() => document.querySelector(".ps-recovery textarea")?.value), restored);
    assert.equal(await tab.run(() => document.querySelector('[name="brief"]').value.at(-1)), "B");
    assert.equal(await tab.run(() => log.at(-1)[1]), "edit_context");
    await tab.run(() => document.querySelector(".ps-recovery button").click());
  }
  await splitBrief(tab);
  await pendingEdit(tab, () => edit("brief", "A".repeat(32767) + "Y"));
  await tab.run(() => { edit("second", "BCDEF!"); click("save_context"); });
  await release(tab);
  assert.equal(await tab.run(() => log.filter(row => row[1] === "save_context").length), 1);
  assert.equal(await tab.run(() => log.at(-2)[2].second), "BCDEF!");
});

test("undo survives changed saved, stale and refused facts until access ends", {skip: !browser}, async t => {
  const tab = await open(t, 640, "light");
  for (const status of ["saved", "stale", "refused"]) {
    await tab.run(status => {
      window.refuse = status === "saved" ? null : status;
      screens.show_identity[0].fields[0].value = "Summit";
      window.afterDraft = ([group]) => { group.detail = "Updated elsewhere"; };
      window.onRefusal = ([group]) => { group.fields[0].value = "Other"; };
    }, status);
    await pendingEdit(tab, () => {
      document.querySelector('[name="name"]').select();
      document.execCommand("insertText", false, "River");
    });
    assert.equal(await tab.run(() => {
      document.execCommand("undo");
      return document.querySelector('[name="name"]').value;
    }), "Summit");
    await release(tab);
    await tab.until("recovered", () => !!document.querySelector(".ps-recovery textarea"));
    assert.equal(await tab.run(() => document.querySelector(".ps-recovery textarea").value), "Summit");
    assert.equal(await tab.run(() => log.at(-1)[1]), "edit_identity");
    if (status !== "refused") {
      await tab.run(() => {
        document.querySelector(".ps-recovery button").click();
        window.refuse = null;
        screens.show_identity[0].fields[0].value = "Summit";
        click("show_identity");
      });
      await tab.until("reset", idle);
    }
  }
  await tab.run(() => { window.rejectCall = true; click("show_context"); });
  await tab.until("access ended", () => document.body.innerText.includes("Try again"));
  assert.equal(await tab.run(() => document.querySelectorAll("input,textarea").length), 0);
});
