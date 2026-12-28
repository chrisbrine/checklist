import test from 'node:test'
import assert from 'node:assert/strict'
import {spawnSync} from 'node:child_process'
import {fileURLToPath} from 'node:url'
import {coordinate, planBurst} from '../../skills/checklist/scripts/coordinator.mjs'

const scope = {project_id: 'p', session: 's', access: 2, kind: 'work', tag_ids: []}
const event = {kind: 'progress', eventId: 'x', project: 'p', ticket: 't', recipient: 'r', conversation: 'c'}
const common = 'Checklist coordinates project-scoped tickets, reviews and notes.'
const available = ['task_list', 'triage_list', 'task_context', 'triage_overview'].map(name =>
  ({name: 'mcp__checklist__' + name, description: [name, common, 'schema ' + name].join('\n\n')}))

test('one burst groups progress, never loses escalation, and consumes a completion once', async () => {
  const updates = [event, {...event, eventId: 'y'}, {...event, eventId: 'z', hostCovered: true},
    {...event, eventId: 'z', kind: 'blocker'}, {...event, eventId: 'q', expects_reply: true, hostCovered: true}]
  const sequence = []
  const input = {scope, updates, completions: ['a', 'a', 'b'], received: ['b']}
  const result = await coordinate(input, {
    notice: items => sequence.push(items.map(i => i.event.eventId)),
    completion: id => { sequence.push(id); return 'complete' },
  })
  assert.deepEqual(sequence, [['z'], ['q'], ['x', 'y'], 'a'])
  assert.equal(result.completions.get('a'), 'complete')
  assert.deepEqual(planBurst({...input, delivered: planBurst(input).notices.flat().map(x => x.key)}).notices, [])
  assert.throws(() => planBurst({scope, updates: [{...event, project: 'other'}]}))
})

test('one count, one keyed status call and one fresh context with scoped version reuse', async () => {
  const previous = {scope, verbatim: true, versions: {policy: 'v1'}}
  const input = {scope, counts: ['T', 'T'], statuses: ['a', 'B', 'A'], actions: ['B', 'B'], previous}
  const counts = {key: 'T', member_count: 2, member_counts_by_status: {active: 2}}
  const tasks = ['B', 'A'].map(key => ({key, id: key, revision: 3, status_name: 'Active'}))
  const context = {unresolved_directions: ['stop'], project: {unchanged: ['policy']}}
  const host = {available, discover: schemas => {
    assert.equal(schemas.join(' ').split(common).length, 2)
    assert.equal(schemas.length, 3)
  }, read: tool => ({triage_list: {groups: [counts]}, task_list: {tasks, total: 2, has_more: false},
    task_context: context})[tool]}
  const result = await coordinate(input, host)
  const [count, status, action] = result.reads
  assert.equal(result.reads.length, 3)
  assert.deepEqual(count.request.args.fields, ['member_count', 'member_counts_by_status'])
  assert.deepEqual(status.request.args.keys, ['A', 'B'])
  assert.deepEqual(status.value, tasks.toReversed())
  assert.equal(action.value, context)
  assert.equal(action.request.args.context_versions, previous.versions)
  previous.verbatim = false
  const next = planBurst({...input, details: ['B']}).requests.at(-1).args
  assert.deepEqual(next, {task_id: 'B', project_id: 'p', detail_level: 'full'})
})

test('unknown counts or refused reads never turn into a full scan or a write', async () => {
  const input = {scope, counts: ['T']}
  for (const read of [() => ({groups: []}), () => { throw Error('FORBIDDEN') }]) {
    await assert.rejects(coordinate(input, {available, discover() {}, read}))
  }
  await assert.rejects(coordinate(input, {available: []}), /Refresh available/)
  assert.throws(() => planBurst({scope, counts: ['']}))
  const keys = Array.from({length: 201}, (_, i) => 'T-' + i)
  const requests = planBurst({scope, statuses: keys, archivedStatuses: ['T-1']}).requests
  assert.deepEqual(requests.map(r => [r.args.limit, r.args.archived]), [[200, false], [1, false], [1, true]])
})

