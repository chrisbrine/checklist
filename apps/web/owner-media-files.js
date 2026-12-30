import {desktop} from "./media-host.js";
import {action, field, required} from "./owner-dialog.js";
import {check, digest, same} from "./owner-media-snapshot.js";
import {hexDigest} from "./web-helpers.js";

const method = "media_intake_preview";
const stem = name => name.replace(/\.[^.]+$/, "");
const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;

function sourceFiles(files, native) {
  if (!files?.length || files.length > 2048) throw new Error("Choose between 1 and 2,048 files.");
  let bytes = 0;
  for (const file of files) {
    check(typeof file.name === "string" && file.name && !/[\/\\\p{Cc}]/u.test(file.name));
    check(Number.isSafeInteger(Number(file.size)) && Number(file.size) >= 0);
    if (native) check(uuid.test(file.object_id) && digest(file.sha256) && /^\d+$/.test(file.size));
    bytes += Number(file.size);
  }
  if (bytes > 1024 ** 3) throw new Error("Choose no more than 1 GiB of files at once.");
  return files;
}

async function publish(work, project, task_id, file) {
  const sha256 = hexDigest(await crypto.subtle.digest("SHA-256", await file.arrayBuffer()));
  const args = {kind: "media", name: file.name, size: file.size, sha256, ...(task_id ? {task_id} : {})};
  const {result} = await work.send("upload_reserve", project, args, {});
  check(result.upload_id && result.sha256 === sha256 && Number(result.size) === file.size);
  await work.put(project, result, file);
  const {result: saved} = await work.send("upload_commit", project, {}, {upload_id: result.upload_id});
  check(saved.state === "published" && saved.object_id === result.object_id && saved.sha256 === sha256);
  check(saved.object_version === result.object_version && uuid.test(saved.object_id));
  return saved.object_id;
}

function metadataFields(files, fields) {
  return files.flatMap(({name}, index) => {
    const token = stem(name).split(/[_-]/);
    const title = required("title:" + index, name + " · Title", "text", stem(name));
    const columns = fields.map(({label, id, required: needed}, position) =>
      field(index + ":" + position, name + " · " + (label || id), "text", token[position], Boolean(needed)));
    return [title, ...columns];
  });
}

async function preview(work, round, files, values, fields, native) {
  const project_id = round.project_id, round_id = round.id;
  same(round, await work.readFresh("media_round_header", {project_id, round_id}));
  const sources = [], used = new Set();
  for (const [index, file] of files.entries()) {
    const columns = {title: values["title:" + index]};
    fields.forEach((_, position) => {
      const value = values[index + ":" + position];
      if (value) {
        columns["field" + position] = value;
        used.add(position);
      }
    });
    const object_id = native ? file.object_id : await publish(work.part(index), project_id, round.task?.id, file);
    sources.push({object_id, columns});
  }
  const assignments = [...used].map(position => ({
    field_id: fields[position].id, source: {kind: "column", column_id: "field" + position},
  }));
  const mapping = {input: "selected_files", assignments};
  return work.send(method, project_id, {round_id, sources, mapping});
}

export function fileIntake(id) {
  const native = desktop().can("media_intake_files");
  let picked;
  const inputs = native ? [id] : [id, required("files", "Choose files", "file")];
  return action("Choose media files", method, inputs, undefined, {
    prepare(form) {
      const input = form.elements.namedItem("files");
      if (!input) return;
      input.multiple = true;
      input.addEventListener("change", () => { picked = [...input.files]; });
    },
    async next(work, {round_id}, project_id) {
      const round = await work.readOwner("media_round_header", {project_id, round_id});
      check(round.project_id === project_id && round.id === round_id && ["draft", "open"].includes(round.state));
      const scope = {project_id, round_id, task_id: round.task?.id ?? ""};
      const files = sourceFiles(native ? (await desktop().request("media_intake_files", scope)).files : picked, native);
      const fields = round.type_revision.schema.fields ?? [];
      check(fields.length <= 20);
      return action("Preview selected files", method, metadataFields(files, fields), undefined, {
        hint: "Check the title and fields for each file. The preview uses the filename split at hyphens and underscores.",
        run: (writer, values) => preview(writer, round, files, values, fields, native),
        show: receipt => receipt.result,
      });
    },
  });
}
