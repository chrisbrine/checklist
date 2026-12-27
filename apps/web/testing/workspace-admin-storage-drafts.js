import assert from "node:assert/strict";

export async function draftRecovery(tab) {
  const result = await tab.run(async () => {
    const {adminBridge} = await import("./workspace-admin-bridge.js");
    const wait = () => new Promise(resolve => setTimeout(resolve, 0));
    const policies = {
      edit_cleanup: {days: "7", done: "true", purge: "true"},
      edit_archive: {budget: "7", threshold: "7", preset: "keep_originals", unit: "mib"},
    };
    const changed = {days: "8", budget: "8", threshold: "8", done: "false", purge: "false",
      preset: "clean_large_managed_on_archive", unit: "bytes"};
    const field = key => root.querySelector('[name="' + key + '"]');
    const value = key => field(key).type === "checkbox" ? String(field(key).checked) : field(key).value;
    const matches = (actual, expected) => Object.keys(expected).every(key => actual[key] === expected[key]);
    async function setup(name, status) {
      const save = name.replace("edit_", "save_"), drafts = [], proposals = [];
      const initial = policies[name], keys = Object.keys(initial);
      const limits = Object.fromEntries(keys.map(key => [key, key === "preset" ? 40 : 5]));
      let release, scope = "same", values = {...initial};
      const bridge = adminBridge("storage", {async request(kind, fields) {
        let reply = "ready";
        if (kind === "admin_draft") {
          drafts.push(JSON.parse(fields.values));
          if (drafts.length === 1) {
            const patch = await new Promise(resolve => { release = resolve; });
            reply = status;
            values = {...(reply === "saved" ? drafts[0] : initial), ...patch};
          } else {
            reply = "saved";
            values = drafts.at(-1);
          }
        } else if (kind === "admin_propose") proposals.push(fields.control);
        const actions = ["refresh", save];
        const groups = [group("Rules", actions, {editor: name, values})];
        const payload = {display: {scope, title: "Project", groups}, drafts: {[name]: limits},
          status: reply, proposals: actions, message: ""};
        return {schema: "1", area: "storage", snapshot: crypto.randomUUID(), payload: JSON.stringify(payload)};
      }}, () => { throw Error("Unexpected bridge failure"); });
      const mounted = mountAdmin(root, bridge.port);
      await wait();
      return {drafts, proposals, save, async finish(patch, lost) {
        press(save);
        if (lost) scope = "replacement";
        release(patch);
        await wait();
      }, close() { mounted.destroy(); bridge.close(); }};
    }

    async function checkRefresh(key, sibling, page) {
      if (key !== "days" || sibling !== "purge") return true;
      press("refresh");
      await wait();
      return page.proposals[0] === "refresh" && value("days") === "89" && value("purge") === "false";
    }

    function input(key, next) {
      if (field(key).type === "checkbox") field(key).click();
      else edit(key, next);
    }

    async function checkPair(name, key, sibling, status) {
      const page = await setup(name, status);
      const numeric = changed[key] === "8";
      input(key, changed[key]);
      if (numeric) edit(key, "89");
      await page.finish({[sibling]: changed[sibling]});
      const expected = {...policies[name], [sibling]: changed[sibling], [key]: numeric ? "89" : changed[key]};
      const cancelled = !page.proposals.length && page.drafts.length === 1;
      const visible = Object.keys(expected).every(k => value(k) === expected[k]);
      const refreshed = await checkRefresh(key, sibling, page);
      const final = numeric ? "9" : policies[name][key];
      input(key, final);
      press(page.save);
      await wait();
      const correct = matches(page.drafts[1], {...expected, [key]: final});
      page.close();
      return cancelled && visible && refreshed && correct && page.proposals.at(-1) === page.save;
    }
    const failures = [];
    // Every ordered pair of an edited field and an untouched changed sibling.
    for (const [name, initial] of Object.entries(policies)) {
      for (const key in initial) for (const sibling in initial) for (const status of ["saved", "stale", "refused"]) {
        if (key !== sibling && !await checkPair(name, key, sibling, status)) failures.push([name, key, sibling, status]);
      }
    }
    async function checkConflict(choice, status) {
      const page = await setup("edit_archive", status);
      edit("threshold", "8");
      edit("threshold", "89");
      await page.finish({threshold: "12", unit: "bytes"}, choice === "lost");
      if (choice === "lost") {
        if (value("threshold") !== "12" || root.querySelector("[data-conflict]")) failures.push([choice]);
      } else {
        const visible = value("threshold") === "89" && root.textContent.includes("12") && value("unit") === "bytes";
        edit("budget", "40");
        press(page.save);
        await wait();
        if (!visible || page.drafts.length !== 1 || page.proposals.length) failures.push(["conflict", choice]);
        press(choice + "-threshold");
        await wait();
        const threshold = choice === "keep" ? "89" : "12";
        if (!matches(page.drafts[1], {threshold, budget: "40", unit: "bytes"}) || page.proposals.length) failures.push([choice]);
      }
      page.close();
    }
    for (const status of ["stale", "refused", "saved"]) {
      for (const choice of ["keep", "current", "lost"]) await checkConflict(choice, status);
    }
    const page = await setup("edit_archive", "stale");
    edit("threshold", "8");
    edit("budget", "16");
    await page.finish({threshold: "12", unit: "bytes", preset: changed.preset});
    const visible = {threshold: "8", budget: "16", unit: "bytes", preset: changed.preset};
    if (!Object.keys(visible).every(k => value(k) === visible[k])) failures.push(["multiple edits"]);
    window.finishDraftCheck = page.close;
    return failures;
  });
  assert.deepEqual(result, []);
}
