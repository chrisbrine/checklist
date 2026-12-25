import assert from "node:assert/strict";
import {after, before, beforeEach, test} from "node:test";
import {wait} from "./testing/browser.js";
import {TakePage, earlier, review, skip} from "./testing/take-page.js";
import {clip, row} from "./testing/take-server.js";

/* CL-825: the Media review page in a real browser, with clips like the waiting ones. The tests look at the drawn frames. */
const sheet = {name: "sheet.png", reference: {place: 1, label: "Model sheet"}};
const rates = [8, 30, 48, 50, 60, 120], made = rate => `rate-${rate}.mp4`;
let page, tab, server, clips;

before(async () => {
  if (skip) return;
  page = await TakePage.start(Object.fromEntries(rates.map(rate => [made(rate), clip({rate, seconds: 2})])));
  ({tab, server, clips} = page);
});
after(() => page?.stop());
beforeEach(() => page?.calm());

const open = (...options) => page.open(...options), playing = count => page.playing(count), watch = (...options) => page.watch(...options);
const texts = selector => page.texts(selector), press = (...options) => page.press(...options), judged = (...options) => page.judged(...options);

test("each take in view draws its moving frames by itself, muted, in a loop and at 8 frames per second", {skip}, async t => {
  const script = 'globalThis.loads = 0; document.addEventListener("loadstart", () => { globalThis.loads += 1; }, true)';
  await open([row("1", [{name: "take.mp4"}], clips, {review}), row("2", [{name: "earlier.mp4"}], clips, {review})], {height: 1500, script});
  await playing(2);
  // What needs no clock comes first.
  assert.equal(new Set((await watch(3_300, [0])).map(([, [frame]]) => frame)).size, 8, "the take does not move through its eight frames");
  const [first, second] = await tab.run(() => globalThis.videos().map(video => ({...globalThis.frameOf(video), muted: video.muted, loop: video.loop})));
  assert.ok(first.isBar && second.isBar && first.shade < 90 && second.shade > 90, "each card shows its own file");
  assert.ok(first.muted && first.loop);
  const box = await tab.run(() => { const {x, y, width, height} = globalThis.videos()[0].getBoundingClientRect(); return {x, y, width, height}; });
  const pictures = new Set();
  for (let count = 0; count < 12 && pictures.size < 3; count += 1) { pictures.add((await tab.picture(box)).toString("base64")); await wait(180); }
  assert.equal(pictures.size, 3, "the painted page changes");
  assert.equal(await tab.run(() => document.querySelectorAll("dialog").length), 0);
  assert.deepEqual(tab.problems, []);
  assert.deepEqual([server.state.media.length, await tab.run(() => globalThis.loads)], [2, 2], "a loop needs no other request, and does not load the clip again from memory");
  await judged(t, async () => {
    const seen = await watch(3_300, [0]);
    assert.ok(seen.length >= 24, `too few pictures: ${JSON.stringify(seen)}`);
    for (const [place, [, [frame]]] of seen.entries()) if (place) assert.equal(frame, (seen[place - 1][1][0] + 1) % 8, JSON.stringify(seen));
    const starts = seen.filter(([, [frame]]) => frame === 0).map(([time]) => time);
    assert.ok(Math.abs((starts.at(-1) - starts[0]) / (starts.length - 1) - 1000) < 100, `one loop lasts one second: ${starts}`);
  });
});

test("the earlier take stands beside the new one at the same size and starts together with it", {skip}, async t => {
  server.state.delay = 350; // The second clip arrives almost three frames after the first one.
  await open([row("1", [earlier, sheet, {name: "take.mp4"}], clips, {review})]);
  await playing(2);
  assert.deepEqual(await texts(".take-label"), ["New take", "Earlier take"]);
  assert.match((await texts(".take-card"))[0], /More in the details: sheet\.png/);
  const sizes = await tab.run(() => globalThis.videos().map(video => [video.clientWidth, video.clientHeight, video.getBoundingClientRect().top]));
  assert.deepEqual(sizes[0], sizes[1]);
  assert.ok(sizes[0][0] >= 300, `${sizes}`);
  await judged(t, async () => {
    // Each look opens the page again. Play would start the clips together and hide that they did not start so.
    await open(server.state.rows);
    await playing(2);
    await wait(500);
    const apart = (await watch(3_000, [0, 1])).map(([time, [a, b]]) => [time, Math.min((a - b + 8) % 8, (b - a + 8) % 8)]);
    assert.ok(apart.every(([, frames]) => frames <= 1), `the clips run apart: ${JSON.stringify(apart)}`);
  });
});

