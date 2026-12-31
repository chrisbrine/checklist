import {managedPicker} from "./ticket-attachments.js";
import {el, note} from "./dom.js";
import {captureFiles} from "./owner-capture.js";
import {field} from "./owner-dialog.js";
import {upload} from "./owner-uploads.js";
import {hexDigest, textEncoder} from "./web-helpers.js";

export const audienceField = field("audience", "To", [
  ["", "Ticket participants"], ["holder", "Current handler"], ["orchestrator", "Triage orchestrator"],
]);

function mediaKind(type) {
  const kind = type.split("/")[0];
  if (["image", "audio", "video", "text"].includes(kind)) return kind;
  return type === "application/pdf" ? "pdf" : "file";
}

function fallbackFor(name) {
  return "Attachment: " + Array.from(name).slice(0, 200).join("").replaceAll("@", "＠");
}

export function richNote(body, attachments) {
  if (!attachments.length) return {body};
  const blocks = [{block_id: "text", type: "markdown", fallback: body}];
  for (const item of attachments) {
    const fallback = fallbackFor(item.name);
    blocks.push({block_id: "attachment-" + blocks.length, type: "media", fallback, media_kind: item.kind,
      attachment_ref: {attachment_id: item.attachment_id, sha256: item.digest, representation: "original"}});
  }
  return {body: blocks.map(block => block.fallback).join("\n\n"), content: {schema_version: 1, blocks}};
}

async function attach(part, project, task, file) {
  const {result} = await upload(part, project, file, task, {});
  const digest = part.completed.get("upload_reserve").result.sha256;
  if (!result.id || result.project_id !== project || result.task_id !== task || result.sha256 !== digest) {
    throw new Error("Check the attached file on this ticket before sending.");
  }
  return {name: file.name, kind: mediaKind(file.type), attachment_id: result.id, digest};
}

function chooseTargets(panel, tokens, project) {
  panel.replaceChildren();
  const fields = [];
  for (const token of tokens) {
    if (token.state === "resolved") continue;
    const options = token.candidates.filter(item => item.project_id === project);
    const picker = el("select", {}, new Option("Choose a match", ""));
    for (const [index, item] of options.entries()) {
      const label = item.key ? item.key + " · " + item.title : item.label + " · " + item.provider + " · " + item.target.session_id;
      picker.add(new Option(label, String(index)));
    }
    panel.append(el("label", {className: "owner-field"}, "@" + token.query,
      options.length ? picker : note("No matching ticket or worker. Edit this mention.", "warning")));
    fields.push(() => {
      const {start, end} = token;
      const target = options[picker.value]?.target;
      if (!target) throw new Error("Choose an exact match or edit the mention.");
      return {start, end, target};
    });
  }
  return () => fields.map(read => read());
}

function mentionResolver(panel) {
  let previous, choices, index = 0, prepared, request;
  return async (work, project, {body, task_id, audience, recipient}) => {
    const route = {body, task_id, audience, recipient};
    const key = JSON.stringify(route);
    if (key !== previous) {
      previous = key;
      panel.replaceChildren();
      choices = prepared = request = null;
    }
    if (!body.includes("@")) return;
    const selections = choices?.() ?? [];
    const identity = JSON.stringify([key, selections]);
    if (request !== identity) {
      request = identity;
      prepared = null;
      index++;
    }
    const verify = () => {
      if (request !== identity || JSON.stringify([key, choices?.() ?? []]) !== identity) {
        throw new Error("The mention selection changed. Review the note before sending.");
      }
    };
    if (prepared) return prepared;
    const part = work.part("mentions-" + index);
    const {result} = await part.send("message_mentions_prepare", project, {...route, selections});
    const digest = hexDigest(await crypto.subtle.digest("SHA-256", textEncoder.encode(body)));
    verify();
    if (result.parser !== "ordinary-mentions-1" || result.body_sha256 !== digest) throw new Error("Check the note and resolve mentions again.");
    if (result.state === "untagged") return;
    if (result.state === "needs_selection") {
      choices = chooseTargets(panel, result.tokens, project);
      throw new Error("Resolve each mention before sending.");
    }
    if (result.state !== "prepared" || !result.mention_target) throw new Error("Could not verify the mentions.");
    prepared = {target: result.mention_target, verify};
    return prepared;
  };
}

async function readDestination(work, project_id, task_id) {
  const data = await work.readOwner("task_context", {project_id, task_id}).catch(() => null);
  const dest = data?.owner_note_destination;
  if (dest?.task_id !== task_id || dest.project_id !== project_id || dest.writable !== true ||
      typeof dest.token !== "string" || !dest.token.trim() || !Array.isArray(dest.recipients) ||
      !dest.recipients.every(row => typeof row?.session_id === "string")) return;
  return dest;
}

const recheck = "Reopen this note to verify the current ticket participants.";

