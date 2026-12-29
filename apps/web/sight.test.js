import assert from "node:assert/strict";
import {test} from "node:test";
import {lineOf, lookedAt, shareOf} from "./sight-rule.js";

/* CL-1023: which take the owner looks at, by numbers alone. The view goes from 100 to 700. */
const view = {top: 100, bottom: 700}, middle = 400;
const take = (item, top, height = 500, left = 0) => ({item, top, bottom: top + height, left});

test("a take is whole with nine tenths of its pictures, or when it fills the window", () => {
  assert.equal(shareOf(take("a", 100), view), 1);
  assert.equal(shareOf(take("a", 60), view), 1, "a nudge hides nothing that matters");
  assert.ok(Math.abs(shareOf(take("a", -150), view) - 250 / 500 / .9) < 1e-9);
  assert.equal(shareOf(take("a", -300, 1500), view), 1, "taller than the window");
  assert.equal(shareOf(take("a", 700), view), 0);
  assert.equal(shareOf(take("a", 200, 0), view), 0, "no height yet");
});

test("the take that shows the most counts, whatever was chosen before", () => {
  const at = shift => [take("a", 100 - shift), take("b", 700 - shift)];
  for (const [shift, before, wanted] of [[0, "a", "a"], [240, "b", "a"], [260, "a", "b"], [600, "a", "b"], [600, "b", "b"], [0, null, "a"]]) {
    for (const isChosen of [false, true]) assert.equal(lookedAt(at(shift), view, middle, before, isChosen), wanted, `${shift} from ${before}, ${isChosen}`);
  }
  for (const before of ["a", "b"]) for (const shift of [247, 250, 253]) assert.equal(lookedAt(at(shift), view, middle, before), before, `about half and half stays, ${shift}`);
  assert.equal(lookedAt([take("a", -900)], view, middle, "a"), null, "nothing is on the screen");
});

test("of several whole takes the one in the middle counts, at both ends of the page the first and the last", () => {
  const four = shift => ["a", "b", "c", "d"].map((item, at) => take(item, 110 + at * 200 - shift, 180));
  assert.equal(lookedAt(four(0), view, middle, null), "b");
  assert.equal(lookedAt(four(0), view, view.top, "d"), "a", "the first one at the start");
  assert.equal(lookedAt(four(200), view, view.bottom, "a"), "d", "the last one at the end");
  assert.equal(lookedAt(four(200), view, middle, "b"), "c");
  assert.equal(lookedAt(four(100), view, middle, "b"), "b", "nearly as near stays");
  assert.equal(lookedAt(four(100), view, middle, "c"), "c", "nearly as near stays");
  for (const item of ["a", "b", "c"]) assert.equal(lookedAt(four(0), view, middle, item, true), item, "an own choice stays among whole takes");
  assert.equal(lookedAt(four(60), view, middle, "a", true), "b", "and not when it is cut");
});

test("takes beside each other: the current one stays, else the one in its column", () => {
  const cells = ["nw", "n", "ne"].map((item, at) => take(item, 200, 180, at * 300)), lower = ["w", "hub", "e"].map((item, at) => take(item, 420, 180, at * 300));
  for (const {item} of [...cells, ...lower]) assert.equal(lookedAt([...cells, ...lower], view, middle, item), item);
  const gone = ["nw", "n", "ne"].map((item, at) => take(item, -80, 180, at * 300)).map(one => ({...one, bottom: 130}));
  assert.equal(lookedAt([...gone, ...lower], view, middle, "ne"), "e");
});

test("the line of the look goes from the top edge at the start to the bottom edge at the end, without a jump", () => {
  const line = (scrollTop, scrollHeight = 5_000, clientHeight = 700) => lineOf({scrollTop, scrollHeight, clientHeight}, view);
  assert.deepEqual([line(0), line(300), line(2_000), line(4_000), line(4_300)], [100, 400, 400, 400, 700]);
  assert.deepEqual([line(0, 900), line(100, 900), line(200, 900), line(0, 700)], [100, 400, 700, 400]);
  let last = line(0);
  for (let at = 1; at <= 4_300; at += 1) {
    const now = line(at);
    assert.ok(now >= last && now - last <= 1.01, `at ${at}`);
    last = now;
  }
});