test("without an earlier take the first picture stands beside it, and with nothing to compare the take stands alone", {skip}, async () => {
  await open([row("1", [sheet, {name: "take.mp4"}], clips, {review}), row("2", [{name: "take.mp4"}], clips, {review})], {height: 1500});
  await playing(2);
  assert.deepEqual(await texts(".take-label"), ["New take", "Model sheet", "Take"]);
  const [picture, video] = await tab.until("the drawn picture", () => {
    const image = document.querySelector(".take-card img");
    return image?.complete && image.naturalWidth ? [image, globalThis.videos()[0]].map(node => [node.clientWidth, node.clientHeight]) : null;
  });
  assert.deepEqual(picture, video);
});

test("a clip plays at the rate that the item states", {skip}, async t => {
  await open([row("1", [{name: "take.mp4"}, earlier], clips, {review: {frame_rate: 4, suggestion: null}})]);
  await tab.until("the stated rate", () => globalThis.videos().every(video => Math.abs(video.playbackRate - 0.5) < 0.02));
  await judged(t, async () => {
    const starts = (await watch(5_000, [0])).filter(([, [frame]]) => frame === 0).map(([time]) => time);
    assert.ok(starts.length >= 2 && Math.abs(starts.at(-1) - starts.at(-2) - 2000) < 200, `one loop lasts two seconds: ${starts}`);
  });
});

test("fast clips play at the stated rate too, and a clip at its own rate is left alone", {skip}, async () => {
  const wanted = [[30, 30], [48, 48], [50, 50], [60, 60], [60, 30], [30, 60], [60, 23.976023976023978], [120, 60]];
  await open(wanted.map(([own, stated], place) => row(String(place + 1), [{name: made(own)}], clips, {review: {frame_rate: stated, suggestion: null}})), {height: 5000});
  for (let visit = 0; visit < 3; visit += 1) {
    await playing(wanted.length);
    await tab.until("the stated speeds", pairs => globalThis.videos().every((video, place) => Math.abs(video.playbackRate * pairs[place][0] / pairs[place][1] - 1) < 0.02), wanted);
    await wait(1_500);
    const paces = await tab.run(() => globalThis.videos().map(video => video.playbackRate));
    for (const [place, [own, stated]] of wanted.entries()) assert.ok(Math.abs(paces[place] * own / stated - 1) < 0.02, `${own} pictures a second, ${stated} stated: ${paces}`);
    await open(server.state.rows, {height: 5000});
  }
});

test("pictures that the page misses while a clip starts again do not change its speed", {skip}, async () => {
  // The page sees the first picture of a clip, and the next one only a second into its second round.
  const script = `const ask = HTMLVideoElement.prototype.requestVideoFrameCallback;
    HTMLVideoElement.prototype.requestVideoFrameCallback = function (look) {
      this.looks = (this.looks ?? 0) + 1;
      this.isMeasured = false;
      const next = () => ask.call(this, (...seen) => { this.isMeasured = true; look(...seen); });
      let isLate = false;
      const later = () => {
        isLate ||= this.currentTime > 1.5;
        if (isLate && this.currentTime > 1 && this.currentTime < 1.5) next(); else setTimeout(later, 20);
      };
      if (this.looks === 2) later(); else next();
    }`;
  await open(["1", "2", "3", "4"].map(id => row(id, [{name: made(8)}], clips, {review})), {height: 3000, script});
  await tab.until("four measured clips", () => globalThis.videos().length === 4 && globalThis.videos().every(video => video.looks > 2 && video.isMeasured));
  assert.deepEqual(await tab.run(() => globalThis.videos().map(video => video.playbackRate)), [1, 1, 1, 1]);
});

