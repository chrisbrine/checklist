import {action, required} from "./owner-dialog.js";
import {supported} from "./desktop-workspace.js";

import {workerCapabilities} from "./agents-capabilities.js";

const providers = ["codex", "claude", "gemini"];
const mac = ["codex_cli", "codex_desktop", "claude_desktop", "codex_mac", "claude_mac", "gemini_mac"];
const cli = ["codex_cli", "claude_cli"];
const container = providers.map(name => name + "_container");
const distinct = list => new Set(list).size === list.length;
const identifier = value => typeof value === "string" && /^[A-Za-z0-9._-]{1,512}$/.test(value);
const uuid = value => /^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(value) && /[1-9a-f]/.test(value);
const exact = (value, keys) => value && Object.keys(value).sort().join(" ") === keys;
const sorted = values => values.every((v, i) => !i || v > values[i - 1]);

export function validateCapabilities(list, legacy = false) {
  if (!Array.isArray(list) || !list.length || !distinct(list) || (list.includes("full") && list.length !== 1)) {
    throw new Error("Choose full access alone or a distinct list of allowed capabilities.");
  }
  if (list[0] === "full" || (legacy && list.every(name => ["read", "write"].includes(name)))) return;
  if (list.some(name => !workerCapabilities.has(name))) throw new Error("Unsupported capability. Native dispatch is unavailable here.");
}

function checkMac(machine, rows) {
  const scopes = rows.map(r => r.binding_scope);
  const providers = [...new Set(scopes.map(s => s.split("_")[0]))].sort();
  const project = rows[0].project_id;
  if (!uuid(project) || !scopes.some(s => s.endsWith("_desktop")) || providers.join() !== machine.providers.join() ||
      rows.some(r => r.project_id !== project || r.permission !== "write" || r.capabilities[0] !== "full")) {
    throw new Error("Pair desktop and Mac providers only for the same approved workspace with full write access.");
  }
}

function checkHost(host, kind) {
  if (!host && kind !== "mac") return;
  if (!exact(host, "computer_id name platform") || !uuid(host.computer_id) ||
      !["macos", "linux", "windows"].includes(host.platform) || (kind === "mac" && host.platform !== "macos") ||
      typeof host.name !== "string" || !host.name.trim() || [...host.name].length > 128 || /\p{Cc}/u.test(host.name)) {
    throw new Error("Check the computer name, platform and identity.");
  }
}

function checkProposal(rows, kind, machine) {
  if (kind === "cli" && (rows.length !== 1 || machine.providers.length !== 1)) throw new Error("Choose one CLI provider and workspace.");
  if (rows.some(r => !exact(r, "binding_scope capabilities id permission project_id root_fingerprint root_ref") || !sorted(r.capabilities))) {
    throw new Error("Use the original workspace and sorted capabilities.");
  }
  checkHost(machine.host, kind);
  if (kind === "mac") checkMac(machine, rows);
}

function validateWorkspace(row, allowed, mode) {
  const scope = row?.binding_scope;
  if (![row?.id, row?.project_id, row?.root_ref, scope].every(identifier) ||
      !/^[0-9a-f]{64}$/.test(row.root_fingerprint) || !["read", "write"].includes(row.permission)) {
    throw new Error("Check each workspace, project, root, fingerprint and permission.");
  }
  if (!allowed.includes(scope.split("_")[0]) || !mode.includes(scope)) {
    throw new Error("Each workspace must match the proposed provider and machine type.");
  }
  validateCapabilities(row.capabilities);
}

function validateProviders(allowed) {
  if (!Array.isArray(allowed) || !allowed.length || !distinct(allowed) || allowed.some(p => !providers.includes(p))) {
    throw new Error("Choose Codex, Claude or Gemini once per provider.");
  }
}

function modeFor(kind, isContainer) {
  return kind === "cli" ? cli : kind === "mac" ? mac : isContainer ? container : [...cli, ...mac];
}

export function validateMachine(machine, kind) {
  const {providers: allowed, workspaces: rows} = machine;
  validateProviders(allowed);
  if (!Array.isArray(rows) || rows.length > 32 || (kind && !rows.length)) throw new Error("Choose between 1 and 32 workspaces.");
  if (!distinct(rows.map(r => r?.id)) || !distinct(rows.map(r => r?.root_ref))) throw new Error("Workspace and root bindings must be unique.");
  const isContainer = kind === "container" || rows.some(row => container.includes(row?.binding_scope));
  if (isContainer && allowed.length !== 1) throw new Error("A container needs exactly one provider.");
  const mode = modeFor(kind, isContainer);
  for (const row of rows) validateWorkspace(row, allowed, mode);
  verifyScope(kind, rows, machine);
  return machine;
}

function verifyScope(kind, rows, machine) {
  if (kind) checkProposal(rows, kind, machine);
  else if (rows.some(r => r.binding_scope.endsWith("_mac"))) checkMac(machine, rows);
}

function exactProposal(input, kind) {
  const {target, machine, purpose} = input ?? {};
  if (purpose !== "machine_enroll" || target?.purpose !== "machine_attestation" ||
      !identifier(target.issuer_id) || !/^[a-f0-9]{64}$/.test(target.fingerprint) || !machine) {
    throw new Error("Use the original machine enrollment proposal.");
  }
  if (!exact(input, "machine purpose target") || !exact(target, "fingerprint issuer_id purpose") ||
      !exact(machine, machine.host ? "host providers workspaces" : "providers workspaces")) {
    throw new Error("Check the proposed issuer and exact grants.");
  }
  validateMachine(machine, kind);
  return {purpose, target, machine};
}

export function approval(kind, title) {
  const native = kind === "mac";
  const fields = native ? [] : [required("proposal", "Machine enrollment proposal", "json")];
  return action(title, "enroll_machine", fields, undefined, {
    inspect: native,
    async next(_, {proposal}) {
      if (native) {
        const reply = await window.checklistDesktop.request("machine_pairing", {});
        if (reply?.verified !== true || reply.channel_verified !== true || reply.workspace_verified !== true) throw new Error("The desktop channel and workspace must be verified.");
        proposal = reply.proposal;
      }
      const args = exactProposal(proposal, kind);
      const {target, machine} = args;
      const hint = [target.issuer_id, target.fingerprint, machine.providers.join(", "),
        machine.all_projects ? "All projects" : "Listed projects only", JSON.stringify(machine.host),
        ...machine.workspaces.map(row => JSON.stringify(row))].filter(Boolean).join(" · ");
      return action("Approve enrollment", "enroll_machine", [], () => args,
        {hint, global: true, http: {}, show: receipt => receipt.result});
    },
  });
}

export function enrollmentForms() {
  const rows = [approval("cli", "Approve CLI machine"), approval("container", "Approve container")];
  if (supported("machine_pairing")) rows.push(approval("mac", "Pair Mac host"));
  return rows;
}
