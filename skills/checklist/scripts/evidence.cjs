// One enrolled MCP conversation. Do not serialize the host, claim or call arguments.
'use strict'

function requireFact(ok, message = 'Stale or mismatched work. Read task_context and prepare again.') {
  if (!ok) throw Error(message)
}

function copy(value) {
  return JSON.parse(JSON.stringify(value))
}

function scopeOf(claim, context) {
  const {project_id, task_id, id: attempt_id, session_id} = claim
  requireFact([project_id, task_id, attempt_id, session_id, claim.claim_token,
    context.direction_cursor].every(v => typeof v === 'string' && v.length))
  const {task, handler} = context
  requireFact(task.project_id === project_id && task.id === task_id && handler?.id === attempt_id)
  requireFact(handler.session_id === session_id && handler.phase === 'implementation' && handler.state === 'active')
  requireFact(Number.isSafeInteger(handler.revision) && Number.isSafeInteger(task.revision))
  return {project_id, task_id, attempt_id, session_id, revision: task.revision,
    acceptance: task.acceptance_revision, attemptRevision: handler.revision}
}

function checkDraft(prepared, scope) {
  const {target, draft_submission: draft} = prepared
  requireFact(prepared.read_only === true && prepared.claim_token_omitted === true)
  requireFact(target.task_id === scope.task_id && target.project_id === scope.project_id)
  requireFact(target.attempt_id === scope.attempt_id && draft.attempt_id === scope.attempt_id)
  requireFact(draft.project_id === scope.project_id && draft.expected_revision === scope.revision)
  requireFact(draft.acceptance_revision === scope.acceptance)
}

function preparePayload(draft, binding) {
  const {evidence_manifest, acceptance_evidence, final_report, external_note} = copy(draft)
  for (const check of evidence_manifest.checks ?? []) {
    requireFact(['passed', 'failed', 'not_run'].includes(check.result),
      'Use passed, failed or not_run for every check result.')
  }
  return copy({...binding, evidence_manifest, acceptance_evidence, final_report, external_note})
}

function addCheck(draft, check, items) {
  const rows = items.map(item => draft.acceptance_evidence.find(row => row.item === item))
  requireFact(rows.every(Boolean), 'Unknown acceptance item')
  draft.evidence_manifest.checks.push(copy(check))
  for (const row of new Set(rows)) {
    row.evidence_refs ??= []
    row.evidence_refs.push({kind: 'check', name: check.name})
  }
}

async function write(call, name, payload) {
  const receipt = await call(name, payload)
  if (receipt.command_outcome !== 'accepted') return {receipt}
  const {operation_id} = receipt
  if (!operation_id) return {receipt}
  try {
    const outcome = await call('operation_wait', {project_id: payload.project_id, operation_id})
    return {receipt, outcome}
  } catch {
    if (receipt.command_id) {
      try {
        const status = await call('command_status', {project_id: payload.project_id, command_id: receipt.command_id})
        return {receipt, status}
      } catch { /* Keep the admission receipt for manual reconciliation. */ }
    }
    return {receipt, uncertain: true}
  }
}

function submission(call, scope, binding, prepared, refresh) {
  checkDraft(prepared, scope)
  const {evidence_manifest, acceptance_evidence} = prepared.draft_submission
  const draft = copy({evidence_manifest, acceptance_evidence})
  let sent = false
  async function run(commit) {
    requireFact(!sent, 'Reconcile the original submission before trying again.')
    const payload = preparePayload(draft, binding)
    const validation = await call('work_validate', {project_id: scope.project_id,
      operation: 'work_submit', payload: copy(payload)})
    if (!commit || validation.valid !== true || validation.status !== 'valid') return {validation}
    requireFact(validation.operation === 'work_submit' && validation.current_revision === scope.revision)
    await refresh()
    requireFact(!sent && JSON.stringify(payload) === JSON.stringify(preparePayload(draft, binding)))
    sent = true
    return {validation, ...await write(call, 'work_submit', payload)}
  }
  return {draft, prepared, check: (check, ...items) => addCheck(draft, check, items),
    validate: () => run(false), submit: () => run(true)}
}