test("a picture that a busy browser counts twice does not leave a clip at a wrong speed", {skip}, async () => {
  const script = `const ask = HTMLVideoElement.prototype.requestVideoFrameCallback;
    HTMLVideoElement.prototype.requestVideoFrameCallback = function (look) {
      return ask.call(this, (now, seen) => {
        this.looks = (this.looks ?? 0) + 1;
        look(now, {mediaTime: seen.mediaTime, presentedFrames: seen.presentedFrames + (this.looks >= 4 ? 1 : 0)});
      });
    }`;
  await open(["1", "2"].map(id => row(id, [{name: made(8)}], clips, {review})), {height: 1500, script});
  // The first measurement of eight pictures has the extra one, and gives about half of the speed.
  await tab.until("two measurements", () => globalThis.videos().length === 2 && globalThis.videos().every(video => video.looks >= 20 && Math.abs(video.playbackRate - 1) < 0.001));
});

test("Play and a return into view start two clips again together, and a refresh does not start them again", {skip}, async t => {
  await open([row("1", [{name: "take.mp4"}, earlier], clips, {review}), row("2", [{name: made(30)}], clips, {review: {frame_rate: null, suggestion: null}})], {height: 1500});
  await playing(3);
  // From the middle of a two second clip on, a refresh that starts it again shows an earlier picture. A look that took too long does not count.
  const [before, now] = await tab.until("a refresh in the middle of the clip", async () => {
    const clip = globalThis.videos()[2], card = document.querySelector(".take-card"), soon = () => new Promise(done => requestAnimationFrame(done));
    while (clip.currentTime < 0.8 || clip.currentTime > 1) await soon();
    const at = clip.currentTime, start = performance.now();
    document.getElementById("refresh").click();
    while (document.querySelector(".take-card") === card && performance.now() - start < 3_000) await soon();
    await soon();
    return performance.now() - start < 700 ? [at, clip.currentTime] : null;
  });
  assert.ok(now >= before, `the refresh moved the clip from ${before} to ${now}`);
  const apart = () => tab.run(() => { const [a, b] = globalThis.videos().map(video => video.currentTime), gap = Math.abs(a - b); return Math.min(gap, 1 - gap); });
  const together = async name => {
    await wait(400);
    const gap = await apart();
    assert.ok(gap < 0.09, `${name} ${gap} s apart`);
  };
  if (!await judged(t, async () => {
    await tab.run(() => { globalThis.videos()[1].currentTime = 0.5; });
    await press(".take-card button", "Pause");
    await press(".take-card button", "Play");
    await together("after Play");
  })) return;
  await judged(t, async () => {
    await tab.run(() => { globalThis.videos()[1].currentTime = 0.5; document.querySelector(".take-stage").style.display = "none"; });
    await playing(1);
    await tab.run(() => { document.querySelector(".take-stage").style.display = ""; });
    await playing(3);
    await together("back in view");
  });
});

test("takes out of view neither load nor play, one loads at a time, and a refresh keeps them and the place", {skip}, async () => {
  server.state.delay = 60;
  await open(Array.from({length: 9}, (_, place) => row(String(place + 1), [{name: "take.mp4"}, earlier], clips, {review})));
  await tab.until("the takes in view", () => globalThis.videos().slice(0, 2).every(video => !video.paused && video.currentTime > 0));
  await wait(600);
  assert.ok(server.state.media.length < 8, `only takes in view load: ${server.state.media}`);
  assert.equal(server.state.most, 1);
  const states = () => tab.run(() => globalThis.videos().map(video => !video.paused));
  assert.deepEqual((await states()).slice(-6), Array(6).fill(false));
  await tab.run(() => { const pane = document.getElementById("main"); pane.scrollTop = pane.scrollHeight; });
  await tab.until("the last take", () => globalThis.videos().slice(-2).every(video => !video.paused && video.currentTime > 0));
  assert.deepEqual((await states()).slice(0, 4), Array(4).fill(false), "a take that left the view stands still");
  const before = await tab.run(() => { globalThis.kept = globalThis.videos(); globalThis.pauses = 0; globalThis.kept.at(-1).addEventListener("pause", () => { globalThis.pauses += 1; });
    return document.getElementById("main").scrollTop; });
  const requests = server.state.media.length;
  server.state.rows = server.state.rows.map(item => ({...item, title: `${item.title} again`}));
  await press("#refresh", "Refresh");
  await tab.until("the new titles", () => document.querySelector(".take-card .title")?.textContent.endsWith("again"));
  await wait(300);
  const kept = await tab.run(() => ({same: globalThis.videos().every((video, place) => video === globalThis.kept[place]), top: document.getElementById("main").scrollTop,
    runs: !globalThis.videos().at(-1).paused, pauses: globalThis.pauses}));
  assert.deepEqual(kept, {same: true, top: before, runs: true, pauses: 0});
  assert.equal(server.state.media.length, requests, "a refresh loads no clip again");
  assert.deepEqual(tab.problems, []);
});

