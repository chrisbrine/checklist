import {OwnerActions} from "./owner-actions.js";
import {collection, currentTicket, exactRevision} from "./work-context.js";

const changed = "This review changed. Refresh it before sending.";

function checkRequest(request, detail) {
  const {summary} = detail;
  if (request.project_id !== summary.project_id || request.id !== summary.id || request.task_id !== summary.task_id ||
      request.revision !== exactRevision(summary.revision) || request.form_revision !== exactRevision(summary.form_revision) ||
      request.form_identity !== detail.form_identity || request.state !== "pending") throw new Error(changed);
}

export async function reviewTarget(work, detail) {
  const {summary} = detail, {project_id, task_id} = summary;
  const request = await work.readFresh("human_request_get", {project_id, request_id: summary.id});
  checkRequest(request, detail);
  const {target_manifest_id, review_request_id} = request;
  checkAttachment(request, detail);
  if (!review_request_id || !target_manifest_id ||
      (detail.target?.manifest_id && detail.target.manifest_id !== target_manifest_id)) throw new Error(changed);
  const find = context => collection(context, "manifests").find(row => row.id === target_manifest_id);
  const context = await currentTicket(work, project_id, {id: task_id}, find);
  const review = context.open_review_requests.find(row => row.id === review_request_id);
  const digest = find(context)?.digest;
  if (review?.gate !== "human_approval" || review.state !== "human_pending" || review.manifest_id !== target_manifest_id ||
      !/^[0-9a-f]{64}$/.test(digest) || !context.direction_cursor) throw new Error(changed);
  return {review_request_id, expected_review_request_revision: exactRevision(review.revision),
    target_manifest_id, target_manifest_sha256: digest, expected_task_revision: exactRevision(context.task.revision),
    direction_cursor: context.direction_cursor};
}

export async function verifyAnswer(pane, args) {
  const {detail, app} = pane;
  const work = new OwnerActions(app, "review:" + detail.summary.id);
  try {
    const target = await reviewTarget(work, detail);
    if (pane.detail !== detail || pane.newer || !pane.commands.can("answer")) throw new Error(changed);
    Object.assign(args, target);
    return true;
  } catch (error) {
    app.notify(error.message || changed);
    return false;
  } finally { work.close(); }
}

function checkAttachment(request, detail) {
  const {attachment_id, sha256} = detail.target ?? {};
  if ((attachment_id ?? null) !== (request.target_attachment_id ?? null) ||
      (attachment_id && sha256 !== request.target_sha256)) throw new Error(changed);
}