test('repeated changes share one complete snapshot and one delta on the next burst', async () => {
  const input = {scope, changes: ['T', 'T']}
  const snapshots = new Map()
  const calls = []
  const host = {available, snapshots, discover() {}, read(args, request) {
    calls.push(request)
    return {members: [], snapshot_cursor: 'cursor', page: {total_members: 0, total_matching: 0},
      changed_since_cursor: {cursor_valid: true, exited_task_ids: []}}
  }}
  snapshots.set('T', (await coordinate(input, host)).reads[0].value)
  await coordinate(input, host)
  assert.equal(calls.length, 2)
  assert.equal(calls[1].since_cursor, 'cursor')
  assert.equal(calls[1].changed_only, true)
})

test('single-use CLI emits the same plan and no notification text', () => {
  const cli = fileURLToPath(new URL('../../skills/checklist/scripts/plan.mjs', import.meta.url))
  const data = {scope, updates: [{...event, body: 'private'}], statuses: ['T-1', 'T-1']}
  const run = spawnSync(process.execPath, [cli], {input: JSON.stringify(data), encoding: 'utf8'})
  assert.equal(run.status, 0)
  assert.deepEqual(JSON.parse(run.stdout), planBurst(data))
  assert.doesNotMatch(run.stdout, /private/)
})

test('reuse complete in-memory blocks for the next ticket only within the same burst', async () => {
  const versions = {brief: 'a', pins: 'b', policy: 'c'}
  const full = {task: {kind: 'work', tag_ids: []}, truncated: false,
    project: {id: 'p', brief: 'rules', policy: {}, pinned_decisions: [], context_versions: versions}}
  const input = {scope, actions: ['X', 'Y']}
  for (const reply of [full, {...full, truncated: true}, {...full, task: {...full.task, tag_ids: ['other']}},
    {...full, project: {...full.project, policy: undefined}}]) {
    const host = {available, discover() {}, read: () => reply}
    const result = await coordinate(input, host)
    assert.equal(result.reads[0].request.args.context_versions, undefined)
    assert.equal(result.reads[1].request.args.context_versions, reply === full ? versions : undefined)
  }
})

test('after a partial reply the next action goes cold even if previous was provided', async () => {
  const input = {scope, actions: ['a', 'b'], previous: {scope, verbatim: true, versions: {policy: 'v'}}}
  const {reads} = await coordinate(input, {available, discover() {}, read: () => ({truncated: true})})
  assert.equal(reads[0].request.args.context_versions.policy, 'v')
  assert.equal(reads[1].request.args.context_versions, undefined)
})

test('required notices precede any lookup failure', async () => {
  const calls = []
  const updates = [event, {...event, eventId: 'mandatory', required: true, hostCovered: true}]
  await assert.rejects(coordinate({scope, updates, counts: ['T']}, {
    notice: items => calls.push(items[0].event.eventId),
    available: [],
  }), /Refresh available/)
  assert.deepEqual(calls, ['mandatory', 'x'])
})

test('a confirmed progress receipt cannot swallow a later escalation or replay it', () => {
  const blocker = {...event, kind: 'blocker', required: true, hostCovered: true}
  const required = {...event, required: true}
  for (const progress of [event, required]) {
    const delivered = planBurst({scope, updates: [progress]}).notices.flat().map(item => item.key)
    for (const updates of [[progress, blocker], [blocker, progress]]) {
      const pending = planBurst({scope, updates, delivered}).notices.flat()
      assert.deepEqual(pending.map(item => updates[item.index]), [blocker])
      const receipts = delivered.concat(pending[0].key)
      assert.deepEqual(planBurst({scope, updates, delivered: receipts}).notices, [])
    }
  }
  for (const updates of [[required, blocker], [blocker, required]]) {
    const items = planBurst({scope, updates}).notices.flat()
    assert.deepEqual(items.map(item => updates[item.index].kind).sort(), ['blocker', 'progress'])
    assert.equal(new Set(items.map(item => item.key)).size, 2)
  }
})

test('host coverage is independent of arrival order and isolated by recipient', () => {
  const covered = {...event, hostCovered: true}
  const other = {...event, recipient: 'other'}
  for (const pair of [[covered, event], [event, covered]]) {
    const updates = [...pair, other]
    const items = planBurst({scope, updates}).notices.flat()
    assert.deepEqual(items.map(item => updates[item.index]), [other])
  }
})