test("a take that left the view before its turn does not load", {skip}, async () => {
  server.state.delay = 400;
  await open(Array.from({length: 9}, (_, place) => row(String(place + 1), [{name: "take.mp4"}, earlier], clips, {review})));
  await tab.until("the first load", () => globalThis.videos()[0].getAttribute("src"));
  await tab.run(() => { const pane = document.getElementById("main"); pane.scrollTop = pane.scrollHeight; });
  await tab.until("the last take", () => globalThis.videos().slice(-2).every(video => !video.paused && video.currentTime > 0));
  assert.deepEqual(server.state.media.filter(id => /^[1-4]-/.test(id)), ["1-0"], "the rest of the first cards waits for the owner to come back");
});

test("a take that does not load says why, and Retry plays it", {skip}, async () => {
  server.state.refuse = id => ({"1-0": 503, "3-0": "drop", "5-0": 429})[id];
  const rows = ["take.mp4", "damaged.mp4", "take.mp4", "text.mp4", "sheet.png", "broken.png"].map((name, place) => row(String(place + 1), [{name}], clips, {review}));
  await open(rows, {height: 3600, patience: {again: [60_000]}});
  await tab.until("the reasons that no other try can change", () => document.querySelectorAll(".take-fault").length === 3);
  await tab.until("the files that wait", () => [...document.querySelectorAll(".take-status")].filter(node => node.textContent === "Waiting for the server…").length === 3);
  await open(rows, {height: 4200, patience: {again: [30, 60]}});
  await tab.until("the reasons", () => document.querySelectorAll(".take-fault").length === 6);
  const [refused, damaged, dropped, unknown, picture, broken] = await texts(".take-fault");
  assert.equal(refused, "The server did not send this take.RetryDownload");
  assert.equal(damaged, "This browser cannot decode the file. It may be damaged.Download", "another try cannot help");
  assert.equal(dropped, refused);
  assert.equal(unknown, "This browser cannot play the format of this file.RetryDownload");
  assert.equal(picture, "The server did not send this picture.RetryDownload");
  assert.equal(broken, "This picture is damaged, or this browser does not know its format.Download");
  assert.equal(await tab.run(() => document.querySelectorAll(".take-card :is(video, img)").length), 0, "no still box stands there");
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll(".take-stage figcaption button")].filter(node => node.checkVisibility()).length), 0, "nothing to pause");
  const asked = id => server.state.media.filter(one => one === id).length;
  assert.deepEqual(rows.map((_, place) => asked(`${place + 1}-0`)), [3, 1, 3, 1, 3, 1], "only a refused or broken answer is asked for again, and not without end");
  assert.ok(server.state.probes > 0, "the page checked its session");
  server.state.refuse = () => null;
  await tab.run(() => { [...document.querySelectorAll(".take-card:nth-child(5) .take-fault button")].find(node => node.textContent === "Retry").focus(); });
  for (const type of ["keyDown", "keyUp"]) await tab.send("Input.dispatchKeyEvent", {type, key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: type === "keyDown" ? "\r" : ""});
  await tab.until("the picture", () => document.querySelector(".take-card img")?.naturalWidth === 512);
  assert.ok(await tab.run(() => document.activeElement.matches(".take-card:nth-child(5) .take-screen")), "the focus stays in the place that loads again");
  for (let count = 1; count < 3; count += 1) {
    await press(".take-fault button", "Retry");
    await playing(count);
  }
});

