import assert from "node:assert/strict";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {Bench, skip} from "./needs-you-bench.test.js";
import {rarer} from "./needs-you-states.test.js";
import {releaseAssets} from "./testing/take-server.js";
import {packageDirectory} from "./testing/web-core.js";

for (const mode of ["source", "package"]) {
  test(mode + " exposes the full first Look button after expanding submitted files at 1100 px", {skip}, async t => {
    const release = mode === "package" ? releaseAssets(packageDirectory(), fileURLToPath(new URL(".", import.meta.url))) : null;
    const bench = await Bench.start(undefined, release);
    t.after(() => bench.stop());
    const {tab} = bench;
    await bench.open(rarer.submitted.given(), {width: 1100, height: 740});
    await rarer.submitted.steps(bench);
    const hit = await tab.run(() => {
      const node = document.querySelector('[data-key="look:submitted:0"]');
      const box = node.getBoundingClientRect(), pane = node.closest(".pane").getBoundingClientRect();
      const x = box.left + box.width / 2, y = box.top + box.height / 2;
      return {x, y, top: box.top, bottom: box.bottom, start: Math.max(pane.top, 0), end: Math.min(pane.bottom, innerHeight),
        exposed: document.elementFromPoint(x, y) === node};
    });
    assert.ok(hit.exposed && hit.top >= hit.start && hit.bottom <= hit.end, JSON.stringify(hit));
    for (const type of ["mousePressed", "mouseReleased"]) {
      await tab.send("Input.dispatchMouseEvent", {type, x: hit.x, y: hit.y, button: "left", clickCount: 1});
    }
    await tab.until("submitted image", () => document.querySelector(".ask-viewer[open] h2")?.textContent === "start-page.png");
    assert.deepEqual(tab.problems, []);
  });
}
