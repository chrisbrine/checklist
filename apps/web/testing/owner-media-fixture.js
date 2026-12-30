import {createHash} from "node:crypto";

export const project = "project-identity";
export const header = {id: "r-1", state: "open", revision: 1, project_id: project, title: "Review", observed_context_token: "seen",
  context_attention: false, attention: [], manifest: {id: "published", digest: "a".repeat(64)}};
export const row = {id: "i-1", round_id: header.id, project_id: project, revision: 1, target_id: "t-i1", title: "Two takes"};
export const entry = {item_id: row.id, expected_revision: 1, target_id: row.target_id, review_basis_signature: "b".repeat(64)};
export const fence = {round_id: header.id, expected_revision: 1, observed_context_token: "seen",
  manifest_id: header.manifest.id, manifest_digest: header.manifest.digest};
export const link = {project_id: project, id: "link", revision: 17, has_webhook_secret: true, activity_notes_enabled: false,
  epic_mode: "existing", epic_id: "epic", filters: {labels: ["blocked"]}, write_back_config: {}, start_mode: "only_new", per_run_cap: 16};
export const chunkId = "11111111-2222-4333-8444-555555555555";
export const reserved = "22222222-2222-4333-8444-555555555555";
export const candidateIDs = ["first", "second"];

export function originalItem() {
  const candidates = candidateIDs.map(id => ({id, slots: [{slot_id: "script", text: "Review the " + id + " take."}]}));
  const inline_evidence = candidates.map(({id, slots: [slot]}) => ({
    kind: "inline", target_id: row.target_id, target_revision: 3, candidate_id: id, slot_id: slot.slot_id,
    sha256: createHash("sha256").update(slot.text).digest("hex"), size: Buffer.byteLength(slot.text),
  }));
  return {...row, disposition: "pending", published: true, candidates, inline_evidence, originals: [],
    owner_dispositions: ["accepted", "changes_requested", "needs_look", "excluded"],
    agent_suggestions: [{id: "s", disposition: "accepted", note: "Choose the second"}], suggestions: [{id: "s", winner_id: "second"}],
    target: {id: row.target_id, revision: 3, candidate_ids: [...candidateIDs], manifest_id: "published", review_basis_signature: entry.review_basis_signature}};
}

export function operation(intent) {
  return {id: "33333333-2222-4333-8444-555555555555", project_id: project, round_id: header.id, intent, selection: intent.items,
    chunk_results: [{id: chunkId, command_id: reserved, state: "uncommitted", items: intent.items}]};
}

export function mediaFixture() {
  const item = originalItem();
  const round = structuredClone(header);
  const list = [{...row, decision_id: "decision", disposition: "changes_requested"}];
  const preview = {...fence, epic_id: "epic", preview_digest: "digest", items: [{...entry, decision_id: "decision", action: "create"}]};
  const selection = {...fence, state: "open", context_attention: false, unpublished: 0, selected_count: 1,
    entries: [{...entry, candidate_ids: [...candidateIDs], disposition: "pending", title: row.title}]};
  const values = {media_round_header: round, media_item_get: item, media_item_page: {round_id: header.id, rows: list, has_more: false},
    media_rework_preview: preview, media_bulk_selection: selection, integration_list: {links: [link]}};
  return {values, round, item, selection, preview, list, page: () => ({rows: [{id: "epic", project_id: project, title: "Spring"}]}),
    readOwner(name) { return structuredClone(values[name]); },
    command(name, args) {
      if (name === "media_bulk_prepare") return values.media_bulk_get = operation(args);
      if (name === "media_bulk_apply") {
        return {chunk: {state: "committed", id: args.chunk_id, operation_id: args.operation_id,
          command_id: reserved, round_id: header.id, selected_item_ids: values.media_bulk_get.selection.map(i => i.item_id)}};
      }
      return null;
    }};
}