test("a take that the page cannot draw says so in its own place beside the earlier take", {skip}, async () => {
  await open([row("1", [earlier, {name: "take.mov"}], clips, {review}), row("2", [{name: "voice.wav"}, earlier], clips, {review}), row("3", [earlier], clips, {review}),
    row("4", [{name: "one.mkv", candidate: 1}, {name: "take.mp4", candidate: 2}], clips, {review}),
    row("5", [{name: "take.mp4"}, {...earlier, name: "earlier.mov"}, sheet], clips, {review})], {height: 3600});
  await playing(5);
  const cards = await tab.run(() => [...document.querySelectorAll(".take-card")].map(card => [...card.querySelectorAll("figure")].map(figure =>
    [figure.querySelector(".take-label").textContent, figure.querySelector(".take-fault p")?.textContent ?? "plays"])));
  const unknown = "This browser does not show files of this format. Download it, or look at it in the Mac app.";
  assert.deepEqual(cards, [[["New take", unknown], ["Earlier take", "plays"]], [["New take", "A sound has no picture. Open the details to listen to it."], ["Earlier take", "plays"]],
    [["New take", "This item came without a separate file of the new take."], ["Earlier take", "plays"]], [["Candidate 1", unknown], ["Candidate 2", "plays"]],
    [["New take", "plays"], ["Earlier take", unknown]]]);
  const [first, second] = await tab.run(() => [...document.querySelectorAll(".take-card figure .take-screen")].map(node => [node.clientWidth, node.clientHeight]));
  assert.deepEqual(first, second);
  assert.equal(server.state.media.length, 5, "the page does not ask for a file that it cannot show");
  await open(server.state.rows, {width: 320, height: 3000});
  const cut = await tab.run(() => [...document.querySelectorAll(".take-fault")].filter(node => node.offsetHeight > node.parentNode.clientHeight || node.offsetWidth > node.parentNode.clientWidth).length);
  assert.equal(cut, 0, "a narrow place grows with its reason");
  assert.deepEqual(tab.problems, []);
});

test("the suggestion stands there as plain text and as advice", {skip}, async () => {
  const note = "<img src=x onerror=\"document.title='broken'\"> The hands <b>stop</b> at the waist.\nSecond line.";
  await open([row("1", [{name: "take.mp4"}], clips, {review: {frame_rate: 8, suggestion: {disposition: "needs_look", note, source: "check"}}})]);
  await playing(1);
  assert.deepEqual(await texts(".take-note"), [note]);
  assert.match((await texts(".take-advice"))[0], /Suggested: Needs look From checks by the agent that prepared this round\. This is advice, not a decision\./);
  assert.equal(await tab.run(() => document.querySelectorAll(".take-advice img, .take-advice b").length), 0);
  assert.notEqual(await tab.run(() => document.title), "broken");
  assert.match((await texts("#list > .hint"))[0], /To decide, open Media review in the Checklist Mac app/);
});

test("the owner can stop one take or all, and with reduced motion they wait for Play", {skip}, async () => {
  const rows = [row("1", [{name: "take.mp4"}], clips, {review}), row("2", [{name: "take.mp4"}], clips, {review})];
  await open(rows, {height: 1500});
  await playing(2);
  await press(".take-card button", "Pause");
  await playing(1);
  await press("#toolbar button", "Pause all takes");
  await playing(0);
  const still = await watch(700, [0, 1]);
  assert.equal(still.length, 1, "a paused take does not move");
  await press("#toolbar button", "Play all takes");
  await playing(2);
  await open(rows, {height: 1500, reducedMotion: true});
  await tab.until("two first frames", () => globalThis.videos().every(video => video.readyState >= 2));
  assert.equal(await tab.run(() => globalThis.videos().filter(video => !video.paused).length), 0);
  await press(".take-card button", "Play");
  await playing(1);
});

