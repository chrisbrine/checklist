import {button, el, note} from "./dom.js";
import {host} from "./host.js";
import {modal} from "./owner-dialog.js";
import {invalidateLayoutCache} from "./web-helpers.js";

export const streams = ["testing", "nightly"];
const options = {theme: ["system", "light", "dark"], scale: ["90%", "100%", "110%", "125%", "150%"], stream: streams};
const key = "checklist.appearance.v1";

export function preferences(saved = {}) {
  const result = {theme: "system", scale: "100%", stream: "testing"};
  for (const name of Object.keys(result)) if (options[name].includes(saved?.[name])) result[name] = saved[name];
  return result;
}

function apply({theme, scale}) {
  const root = document.documentElement;
  root.dataset.theme = theme;
  root.style.setProperty("--text-scale", String(parseInt(scale, 10) / 100));
  invalidateLayoutCache();
  window.dispatchEvent(new Event("resize"));
}

function select(label, values, initial, change) {
  const input = el("select", {on: {change: () => change(input.value)}},
    ...values.map(value => el("option", {text: value, attrs: {value}})));
  input.value = initial;
  return el("label", {className: "owner-field"}, label, input);
}

export class Updates {
  constructor(app, release) {
    this.app = app;
    this.release = release;
    let saved;
    try { saved = JSON.parse(window.localStorage.getItem(key)); } catch {}
    this.prefs = preferences(saved);
    apply(this.prefs);
    this.indicator = button("Updates", () => this.open(), {className: "quiet-button"});
  }

  save(field, value) {
    this.prefs = preferences({...this.prefs, [field]: value});
    try { window.localStorage.setItem(key, JSON.stringify(this.prefs)); } catch {}
    if (field !== "stream") apply(this.prefs);
  }

  get hooks() {
    const names = host().capabilities?.requests ?? window.__checklistHost?.capabilities;
    return names?.includes("host_update_status") && window.__checklistHost;
  }

  async check(action) {
    const hooks = this.hooks;
    if (!hooks) {
      if (action?.stream) this.save("stream", action.stream);
      if (action?.action === "check") await this.release.look(true);
      return this.release.isShown ? "Reload available" : "Web release";
    }
    const result = await (action ? hooks.request("host_update_action", {action: JSON.stringify(action)})
      : hooks.request("host_update_status"));
    const update = result.update ?? result.data?.update;
    if (!streams.includes(update?.stream)) throw new Error("Unknown update stream");
    this.save("stream", update.stream);
    return [update.state.replaceAll("_", " "), update.current_version, update.available_version].filter(Boolean).join(" · ");
  }

  async sync(action) {
    try { this.indicator.textContent = await this.check(action); }
    catch { this.indicator.textContent = "Update status unavailable"; }
    if (this.status) this.status.textContent = this.indicator.textContent;
  }

  open() {
    const {body} = modal(this.app, "Appearance and updates");
    this.status = note(this.indicator.textContent, "hint");
    body.append(select("Theme", options.theme, this.prefs.theme, value => this.save("theme", value)),
      select("Text size", options.scale, this.prefs.scale, value => this.save("scale", value)),
      el("h3", {text: "Updates"}), this.status,
      select("Update stream", streams, this.prefs.stream, stream => void this.sync({action: "switch_stream", stream})),
      button("Check for updates", () => void this.sync({action: "check"})));
    if (this.hooks) body.append(button("Apply update", () => void this.sync({action: "apply"})));
    else body.append(note("The site updates when a release is published. Your stream preference stays on this device.", "small quiet"));
    void this.sync();
  }
}
