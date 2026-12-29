import assert from "node:assert/strict";
import {existsSync, readFileSync} from "node:fs";
import {homedir} from "node:os";
import {join} from "node:path";
import {test} from "node:test";
import {fileURLToPath, pathToFileURL} from "node:url";
import {syntheticRound} from "./workspace-admin-rounds-fixture.test.js";
import {findBrowser} from "./testing/browser.js";

const source = process.env.CHECKLIST_WEB_PACKAGE || fileURLToPath(new URL("./", import.meta.url));
const driver = process.env.PLAYWRIGHT_CORE || join(homedir(), ".local/opt/playwright-cli/node_modules/playwright-core/index.mjs");
const engine = process.env.ROUNDS_WEBKIT ? "webkit" : "chromium";
const css = existsSync(join(source, "workspace-admin.css"))
  ? ["style.css", "workspace-admin.css"] : ["tokens.css", "style.css", "workspace-admin-rounds-page.css"];
const html = '<!doctype html><meta charset=utf-8>' + css.map(file => `<link rel="stylesheet" href="${file}">`).join("") + "<main></main>";

async function setup(browser, options) {
  const page = await browser.newPage(options);
  page.setDefaultTimeout(4000);
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await page.route("**/*", async route => {
    const url = new URL(route.request().url());
    if (url.origin !== "https://example.test") { errors.push(url.origin); return route.abort(); }
    if (url.pathname === "/") return route.fulfill({contentType: "text/html", body: html,
      headers: {"Content-Security-Policy": "default-src 'self'; connect-src 'none'; object-src 'none'; base-uri 'none'"}});
    const file = url.pathname.slice(1);
    if (!/^[a-z.-]+\.(css|js)$/.test(file)) return route.abort();
    return route.fulfill({body: readFileSync(join(source, file)), contentType: file.endsWith(".js") ? "text/javascript" : "text/css"});
  });
  await page.goto("https://example.test/");
  const key = name => page.locator('[data-key="' + name + '"]');
  const start = async scenario => {
    await page.evaluate(() => window.round?.destroy());
    await page.evaluate(syntheticRound, scenario);
  };
  const proof = async name => {
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    if (process.env.ROUNDS_PROOF) await page.screenshot({path: join(process.env.ROUNDS_PROOF, engine + "-" + name + ".png"), fullPage: true});
  };
  return {page, errors, start, proof, key, click: name => key(name).click(), calls: () => page.evaluate(() => window.calls)};
}

async function grouping({page, start, proof, key, click, calls}) {
  await start("open");
  assert.equal(await key("preview_group").isDisabled(), true);
  await key("items-a").focus();
  await page.keyboard.press("Space");
  assert.equal(await key("items-a").isChecked(), true);
  await key("mode").selectOption("group");
  assert.equal(await key("preview_group").isDisabled(), true);
  await key("group").selectOption("n");
  await key("note").fill("Try the silhouettes");
  await click("edit_round");
  assert.equal(await key("note").inputValue(), "Try the silhouettes");
  await proof("group");
  await click("preview_group");
  assert.equal((await calls()).at(-1)[1].group, "n");
  assert.match(await page.locator("main").innerText(), /Signal tower/);
  await key("prepare_group").evaluate(node => { node.click(); node.click(); });
  assert.equal((await calls()).filter(([name]) => name === "prepare_group").length, 1);
  await click("resume_group");
  await click("retry_failed");
  assert.doesNotMatch(await page.locator("main").innerText(), /Harbour at dawn/);
  await start("empty");
  assert.match(await page.locator("main").innerText(), /No eligible items/);
  await key("mode").selectOption("all");
  await key("filter").selectOption("pending");
  await key("decision").selectOption("changes_requested");
  assert.equal(await key("preview_group").isDisabled(), true);
  await key("note").fill("🌊".repeat(10));
  await click("preview_group");
  assert.deepEqual(await calls(), []);
}

async function actions({page, start, proof, key, click, calls}) {
  await start("open");
  await click("nav-context");
  assert.equal(await page.locator("b").count(), 0);
  await key("direction").fill("Go west");
  await click("approve_direction");
  await key("context_reason").fill("Updated palette");
  await click("migrate_context");
  await click("nav-successor");
  await key("title").fill("Coastal studies II");
  await click("successors-b");
  await click("carry-b");
  await click("create_successor");
  assert.equal((await calls()).at(-2)[1].carry, "b");
  await click("nav-links");
  await key("query").fill("Palette");
  await click("find_tickets");
  await key("ticket").selectOption("t");
  await click("link_ticket");
  await click("send_result");
  await click("nav-rework");
  await key("epic").selectOption("e");
  await click("rework-b");
  await click("preview_rework");
  await click("create_rework");
  assert.deepEqual((await calls()).filter(([name]) => name !== "edit_round").map(([name]) => name),
    ["approve_direction", "migrate_context", "create_successor", "find_tickets", "link_ticket", "send_result", "preview_rework", "create_rework"]);
  await start("open");
  await click("nav-context");
  await click("approve_context");
  await key("context_reason").fill("Keep the published colours");
  await click("keep_context");
  await click("nav-links");
  await click("clear_link");
  await click("nav-finish");
  await key("reason").fill("Closed early");
  await click("cancel_round");
  await click("nav-group");
  await page.locator("summary").click();
  await key("operation").fill("b20afac6-aa6a-4fc6-8e07-7dd7b98c6034");
  await click("load_operation");
  assert.deepEqual((await calls()).filter(([name]) => name !== "edit_round").map(([name]) => name),
    ["approve_context", "keep_context", "clear_link", "cancel_round", "load_operation"]);
  await start("blocked");
  await click("nav-finish");
  assert.equal(await key("close_round").isDisabled(), true);
  await start("history");
  await click("nav-finish");
  await click("archive_round");
  assert.equal(await key("delete_round").isDisabled(), true);
  await key("reason").fill("Duplicate study");
  await proof("finish");
  await click("delete_round");
  assert.equal((await calls()).at(-1)[0], "delete_round");
}

