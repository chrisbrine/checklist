import {supported} from "./desktop-workspace.js";
import {button, el, note} from "./dom.js";
import {draftStorageBusy} from "./owner-drafts.js";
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
  if (!supported("desktop_settings")) root.style.setProperty("--text-scale", String(parseInt(scale, 10) / 100));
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
    this.update = update;
    this.auto = result.auto_apply ?? result.data?.auto_apply ?? this.auto;
    if (this.prefs.stream !== update.stream) this.save("stream", update.stream);
    return [update.state.replaceAll("_", " "), update.current_version, update.available_version].filter(Boolean).join(" · ");
  }

  workspaceReady() {
    if (this.lifetime || !this.hooks) return;
    this.lifetime = new AbortController();
    const {signal} = this.lifetime;
    this.touched = new WeakSet();
    this.lastActivity = performance.now();
    const activity = event => {
      this.lastActivity = performance.now();
      if (event.type === "compositionstart") this.composing = true;
      if (event.type === "compositionend") this.composing = false;
      if (["input", "change"].includes(event.type) && !this.dialog?.contains(event.target)) {
        this.touched.add(event.target);
        this.manual = false;
      }
    };
    for (const type of ["input", "change", "pointerdown", "pointermove", "keydown", "wheel", "compositionstart", "compositionend"]) {
      document.addEventListener(type, activity, {signal, capture: true});
    }
    window.addEventListener("pagehide", () => {
      this.lifetime.abort();
      clearTimeout(this.timer);
    }, {once: true});
    void this.hooks.request("place", {place: "update:workspace"}).catch(() => {});
    void this.sync();
  }

  get busy() { return ["checking", "downloading"].includes(this.update?.state); }
  get ready() { return this.update?.state === "ready_to_restart"; }

  clean(hasUnsent) {
    return !this.composing && !draftStorageBusy() && !hasUnsent(this.app.writes.forms, document, this.touched)
      && ![...document.querySelectorAll("dialog[open]")].some(dialog => dialog !== this.dialog);
  }

  get idle() {
    return this.auto && !this.dialog?.open && !this.update?.message && performance.now() - this.lastActivity >= 300000;
  }

  async advance() {
    const available = this.update?.state === "available";
    if (!this.ready && !available) return;
    if (!this.manual && !this.idle) return;
    const {hasUnsent} = await import("./release-reload.js");
    if (!this.manual && !this.idle) return;
    if (!this.clean(hasUnsent)) {
      this.manual = false;
      this.indicator.textContent = "Finish sending or clear changes before restarting.";
      return;
    }
    const restarting = this.ready;
    if (restarting) document.body.inert = true;
    try {
      this.indicator.textContent = await this.check({action: "apply"});
      this.restarting = restarting;
    } finally {
      if (!this.restarting) document.body.inert = false;
    }
  }

  schedule() {
    if (!this.lifetime || this.lifetime.signal.aborted || this.restarting) return;
    clearTimeout(this.timer);
    this.timer = setTimeout(() => void this.sync(), this.busy ? 1000 : 15000);
  }

  show() {
    if (!this.status) return;
    this.status.textContent = [this.indicator.textContent, this.update?.message].filter(Boolean).join(" · ");
    this.channel.value = this.prefs.stream;
    this.channel.disabled = this.busy || this.requesting;
    this.checkButton.disabled = this.channel.disabled || this.ready;
    if (this.install) {
      this.install.disabled = this.requesting || !(this.ready || this.update?.state === "available");
      this.idleBox.checked = this.idleBox.defaultChecked = Boolean(this.auto);
      this.idleBox.disabled = this.requesting;
    }
  }

  async sync(action) {
    if (this.requesting || this.restarting) return;
    this.requesting = true;
    this.show();
    try {
      if (action) this.manual = action.action === "apply";
      if (action?.action === "auto") {
        await this.hooks.request("place", {place: action.enabled ? "update:auto:on" : "update:auto:off"});
      }
      const query = ["auto", "apply"].includes(action?.action) ? undefined : action;
      this.indicator.textContent = await this.check(query);
      if (this.update?.state === "error") this.manual = false;
      await this.advance();
    } catch {
      this.manual = false;
      this.indicator.textContent = "Update status unavailable";
    } finally {
      this.requesting = false;
      this.show();
      this.schedule();
    }
  }

  open() {
    const {body, dialog} = modal(this.app, "Appearance and updates");
    this.dialog = dialog;
    this.status = note(this.indicator.textContent, "hint");
    const channel = select("Update stream", streams, this.prefs.stream,
      stream => void this.sync({action: "switch_stream", stream}));
    this.channel = channel.querySelector("select");
    this.checkButton = button("Check for updates", () => void this.sync({action: "check"}));
    body.append(select("Theme", options.theme, this.prefs.theme, value => this.save("theme", value)),
      supported("desktop_settings") ? note("Change text size in Desktop settings.", "hint") :
        select("Text size", options.scale, this.prefs.scale, value => this.save("scale", value)),
      el("h3", {text: "Updates"}), this.status, channel, this.checkButton);
    if (this.hooks) {
      this.install = button("Update & restart", () => void this.sync({action: "apply"}));
      this.idleBox = el("input", {attrs: {type: "checkbox"}, on: {
        change: () => void this.sync({action: "auto", enabled: this.idleBox.checked}),
      }});
      body.append(this.install, el("label", {className: "owner-check"}, this.idleBox,
        "Update automatically after five idle minutes when there are no unsent changes"));
    } else body.append(note("The site updates when a release is published. Your stream preference stays on this device.", "small quiet"));
    this.show();
    void this.sync();
  }
}