test("each Pause names its take, and a browser that refuses to start videos is named on both clips", {skip}, async () => {
  const names = () => tab.run(() => [...document.querySelectorAll(".take-stage figcaption button")].map(node => node.getAttribute("aria-label")));
  const rows = [row("1", [{name: "take.mp4"}, earlier], clips, {review}), row("2", [{name: "take.mp4"}], clips, {review})];
  await open(rows, {height: 1500});
  await playing(3);
  assert.deepEqual(await names(), ["Pause Take 1", "Pause Take 2"]);
  const script = `const play = HTMLMediaElement.prototype.play; globalThis.isStrict = true;
    HTMLMediaElement.prototype.play = function() { return globalThis.isStrict ? Promise.reject(new DOMException("no", "NotAllowedError")) : play.call(this); }`;
  await open(rows, {height: 1500, script});
  const words = "This browser does not start videos by itself. Press Play.";
  await tab.until("the words", wanted => [...document.querySelectorAll(".take-status")].filter(node => !node.hidden && node.textContent === wanted).length === 3, words);
  assert.deepEqual(await names(), ["Play Take 1", "Play Take 2"]);
  await tab.run(() => { globalThis.isStrict = false; });
  await press(".take-card button", "Play");
  await playing(2);
  const said = count => tab.until(`${count} words in the first card`, wanted => [...document.querySelectorAll(".take-card:first-child .take-status")].filter(node => !node.hidden).length === wanted, count);
  await said(0);
  // Refused once more, now that both clips are there.
  await tab.run(() => { globalThis.isStrict = true; });
  for (const word of ["Pause", "Play"]) await press(".take-card button", word);
  await said(2);
  assert.deepEqual(await names(), ["Play Take 1", "Play Take 2"]);
});

test("leaving the page lets the bytes go", {skip}, async () => {
  await open([row("1", [{name: "take.mp4"}, earlier], clips, {review})]);
  await playing(2);
  await tab.run(() => { globalThis.kept = globalThis.videos(); });
  await press("#workspace-nav button", "Needs You");
  await tab.until("no clip", () => globalThis.kept.every(video => !video.isConnected && !video.getAttribute("src") && video.readyState === 0));
});

test("when the session ends, the clips go and no other one loads", {skip}, async () => {
  server.state.delay = 300;
  await open(Array.from({length: 3}, (_, place) => row(String(place + 1), [{name: "take.mp4"}, earlier], clips, {review})), {height: 2200});
  await playing(1);
  await tab.run(() => { globalThis.kept = globalThis.videos(); });
  server.state.isSignedOut = true;
  await press("#refresh", "Refresh");
  await tab.until("no clip", () => !globalThis.videos().length && globalThis.kept.every(video => !video.getAttribute("src")));
  const asked = server.state.media.length;
  await wait(1_000);
  assert.ok(asked < 5, "clips still waited for their turn");
  assert.equal(server.state.media.length, asked);
  assert.equal(await tab.run(() => globalThis.kept.filter(video => video.getAttribute("src")).length), 0);
});

test("a hidden tab stops its takes and starts them again", {skip}, async () => {
  await open([row("1", [{name: "take.mp4"}, earlier], clips, {review})]);
  await playing(2);
  const hide = on => tab.run(value => { Object.defineProperty(document, "hidden", {value, configurable: true}); document.dispatchEvent(new Event("visibilitychange")); }, on);
  await hide(true);
  assert.deepEqual(await tab.run(() => globalThis.videos().map(video => video.paused)), [true, true]);
  await hide(false);
  await playing(2);
});

test("a server that names no references still shows the files under their names", {skip}, async () => {
  const old = row("1", [{name: "earlier.mp4"}, {name: "take.mp4"}, {name: "sheet.png"}], clips);
  for (const file of old.originals) { delete file.candidate; delete file.reference; }
  await open([old]);
  await playing(2);
  assert.deepEqual(await texts(".take-label"), ["earlier.mp4", "take.mp4"]);
  assert.deepEqual(await texts(".take-advice"), []);
  assert.deepEqual(tab.problems, []);
});
