import test from 'node:test'
import assert from 'node:assert/strict'
import evidence from '../../skills/checklist/scripts/evidence.cjs'

function fixture() {
  const claim = {project_id: 'project', task_id: 'ticket', id: 'attempt', session_id: 'author',
    claim_token: 'synthetic-holder'}
  const task = {id: 'ticket', project_id: 'project', revision: 4, acceptance_revision: 3}
  const context = {task, direction_cursor: 'inspected',
    handler: {id: 'attempt', session_id: 'author', revision: 2, phase: 'implementation', state: 'active'}}
  const target = {project_id: 'project', task_id: task.id, attempt_id: claim.id}
  const binding = {project_id: 'project', attempt_id: claim.id, expected_revision: 4}
  const draft_submission = {...binding, direction_cursor: 'unread', acceptance_revision: 3,
    evidence_manifest: {kind: 'source', source_capture: {capture_id: 'verified', sha256: 'digest'}, checks: []},
    acceptance_evidence: [{item: 0}, {item: 1}]}
  const replies = {
    task_context: context,
    work_submit_prepare: {read_only: true, claim_token_omitted: true, target, draft_submission},
    work_validate: {valid: true, status: 'valid', operation: 'work_submit', current_revision: 4},
    work_submit: {command_outcome: 'succeeded', data: {manifest_id: 'review-target'}},
    work_handoff_prepare: preview(binding),
    work_checkpoint: {command_outcome: 'succeeded'},
    work_handoff_offer: {command_outcome: 'succeeded'}
  }
  const calls = []
  const call = async (name, args) => {
    calls.push([name, structuredClone(args)])
    assert.ok(name in replies, name)
    const value = replies[name]
    return typeof value === 'function' ? value(args) : structuredClone(value)
  }
  return {client: evidence(call, claim, context), calls, replies, claim, context}
}

function preview(binding) {
  return {project_id: 'project', ticket: {id: 'ticket', revision: 4}, transfer_scope: 'ticket_authority',
    current_claim: {holder_is_caller: true, attempt_revision: 2, attempt_id: 'attempt', session_id: 'author'},
    facts: {completed_work: 'Tested', remaining_steps: ['Review'], next_step: 'Verify',
      responsible_roles: {next_responsible_role: 'reviewer'},
      artifact_references: [{kind: 'check', name: 'native'}, {attachment_id: 'unverified'}]},
    draft_summary: 'Tested, verify next', missing_information: ['evidence'],
    recommended_action: {tool: 'work_handoff_offer', arguments: {...binding, expected_attempt_revision: 2,
      target_session_id: 'recipient', expected_target_generation: 8, summary: 'Tested, verify next'}}}
}

test('one edited draft supplies both calls and the original inspected cursor', async () => {
  const {client, calls, claim} = fixture()
  const editor = await client.prepare()
  editor.check({name: 'api', result: 'passed'}, 0, 1)
  editor.draft.final_report = 'Checked API'
  assert.ok(!JSON.stringify(editor).includes(claim.claim_token))
  const {receipt} = await editor.submit()
  assert.equal(receipt.data.manifest_id, 'review-target')
  assert.deepEqual(calls.map(([name]) => name), ['work_submit_prepare', 'work_validate', 'task_context', 'work_submit'])
  const payload = calls[1][1].payload
  assert.deepEqual(payload, calls.at(-1)[1])
  assert.equal(payload.claim_token, claim.claim_token)
  assert.equal(payload.direction_cursor, 'inspected')
  assert.equal(payload.evidence_manifest.source_capture.capture_id, 'verified')
  for (const row of payload.acceptance_evidence) assert.deepEqual(row.evidence_refs, [{kind: 'check', name: 'api'}])
  await assert.rejects(editor.submit(), /Reconcile/)
})

