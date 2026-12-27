import {scopedKey} from "./routes.js";
import {browserDesktopNotice, composer, plainTicketNoteArgs} from "./write-view.js";

/** Owner operations stay bound to the selection that started them. */
export class DetailActions {
  constructor(pane, repaint) {
    this.pane = pane;
    this.app = pane.app;
    this.repaint = repaint;
  }

  formContext() {
    const {writes} = this.app;
    return {writes, render: this.repaint, retry: key => this.#commit(key, render => writes.retry(key, render))};
  }

  /** Submit one owner command for the open selection, announce its outcome and re-read what it changed. */
  #write(key, method, args) {
    return this.#commit(key, render => this.app.writes.submit(key, method, this.pane.view.project, args, render));
  }

  /** Run `send(render)` for form `key`, announce its outcome and re-read what a confirmed write changed. */
  async #commit(key, send) {
    const view = this.pane.view;
    const writes = this.app.writes;
    const receipt = await send(() => { if (this.pane.view === view) this.repaint(); });
    const message = writes.form(key).message;
    if (message) this.app.notify(message);
    if (receipt && this.pane.view === view) await Promise.allSettled([this.pane.load("passive")]);
    return receipt;
  }

  noteComposer() {
    const {kind, project, id} = this.pane.view ?? {};
    if (kind !== "ticket" || this.pane.host?.hasStrip || !this.app.writes.allowed(project, "message_send")) return null;
    const key = `note:${scopedKey(project, id)}`;
    return composer({
      key,
      label: "Owner note",
      action: "Post note",
      writes: this.app.writes,
      render: () => this.repaint(),
      retry: formKey => this.#commit(formKey, render => this.app.writes.retry(formKey, render)),
      desktopNote: browserDesktopNotice,
      send: body => this.#write(key, "message_send", plainTicketNoteArgs(id, body)),
    });
  }

  messageComposer() {
    const {project, id} = this.pane.view;
    if (!this.app.writes.allowed(project, "message_send")) return null;
    const key = `message:${scopedKey(project, id)}`;
    return composer({key, label: "Message to this agent", action: "Send message", writes: this.app.writes,
      render: () => this.repaint(),
      send: body => this.#write(key, "message_send", {recipient: {kind: "session", session_id: id}, body})});
  }

  /** Context for the shared Notes panel (ticket or Triage): desktop intents or browser plain-note composer. */
  notesPanelContext(parentKind = "ticket") {
    const {project, id} = this.pane.view ?? {};
    const host = this.pane.host ?? null;
    return {
      projectId: project, parentId: id, parentKind, host,
      composer: () => (parentKind === "ticket" ? this.noteComposer() : null),
      onCorrectNote: messageId => void host?.ask("note_correct", {project_id: project, message_id: messageId}).catch(() => {}),
      onCopyNoteSource: messageId => void host?.ask("copy_text", {project_id: project, message_id: messageId, part: "source"}).catch(() => {}),
      onHandOut: handle => void host?.ask("hand_out", {project_id: project, handle}).catch(() => {}),
    };
  }

  /** Context for the shared Files panel: desktop hand-out/manage/restore intents only. */
  filesPanelContext() {
    const {project, id} = this.pane.view ?? {};
    const host = this.pane.host ?? null;
    return {
      projectId: project, taskId: id, host,
      onHandOut: handle => void host?.ask("hand_out", {project_id: project, handle}).catch(() => {}),
      onManageFile: handle => void host?.ask("file_manage", {project_id: project, task_id: id, handle}).catch(() => {}),
      onRestoreFile: handle => void host?.ask("file_manage", {project_id: project, task_id: id, handle}).catch(() => {}),
    };
  }
}
