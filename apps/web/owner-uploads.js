import {hexDigest} from "./web-helpers.js";
import {action, field, required} from "./owner-dialog.js";

export async function upload(work, project, file, task, attach) {
  const hash = await crypto.subtle.digest("SHA-256", await file.arrayBuffer());
  const sha256 = hexDigest(hash);
  const args = {kind: task ? "attachment" : "project_icon", name: file.name, size: file.size, sha256};
  if (task) args.task_id = task;
  const {result} = await work.send("upload_reserve", project, args, {});
  if (!result.upload_id || result.sha256 !== sha256 || Number(result.size) !== file.size) {
    throw new Error("The file reservation does not match your file.");
  }
  await work.put(project, result, file);
  // attachment_add itself claims and commits a ticket upload. Publishing it first would consume its reservation.
  if (attach) return work.send("attachment_add", project, {task_id: task, name: file.name, expected_sha256: sha256,
    staged_upload: result.upload_id, ...attach});
  const receipt = await work.send("upload_commit", project, {}, {upload_id: result.upload_id});
  const saved = receipt.result;
  if (saved.state !== "published" || saved.object_id !== result.object_id || saved.sha256 !== sha256 ||
      saved.object_version !== result.object_version) throw new Error("Could not verify the published file.");
  return receipt;
}

export const fileField = required("file", "Choose a file", "file");

export function addFile(task_id, revision) {
  return action("Attach file", "attachment_add", [fileField, field("description", "Description", "area")], undefined, {
    run: (work, {file, description}, project) => upload(work, project, file, task_id, {expected_revision: Number(revision), description}),
  });
}