test('invalid check result stops locally and missing proof or incomplete checks prevent writes', async () => {
  const {client, calls, replies} = fixture()
  const editor = await client.prepare()
  editor.check({name: 'api', result: 'pass'}, 0)
  await assert.rejects(editor.submit(), /passed/)
  assert.equal(calls.length, 1)
  editor.draft.evidence_manifest.checks[0].result = 'passed'
  for (const status of ['invalid', 'incomplete_checks']) {
    replies.work_validate = {valid: false, status, missing_evidence: [1]}
    assert.deepEqual((await editor.submit()).validation, replies.work_validate)
  }
  assert.ok(!calls.some(([name]) => name === 'work_submit'))
})

for (const [reason, change] of Object.entries({
  acceptance: f => f.context.task.acceptance_revision++,
  revision: f => f.context.task.revision++,
  scope: f => f.context.handler.revision++,
  takeover: f => f.context.handler.id = 'new',
  contributor: f => f.context.handler.session_id = 'other',
  credential: f => f.claim.claim_token = 'changed',
  gate: f => f.replies.work_validate.operation = 'review_record',
  evidence: (_, editor) => editor.draft.evidence_manifest.source_capture.capture_id = 'replacement'
})) {
  test('changed ' + reason + ' during validation prevents submission', async () => {
    const f = fixture()
    const editor = await f.client.prepare()
    const result = f.replies.work_validate
    f.replies.work_validate = () => {
      f.replies.work_validate = result
      change(f, editor)
      return result
    }
    await assert.rejects(editor.submit(), /Stale/)
    assert.ok(!f.calls.some(([name]) => name === 'work_submit'))
  })
}

test('a stale direction refusal from the real write is terminal, never silently refreshed', async () => {
  const {client, replies, calls} = fixture()
  replies.work_submit = {command_outcome: 'failed', error: {code: 'CURSOR_RESET'}}
  const editor = await client.prepare()
  await editor.validate()
  editor.draft.final_report = 'Revised'
  assert.deepEqual((await editor.submit()).receipt, replies.work_submit)
  assert.equal(calls.filter(([name]) => name === 'work_validate').length, 2)
  assert.equal(calls.at(-1)[1].direction_cursor, 'inspected')
})

test('lost wait uses the admitted command and never repeats the write', async () => {
  const {client, replies, calls} = fixture()
  replies.work_submit = {command_id: 'original', command_outcome: 'accepted', operation_id: 'op'}
  replies.operation_wait = () => { throw Error('lost response') }
  replies.command_status = {command_outcome: 'succeeded'}
  const editor = await client.prepare()
  const {status, receipt} = await editor.submit()
  assert.deepEqual(receipt, replies.work_submit)
  assert.deepEqual(status, replies.command_status)
  assert.deepEqual(calls.slice(-2), [
    ['operation_wait', {project_id: 'project', operation_id: 'op'}],
    ['command_status', {project_id: 'project', command_id: 'original'}]])
  await assert.rejects(editor.submit(), /Reconcile/)
})

test('checkpoint prefill preserves scoped facts and excludes unverified attachments', async () => {
  const {client, calls} = fixture()
  const editor = await client.preview()
  assert.equal(editor.checkpoint.progress, 'Tested')
  assert.deepEqual(editor.checkpoint.evidence_refs, [{kind: 'check', name: 'native'}])
  editor.checkpoint.progress = 'Edited'
  await editor.saveCheckpoint()
  assert.equal(calls.at(-1)[1].expected_revision, 2)
  assert.equal(calls.at(-1)[1].progress, 'Edited')
  assert.throws(() => editor.offer(), /eligible/)
})

test('preview is inert, only summary is editable, offer preserves the exact recipient and generation', async () => {
  const {client, calls} = fixture()
  const editor = await client.preview('recipient')
  assert.equal(calls.length, 1)
  assert.deepEqual(editor.preview.missing_information, ['evidence'])
  editor.preview.recommended_action.arguments.target_session_id = 'different'
  editor.handoff.summary += ' today'
  await editor.offer()
  const [name, args] = calls.at(-1)
  assert.equal(name, 'work_handoff_offer')
  assert.equal(args.summary, 'Tested, verify next today')
  assert.equal(args.target_session_id, 'recipient')
  assert.equal(args.expected_target_generation, 8)
  assert.equal(calls.length, 3)
  await assert.rejects(client.preview('other'), /Stale/)
})
