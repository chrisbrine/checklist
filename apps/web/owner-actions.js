/* Shared write and read boundary. Form drafts, file grants and command receipts live only for this view. */
import {applicationFetch, host} from "./host.js";
import {Lane} from "./loader.js";
import {readPage, writeText} from "./read.js";
import {projectSelector} from "./routes.js";

function fullGrant(row, caps) {
  return row.writable_actions?.includes("*") || (caps?.chrome === "app" && caps.actions?.includes("*"));
}

export function ownerAllowed(app, project) {
  const caps = host().capabilities;
  if (caps?.chrome === "host" || caps?.readOnly || caps?.actions?.length === 0) return false;
  const projects = app.state.projects ?? [];
  if (project) {
    const row = projects.find(p => p.id === project);
    return Boolean(row && fullGrant(row, caps));
  }
  return projects.some(row => fullGrant(row, caps)) || Boolean(!projects.length && (caps?.actions?.includes("*") || app.session?.csrfToken));
}

const endpoints = {
  backup_get: "GET /v1/backups/{backup_id}",
  backup_export: "POST /v1/backups/{backup_id}/export",
  backup_part: "GET /v1/projects/{project_id}/exports/{export_id}/parts/{part_id}?manifest_sha256={manifest_sha256}",
  project_settings_get: "GET /v1/projects/{project_id}/settings",
  upload_reserve: "POST /v1/projects/{project_id}/uploads",
  upload_reissue: "POST /v1/projects/{project_id}/uploads/{upload_id}/reissue",
  upload_commit: "POST /v1/projects/{project_id}/uploads/{upload_id}/commit",
  integration_credential_stage: "POST /v1/integrations/credentials/stage",
  integration_app_flow_start: "POST /v1/integrations/app-flow/start",
  enroll_owner: "POST /v1/auth/owner/enrollments",
  enroll_machine: "POST /v1/auth/machines/enrollments",
  revoke_issuer: "POST /v1/auth/issuers/{id}/revoke",
  approve_key: "POST /v1/auth/issuers/{id}/key-approvals",
  rename_computer: "POST /v1/auth/computers/{computer_id}/rename",
  issuer_grants: "POST /v1/auth/issuers/{issuer_id}/grants",
  revoke_grant: "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
};

export function ownerEndpoint(name, project, params = {}) {
  const route = endpoints[name];
  const path = route.split(" ")[1].replace(/\{(\w+)\}/g, (_, key) => {
    if (key === "project_id") return projectSelector(project);
    const id = params[key];
    if (!id || id === "." || id === ".." || /[\\/?#%\s]/.test(id)) throw new Error("Check the identifier.");
    return encodeURIComponent(id);
  });
  return {path, method: path.includes("/auth/") ? route : name};
}

export async function ownerQuery(app, name, params = {}, lane = new Lane()) {
  return app.run(lane, async signal => {
    const response = name === "project_settings_get"
      ? await host().fetch(ownerEndpoint(name, params.project_id).path, {...applicationFetch, signal})
      : await host().ownerQuery(name, params, signal);
    const result = JSON.parse(await writeText(response, name, signal));
    signal.throwIfAborted();
    if (name === "project_settings_get" && result.data?.id !== params.project_id) throw new Error("The project changed.");
    return result.data;
  });
}

export class OwnerActions {
  #basis = new Map();
  #parts = new Map();

  part(index) {
    if (this.closed) throw new Error("Upload canceled.");
    if (!this.#parts.has(index)) this.#parts.set(index, new OwnerActions(this.app, this.key + ":file:" + index));
    return this.#parts.get(index);
  }
  constructor(app, key, render = () => {}) {
    Object.assign(this, {app, key, render, completed: new Map(), keys: new Set(), lane: new Lane()});
  }

  get locked() {
    return this.completed.size > 0 || [...this.keys].some(key => this.app.writes.unresolved(key));
  }

  close() {
    this.closed = true;
    this.lane.abort();
    for (const key of this.keys) {
      this.app.writes.discard(key);
      this.app.writes.forms.delete(key);
    }
    this.completed.clear();
    this.#basis.clear();
    for (const file of this.#parts.values()) file.close();
    this.#parts.clear();
  }

  canSend(method, projectId, args) {
    const restore = method === "project_archive" && args.archived === false &&
      this.app.state.projects.some(row => row.id === projectId && row.archived) && ownerAllowed(this.app);
    return !this.closed && (restore || ownerAllowed(this.app, projectId));
  }

  async send(method, projectId, args, params, step = method, reservedId) {
    if (!this.canSend(method, projectId, args)) throw new Error("This project is read-only.");
    if (this.completed.has(step)) return this.completed.get(step);
    const {writes} = this.app, key = this.key + ":" + step;
    this.keys.add(key);
    const endpoint = params ? ownerEndpoint(method, projectId, params) : null;
    const render = () => this.render(writes.form(key));
    const receipt = writes.unresolved(key) ? await writes.retry(key, render)
      : await writes.submit(key, endpoint?.method ?? method, projectId, args, render, endpoint?.path, reservedId);
    if (!receipt) throw new Error(writes.forms.get(key)?.message || "The change was interrupted.");
    this.completed.set(step, receipt);
    return receipt;
  }

  async page(path) {
    if (this.locked && this.#basis.has(path)) return this.#basis.get(path);
    const data = await this.app.run(this.lane, async signal => JSON.parse(await readPage(path, signal)).data);
    this.#basis.set(path, data);
    return data;
  }

  readFresh(name, params) {
    return ownerQuery(this.app, name, params, this.lane);
  }

  async readOwner(name, params) {
    // A retry must reach the original command, even if that command already changed the read model.
    const key = JSON.stringify([name, params]);
    if (this.locked && this.#basis.has(key)) return this.#basis.get(key);
    const data = await this.readFresh(name, params);
    this.#basis.set(key, data);
    return data;
  }

  async reissue(projectId, upload) {
    const {upload_id, object_version, sha256} = upload;
    const {path} = ownerEndpoint("upload_reissue", projectId, {upload_id});
    const reservation = this.completed.get("upload_reserve");
    if (!reservation?.command_id || reservation.result.upload_id !== upload_id) throw new Error("The upload reservation changed.");
    const reservation_command_id = reservation.result.reservation_command_id ?? reservation.command_id;
    const args = {reservation_command_id, object_version, sha256};
    return this.app.run(this.lane, async signal => {
      const response = await host().httpWrite({path, projectId, args, signal, commandId: crypto.randomUUID(), csrf: this.app.session.csrfToken});
      return JSON.parse(await writeText(response, path, signal)).data.transfer;
    });
  }

  async put(project, upload, file) {
    if (this.closed || !ownerAllowed(this.app, project)) throw new Error("File upload canceled.");
    if (this.completed.has("put")) return;
    const id = upload.upload_id;
    const transfer = this.attemptedPut ? await this.reissue(project, upload) : upload.transfer;
    const path = ownerEndpoint("upload_reserve", project).path.replace("/projects/", "/web/projects/") + "/" + id;
    if (transfer?.path !== path || transfer.method !== "PUT") throw new Error("The file destination changed.");
    this.attemptedPut = true;
    await this.app.run(this.lane, async signal => {
      const response = await host().uploadBytes({path, uploadToken: transfer.upload_token, body: file,
        contentType: file.type || "application/octet-stream", csrf: this.app.session.csrfToken, signal});
      const result = JSON.parse(await writeText(response, path, signal)).data;
      if (!result?.uploaded || Number(result.bytes) !== file.size) throw new Error("File size could not be confirmed.");
    });
    this.completed.set("put", true);
  }
}