async function recovery({page, start, key, click, calls}) {
  await start("lost");
  await click("nav-finish");
  await click("close_round");
  assert.doesNotMatch(await page.locator("main").innerText(), /Coastal/);
  await page.getByText("Check again", {exact: true}).click();
  await click("check_receipt");
  assert.deepEqual((await calls()).map(([name]) => name), ["close_round", "check_receipt"]);
  await start("stale");
  await click("nav-finish");
  await key("reason").fill("Duplicate");
  await click("cancel_round");
  assert.deepEqual((await calls()).map(([name]) => name), ["edit_round"]);
  await start("absent");
  assert.match(await page.locator("main").innerText(), /Round unavailable/);
  await start("slow");
  assert.match(await page.locator("main").innerText(), /Loading/);
  await page.evaluate(() => { window.round.destroy(); window.release(); });
  assert.equal(await page.locator("main").innerText(), "");
}

async function changes({page, start, key, click, calls}) {
  for (const mode of ["stale", "refused", "blank", "changed", "facts", "moved"]) {
    await start(mode);
    await click("nav-finish");
    await key("reason").fill("Just typed");
    await click("cancel_round");
    assert.deepEqual((await calls()).map(([name]) => name), ["edit_round"]);
    if (mode === "blank") {
      assert.equal(await page.locator("textarea").inputValue(), "Just typed");
      assert.match(await page.locator("main").innerText(), /changed/);
    } else if (["changed", "facts", "moved"].includes(mode)) {
      assert.match(await page.locator("main").innerText(), /Review them/);
      await click("cancel_round");
      assert.equal((await calls()).at(-1)[0], "cancel_round");
    } else assert.equal(await key("reason").inputValue(), "Just typed");
  }
  await start("cancelled");
  await click("nav-context");
  await key("direction").fill("New direction");
  await click("approve_context");
  assert.equal(await key("direction").inputValue(), "New direction");
  await key("context_reason").fill("Palette changed");
  await click("nav-finish");
  assert.equal(await key("reason").inputValue(), "");
  assert.equal(await key("cancel_round").isDisabled(), true);
}

async function paging({page, start, key, click}) {
  for (const kind of ["items", "tickets"]) {
    await start("page");
    await click("nav-links");
    await page.locator("summary").click();
    await key("item").selectOption("a");
    assert.equal(await page.evaluate(() => document.activeElement.dataset.key), "item");
    await key("query").fill("Palette");
    await click("find_tickets");
    await key("ticket").selectOption("t");
    await click(kind + "next");
    assert.equal(await key("link_ticket").isDisabled(), true);
    assert.equal(await key("query").isVisible(), true);
  }
  await start("page");
  await key("mode").selectOption("group");
  await key("group").selectOption("n");
  await click("itemsnext");
  assert.equal(await key("preview_group").isDisabled(), true);
  await start("page");
  await click("nav-rework");
  await key("epic").selectOption("e");
  await click("rework-b");
  await click("epicsnext");
  assert.equal(await key("preview_rework").isDisabled(), true);
}

test("Media round management in " + engine, {skip: !existsSync(driver) && "Playwright unavailable"}, async () => {
  const playwright = await import(pathToFileURL(driver));
  const pinned = playwright.chromium.executablePath();
  const executablePath = process.env.ROUNDS_WEBKIT || (existsSync(pinned) ? pinned : findBrowser() ?? pinned);
  const browser = await playwright[engine].launch({executablePath});
  try {
    console.log(engine, browser.version());
    for (const [colorScheme, width] of [["light", 780], ["dark", 320]]) {
      const ctx = await setup(browser, {colorScheme, viewport: {width, height: 760}});
      if (width === 320) await ctx.page.evaluate(() => document.documentElement.style.setProperty("--text-scale", "1.6"));
      await ctx.start("open");
      await ctx.proof(colorScheme);
      if (width === 320) await actions(ctx);
      else { await grouping(ctx); await recovery(ctx); await changes(ctx); await paging(ctx); }
      assert.deepEqual(ctx.errors, []);
      await ctx.page.close();
    }
  } finally { await browser.close(); }
});