test('one count lookup per case-insensitive Triage key without folding opaque IDs', () => {
  const counts = ['CL-T168', 'cl-t168', 'CL-T169', ' Cl-T169 ']
  const plan = planBurst({scope, counts, changes: ['a', 'A']})
  assert.deepEqual(plan.requests.map(r => r.args.key ?? r.args.triage_id), ['CL-T168', 'CL-T169', 'a', 'A'])
})

test('mandatory receipt covers later optional-only replay, isolated by event, route and kind', () => {
  const cli = fileURLToPath(new URL('../../skills/checklist/scripts/plan.mjs', import.meta.url))
  const command = input => {
    const result = spawnSync(process.execPath, [cli], {input: JSON.stringify(input), encoding: 'utf8'})
    assert.equal(result.status, 0)
    return JSON.parse(result.stdout)
  }
  for (const plan of [planBurst, command]) {
    for (const mandatory of [{...event, required: true}, {...event, kind: 'blocker'}]) {
      for (const updates of [[event, mandatory], [mandatory, event]]) {
        const first = plan({scope, updates}).notices.flat()
        assert.deepEqual(first.map(item => updates[item.index]), [mandatory])
        const delivered = first.map(item => item.key)
        assert.deepEqual(plan({scope, updates: [event], delivered}).notices, [])
        const remaining = [mandatory, event, {...event, kind: 'decision'},
          {...event, eventId: 'other'}, {...event, recipient: 'other'}]
        const next = plan({scope, updates: remaining, delivered}).notices.flat()
        assert.deepEqual(next.map(item => item.index), [2, 3, 4])
      }
    }
  }
})

test('retain complete project blocks when only ticket history was shortened', async () => {
  const versions = {brief: 'a', pins: 'b', policy: 'c'}
  const project = {id: 'p', brief: 'instructions', pinned_decisions: [], policy: {},
    context_versions: versions, blocks_complete: true}
  const value = {task: {kind: 'work', tag_ids: []}, truncated: true, project}
  for (const reply of [value, {...value, incomplete: true}, {...value, project: {...project, truncated: true}},
    {...value, project: {...project, brief: null}}]) {
    const {reads} = await coordinate({scope, actions: ['A', 'B']}, {available, discover() {}, read: () => reply})
    assert.deepEqual(reads[1].request.args.context_versions, reply === value ? versions : undefined)
  }
})

test('keep coverage for the same generation, never for a blocker or a different recipient', async () => {
  const original = {...event, generation: 3}
  const {covered} = await coordinate({scope, updates: [{...original, hostCovered: true}]}, {})
  const updates = [original, {...original, kind: 'blocker'}, {...event, generation: 4}, {...original, recipient: 'r2'}]
  assert.deepEqual(planBurst({scope, updates, covered}).notices.flat().map(x => x.index), [1, 2, 3])
})

test('a destination error quarantines that route and access loss stops the whole burst', async () => {
  const updates = ['a', 'b', 'a'].map((recipient, i) => ({...event, recipient, kind: 'blocker', eventId: String(i)}))
  for (const code of ['UNCERTAIN', 'FORBIDDEN']) {
    const attempted = []
    await assert.rejects(coordinate({scope, updates}, {notice: ([item]) => {
      attempted.push(item.event.recipient)
      if (item.event.recipient === 'a') throw Object.assign(Error(code), {code, scope: 'destination'})
    }}), code === 'FORBIDDEN' ? /FORBIDDEN/ : /Reconcile/)
    assert.deepEqual(attempted, code === 'FORBIDDEN' ? ['a'] : ['a', 'b'])
  }
})

test('invalid destinations are identified without suppressing valid independent blockers', async () => {
  const updates = [{...event, recipient: ''}, {...event, kind: 'blocker'}]
  const called = []
  const input = {scope, updates}
  assert.deepEqual(planBurst(input).invalid, [0])
  await assert.rejects(coordinate(input, {notice: ([item]) => called.push(item.event)}),
    error => error.failed[0].index === 0 && error.attempted.length === 1)
  assert.deepEqual(called, [updates[1]])
})
