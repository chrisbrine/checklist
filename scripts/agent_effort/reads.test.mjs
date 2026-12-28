import test from 'node:test'
import assert from 'node:assert/strict'
import {overview, resultBody, taskRead} from '../../skills/checklist/scripts/reads.mjs'

const scope = {session: 's', project_id: 'p', access: 1, kind: 'work', tag_ids: ['b', 'a']}
const prior = {scope, verbatim: true, versions: {pins: 'old', policy: 'v1'}}

test('use scoped summaries, opt in for evidence and lose reuse on truncation or scope changes', () => {
  assert.deepEqual(taskRead(scope, 'one'), {project_id: 'p', task_id: 'one'})
  const warm = taskRead({...scope, tag_ids: ['a', 'b']}, 'one', prior)
  assert.equal(warm.context_versions, prior.versions)
  for (const field of Object.keys(scope)) {
    const changed = {...scope, [field]: field === 'tag_ids' ? [] : 'new'}
    assert.equal(taskRead(changed, 'one', prior).context_versions, undefined)
  }
  assert.equal(taskRead(scope, 'one', {...prior, verbatim: false}).context_versions, undefined)
  assert.equal(taskRead(scope, 'one', prior, 'evidence').detail_level, 'full')
})

test('one representation keeps changed pins, policy and pending actions intact', () => {
  const body = {project: {pinned_decisions: ['new'], policy: {revision: 2}},
    unresolved_directions: ['act'], pending_requests: [1], unresolved_findings: [2], next_action: 'wait'}
  const text = {content: [{text: JSON.stringify(body)}]}
  assert.deepEqual(resultBody(text), body)
  assert.equal(resultBody({...text, structuredContent: body}), body)
  assert.throws(() => resultBody({structuredContent: {error: {code: 'FORBIDDEN'}}}), {code: 'FORBIDDEN'})
})

function page(members, total = members.length, next = null, exits = []) {
  return {members, snapshot_cursor: 'anchor', summary: {total},
    changed_since_cursor: {cursor_valid: true, exited_task_ids: exits},
    page: {total_matching: next ? total : members.length, has_more: !!next, next_cursor: next, total_members: total}}
}

const first = {task_id: 'one', revision: 1}
const second = {task_id: 'two', revision: 1}
const update = {...first, revision: 2, current_waits: ['blocked']}

test('one unchanged burst, a blocker and a paged delta converge with a fresh snapshot', async () => {
  const replies = [page([first]), page([], 1), page([update]), page([second], 2, 'p2', ['one']),
    page([{task_id: 'three'}], 2)]
  const calls = []
  const read = args => { calls.push(args); return replies.shift() }
  const base = await overview(read, scope, 'group')
  const quiet = await overview(read, scope, 'group', base)
  assert.deepEqual(quiet.members, base.members)
  assert.equal(calls.length, 2)
  const changed = await overview(read, scope, 'group', quiet)
  assert.deepEqual(changed.members.get('one').current_waits, ['blocked'])
  const result = await overview(read, scope, 'group', changed)
  const cold = await overview(() => page([second, {task_id: 'three'}]), scope, 'group')
  assert.deepEqual(result.members, cold.members)
  assert.equal(calls[4].cursor, 'p2')
  assert.ok(calls.slice(1).every(c => c.changed_only && c.since_cursor === 'anchor'))
  assert.deepEqual(base.members.get('one'), first)
})

test('lost or invalid scope refreshes once, denied reads never retry', async () => {
  const cold = args => { assert.equal(args.since_cursor, undefined); return page([first]) }
  const base = await overview(cold, scope, 'g')
  await overview(cold, {...scope, access: 2}, 'g', base)
  await overview(cold, scope, 'g', {...base, cursor: null})
  await overview(cold, scope, 'g', {...base, members: null})
  await overview(cold, scope, 'other', base)
  for (const code of ['CURSOR_RESET', 'ANCHOR_UNAVAILABLE', 'FORBIDDEN']) {
    let count = 0
    const read = args => {
      count++
      if (args.since_cursor) throw Object.assign(new Error(code), {code})
      return cold(args)
    }
    const request = overview(read, scope, 'g', base)
    if (code === 'FORBIDDEN') await assert.rejects(request, {code})
    else await request
    assert.equal(count, code === 'FORBIDDEN' ? 1 : 2)
  }
  await assert.rejects(overview(() => page([first], 2, 'loop'), scope, 'g'), /Overlapping|Incomplete/)
})

test('the 200-member cap cannot masquerade as complete paging or a quiet delta', async () => {
  const rows = Array.from({length: 200}, (_, i) => ({task_id: String(i)}))
  const capped = (members, next) => {
    const data = page(members, 200, next)
    Object.assign(data.page, {members_truncated: true, total_matching: 200})
    return data
  }
  const pages = [capped(rows.slice(0, 100), 'second'), capped(rows.slice(100), null)]
  const reason = {code: 'MEMBERS_TRUNCATED'}
  await assert.rejects(overview(() => pages.shift(), scope, 'group'), reason)
  const base = await overview(() => page(rows), scope, 'group')
  const quiet = page([], 200)
  quiet.page.members_truncated = true
  await assert.rejects(overview(() => quiet, scope, 'group', base), reason)
  assert.equal(base.members.size, 200)
})

test('cursor-only truncation keeps complete membership but forces a fresh read', async () => {
  const data = page([first])
  data.page.cursor_members_truncated = true
  const base = await overview(() => data, scope, 'group')
  assert.equal(base.cursor, null)
  assert.equal(base.members.size, 1)
  await overview(args => {
    assert.equal(args.since_cursor, undefined)
    return page([first])
  }, scope, 'group', base)
})

test('omit only an exact plain-text rendering in the model copy', () => {
  const message = {id: 'm', body: 'one\ntwo', grants_authority: false, purpose_label: 'Question',
    action_requested: 'Confirm', text_fallback: '[Question] Action requested: Confirm\n\none\ntwo'}
  const project = m => resultBody({structuredContent: {items: [{message: m}]}}).items[0].message
  assert.equal(project(message).text_fallback, undefined)
  assert.ok(message.text_fallback)
  for (const edit of [{body_truncated: true}, {text_fallback: 'different'}, {content: {}}, {body: ''}]) {
    const item = {...message, ...edit}
    assert.deepEqual(project(item), item)
  }
})

test('a same-size membership swap restarts once, repeated drift stays unknown', async () => {
  const segment = (revision, member, next) => ({...page([member], 2, next), triage: {revision}})
  for (const drift of [false, true]) {
    const replies = [segment(1, first, 'n'), segment(2, {task_id: 'three'}), segment(2, second, 'n'),
      segment(drift ? 3 : 2, {task_id: 'three'})]
    const result = overview(() => replies.shift(), scope, 'g')
    if (drift) await assert.rejects(result, {code: 'CURSOR_RESET'})
    else assert.deepEqual([...(await result).members.keys()], ['two', 'three'])
    assert.equal(replies.length, 0)
  }
})
