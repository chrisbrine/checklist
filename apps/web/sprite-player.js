import {button, el} from "./dom.js";

function dimension(name, max, value = 1) {
  return el("input", {attrs: {type: "number", min: 1, max, value, "aria-label": name}});
}

function valid(input) {
  return input.checkValidity() && Number.isInteger(input.valueAsNumber);
}

function paint(canvas, image, x, y, frame) {
  const w = image.naturalWidth / x, h = image.naturalHeight / y;
  const scale = Math.min(1, 2048 / Math.max(w, h));
  canvas.width = Math.max(1, Math.round(w * scale));
  canvas.height = Math.max(1, Math.round(h * scale));
  const ctx = canvas.getContext("2d");
  ctx.imageSmoothingEnabled = false;
  ctx.drawImage(image, frame % x * w, Math.floor(frame / x) * h, w, h, 0, 0, canvas.width, canvas.height);
}

/** A sheet is opt-in. A strip of square tiles gives an initial guess, never inspection credit. */
export function spriteControls(image, signal) {
  const columns = dimension("Columns", 128), rows = dimension("Rows", 128), fps = dimension("Frames per second", 60, 8);
  const range = el("input", {attrs: {type: "range", min: 1, max: 1, value: 1, "aria-label": "Frame"}});
  const counter = el("output");
  const canvas = el("canvas", {className: "stage-media", attrs: {role: "img", "aria-label": image.alt, hidden: true}});
  const play = button("Play", () => toggle());
  const controls = el("details", {}, el("summary", {text: "Sprite sheet"}),
    el("div", {className: "owner-strip"}, el("label", {}, "Columns ", columns), el("label", {}, "Rows ", rows),
      el("label", {}, "Frames/sec ", fps)), el("div", {className: "owner-strip"}, play, range, counter));
  let timer;
  function pause() {
    clearInterval(timer);
    timer = null;
    play.textContent = "Play";
  }
  function show() {
    const x = columns.valueAsNumber, y = rows.valueAsNumber;
    const ready = controls.open && image.naturalWidth && [columns, rows, fps].every(valid) &&
      image.naturalWidth % x === 0 && image.naturalHeight % y === 0;
    image.hidden = Boolean(ready);
    canvas.hidden = !ready;
    if (!ready) {
      play.disabled = range.disabled = true;
      counter.textContent = "Choose a grid that fits this image.";
      return;
    }
    range.max = String(x * y);
    play.disabled = range.disabled = x * y === 1;
    counter.textContent = range.value + " of " + range.max;
    paint(canvas, image, x, y, range.valueAsNumber - 1);
  }
  function toggle() {
    if (timer) return pause();
    play.textContent = "Pause";
    timer = setInterval(() => {
      if (!controls.isConnected || document.hidden) return pause();
      range.value = String(range.valueAsNumber % Number(range.max) + 1);
      show();
    }, 1000 / fps.valueAsNumber);
  }
  function ready() {
    const ratio = image.naturalWidth / image.naturalHeight;
    if (Number.isInteger(ratio) && ratio <= 128) columns.value = ratio;
    if (Number.isInteger(1 / ratio) && 1 / ratio <= 128) rows.value = 1 / ratio;
    image.after(canvas);
    show();
  }
  controls.addEventListener("toggle", () => { pause(); show(); });
  controls.addEventListener("input", () => { pause(); show(); });
  signal.addEventListener("abort", pause, {once: true});
  image.addEventListener("load", ready, {once: true, signal});
  image.addEventListener("error", () => { pause(); controls.remove(); canvas.remove(); }, {once: true, signal});
  return controls;
}