function generation(dest, session) {
  const matches = dest?.recipients.filter(row => row?.session_id === session) ?? [];
  const value = matches[0]?.authorization_generation;
  if (matches.length !== 1 || typeof value !== "string" || !/^[1-9]\d*$/.test(value)) throw new Error(recheck);
  return value;
}

async function routing(work, project, destination, args) {
  const dest = await destination;
  if (args.requires_action && (args.recipient || args.audience)) throw new Error("Send a direction to all ticket participants.");
  if (args.recipient) {
    const session = args.recipient.session_id;
    const expected = generation(dest, session);
    const current = await readDestination(work, project, args.task_id);
    if (generation(current, session) !== expected) throw new Error(recheck);
    return {expected_recipient_generation: expected};
  }
  if (!dest) {
    if (args.audience) throw new Error(recheck);
    return {};
  }
  return {expected_destination: dest.token};
}

function showRecipients(audience, status, dest) {
  const rows = dest?.recipients ?? [];
  for (const row of rows) {
    if (!row.session_id || !row.display) continue;
    const value = "session:" + row.session_id;
    const existing = [...audience.options].find(option => option.value === value);
    const duplicate = rows.some(other => other !== row && other.display === row.display && other.role === row.role);
    const label = [row.display, row.role, duplicate && row.session_id].filter(Boolean).join(" · ");
    if (existing) existing.textContent = label;
    else audience.add(new Option(label, value));
  }
  if (audience.value.startsWith("session:") && !rows.some(row => "session:" + row.session_id === audience.value)) {
    audience.selectedOptions[0].textContent = "Previous recipient unavailable";
  }
  status.textContent = dest ? (rows.length ? "" : "No current handlers.") : "Could not verify the current handlers.";
}

function protectFiles(dialog, hasFiles) {
  const close = dialog.querySelector("header button");
  const confirm = event => {
    if (close.disabled || !hasFiles()) return;
    if (!window.confirm("Closing removes the selected attachments. Close anyway?")) {
      event.preventDefault();
      event.stopImmediatePropagation();
    }
  };
  close.addEventListener("click", confirm, true);
  dialog.addEventListener("cancel", confirm);
}

function noteOptions(form) {
  const {session, requires_action: direction} = form.elements;
  const summary = el("summary");
  const options = el("details", {className: "note-options", attrs: {open: Boolean(session.value || direction.checked)}},
    summary, direction.closest("label"), session.closest("label"));
  function describe() {
    summary.textContent = session.value ? "Direct session · " + session.value : direction.checked ? "Action required" : "Delivery options";
  }
  describe();
  options.addEventListener("input", describe);
  form.addEventListener("checklist:note-restored", () => {
    options.open = Boolean(session.value || direction.checked);
    describe();
  });
  form.querySelector("fieldset").append(options);
}

export function ticketComposer(project, task) {
  const files = [], parts = new WeakMap();
  let destination, resolve, existing, posted;
  return {
    prepare(form, dialog, work) {
      const panel = el("div");
      const status = note("", "hint");
      form.elements.audience.after(status);
      const projectId = project ?? work.app.detail.view?.project;
      destination = readDestination(work, projectId, task);
      const refreshRecipients = () => destination.then(dest => showRecipients(form.elements.audience, status, dest));
      form.addEventListener("checklist:note-restored", refreshRecipients);
      void refreshRecipients();
      noteOptions(form);
      const area = form.querySelector("fieldset");
      const attachments = el("details", {className: "note-options"}, el("summary", {text: "Attach files"}));
      area.append(attachments);
      captureFiles(form, files, false);
      existing = managedPicker(form, work, projectId, task);
      while (attachments.nextSibling) attachments.append(attachments.nextSibling);
      protectFiles(dialog, () => files.length || existing.size);
      area.append(panel);
      resolve = mentionResolver(panel);
    },
    async run(work, args, projectId) {
      if (work.locked && posted) return work.send("message_send", projectId, posted);
      const scope = await routing(work, projectId, destination, args);
      if (existing.size + files.length > 12) throw new Error("Choose up to 12 attachments.");
      const attachments = [...existing.values()].map(row => ({
        name: row.display_name, kind: mediaKind(row.media_type), attachment_id: row.id, digest: row.sha256,
      }));
      const body = [args.body, ...[...attachments, ...files].map(item => fallbackFor(item.name))].join("\n\n");
      if (textEncoder.encode(body).length > 16000) throw new Error("Shorten the message or remove an attachment.");
      const mention = args.requires_action ? null : await resolve(work, projectId, {...args, body});
      for (const file of files) {
        if (!parts.has(file)) parts.set(file, work.part(crypto.randomUUID()));
        attachments.push(await attach(parts.get(file), projectId, task, file));
      }
      const message = {...args, ...scope, ...richNote(args.body, attachments)};
      if (body !== message.body) throw new Error("The files changed. Review your note.");
      mention?.verify();
      if (mention) message.mention_target = mention.target;
      posted = message;
      return work.send("message_send", projectId, posted);
    },
  };
}