function checkpointDraft(facts) {
  const {completed_work, remaining_steps, next_step} = facts
  // Only prior explicit checkpoint references, never auto-cite all ticket attachments.
  const evidence_refs = facts.artifact_references.filter(ref => !ref.attachment_id)
  return copy({progress: completed_work ?? '', remaining_steps, next_step, evidence_refs,
    next_responsible_role: facts.responsible_roles.next_responsible_role})
}

function offerBinding(preview, scope, target) {
  const {current_claim: holder, recommended_action: action} = preview
  requireFact(holder?.holder_is_caller && holder.session_id === scope.session_id)
  requireFact(holder.attempt_id === scope.attempt_id && holder.attempt_revision === scope.attemptRevision)
  requireFact(preview.project_id === scope.project_id && preview.ticket.id === scope.task_id)
  requireFact(preview.ticket.revision === scope.revision && preview.transfer_scope === 'ticket_authority')
  if (!target || action?.tool !== 'work_handoff_offer') return null
  const args = action.arguments
  requireFact(args.project_id === scope.project_id && args.attempt_id === scope.attempt_id)
  requireFact(args.expected_revision === scope.revision && args.expected_attempt_revision === scope.attemptRevision)
  requireFact(args.target_session_id === target && Number.isSafeInteger(args.expected_target_generation))
  return copy(args)
}

function transfer(call, scope, binding, preview, target, refresh) {
  const offer = offerBinding(preview, scope, target)
  const checkpoint = checkpointDraft(preview.facts)
  const handoff = {summary: preview.draft_summary}
  const {attempt_id, project_id, claim_token, direction_cursor} = binding
  let used = false
  async function send(name, args) {
    await refresh()
    requireFact(!used)
    used = true
    return write(call, name, {...args, project_id, attempt_id, claim_token})
  }
  return {preview, checkpoint, handoff,
    saveCheckpoint() {
      const {progress, next_step, remaining_steps, evidence_refs, open_issues, next_responsible_role} = copy(checkpoint)
      return send('work_checkpoint', copy({progress, next_step, remaining_steps, evidence_refs,
        open_issues, next_responsible_role, direction_cursor, expected_revision: scope.attemptRevision}))
    },
    offer() {
      requireFact(offer, 'Select an eligible session and preview again.')
      return send('work_handoff_offer', {...offer, summary: handoff.summary})
    }}
}

function evidence(call, claim, context) {
  const scope = scopeOf(claim, context)
  const {project_id, task_id, attempt_id} = scope
  const binding = {project_id, attempt_id, claim_token: claim.claim_token,
    expected_revision: scope.revision, acceptance_revision: scope.acceptance,
    direction_cursor: context.direction_cursor}
  async function refresh() {
    const current = await call('task_context', {project_id, task_id})
    requireFact(JSON.stringify(scopeOf(claim, current)) === JSON.stringify(scope))
    requireFact(claim.claim_token === binding.claim_token)
  }
  return {
    async prepare() {
      const prepared = await call('work_submit_prepare', {project_id, task_id, attempt_id})
      return submission(call, scope, binding, prepared, refresh)
    },
    async preview(target_session_id) {
      const preview = await call('work_handoff_prepare', copy({project_id, task_id, target_session_id}))
      return transfer(call, scope, binding, preview, target_session_id, refresh)
    }}
}

// For Code Mode hosts. Preserve command receipts, including terminal refusals.
evidence.mcp = (tools, claim, context) => evidence(async (name, args) => {
  const invoke = tools['mcp__checklist__' + name]
  requireFact(typeof invoke === 'function', 'Checklist tool unavailable: ' + name)
  const result = await invoke(args)
  const body = result.structuredContent ?? JSON.parse(result.content[0].text)
  if (result.isError && !body.command_id) throw Error(body.code ?? body.error?.code ?? 'Checklist refused ' + name)
  return body
}, claim, context)

module.exports = evidence
