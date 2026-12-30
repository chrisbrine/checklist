/* Non-loop comparisons use the native media timeline. Scrub every take
 * from the same position, clamping shorter clips at their own end. */
import {el} from "./dom.js";

const videos = card => [...card.querySelectorAll(".main .take-stage video")].filter(node => Number.isFinite(node.duration));
const seconds = value => Number(value.toFixed(2)) + " seconds";

function seek(event) {
  const slider = event.currentTarget;
  for (const node of videos(slider.closest(".card"))) node.currentTime = Math.min(node.duration, slider.valueAsNumber);
  slider.setAttribute("aria-valuetext", seconds(slider.valueAsNumber));
}

export function playhead(shown, layout) {
  if (layout.loops || !shown.main.some(piece => piece.kind === "video")) return null;
  return el("input", {data: {playhead: "true"}, attrs: {type: "range", min: 0, max: 0, value: 0, step: 0.01,
    disabled: true, "aria-label": "Seek in " + shown.label}, on: {input: seek}});
}

function sync(card) {
  const slider = card.querySelector("[data-playhead]");
  if (!slider) return;
  const nodes = videos(card);
  const length = Math.max(0, ...nodes.map(node => node.duration));
  slider.disabled = length === 0;
  slider.max = length;
  if (slider.matches(":active")) return;
  const position = Math.max(0, ...nodes.map(node => node.currentTime));
  slider.value = position;
  slider.setAttribute("aria-valuetext", seconds(position));
}

export function followPlayheads(list) {
  const update = event => {
    const card = event.target.closest?.(".card.still");
    if (card && event.target.tagName === "VIDEO") sync(card);
  };
  for (const event of ["loadedmetadata", "durationchange", "timeupdate", "emptied"]) list.addEventListener(event, update, true);
}

export function restorePlayheads(list) {
  for (const slider of list.querySelectorAll("[data-playhead]")) sync(slider.closest(".card"));
}
