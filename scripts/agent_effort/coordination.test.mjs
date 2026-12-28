import test from 'node:test'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {runInNewContext} from 'node:vm'
import {declarations, followUp, planUpdates} from '../../skills/checklist/scripts/coordination.mjs'

const job = {authorized: true, routeAvailable: true}
const worker = {eligible: true, sameScope: true, hasContext: true, state: 'idle', canResume: true}

test('verify authority and holder before reusing a worker', () => {
  assert.equal(followUp(job, worker), 'resume')
  assert.equal(followUp(job, {...worker, state: 'running'}), 'steer')
  assert.equal(followUp({...job, activeAssignment: true}, null), 'keep-holder')
  for (const flag of ['authorized', 'routeAvailable']) {
    assert.equal(followUp({...job, [flag]: false}, worker), 'resolve-authority')
  }
  for (const flag of ['eligible', 'sameScope', 'hasContext']) {
    assert.equal(followUp(job, {...worker, [flag]: false}), 'fresh-worker')
  }
  assert.equal(followUp(job, {...worker, state: 'unavailable'}), 'fresh-worker')
  assert.equal(followUp(job, {...worker, state: 'unknown'}), 'verify-status')
  assert.equal(followUp({...job, review: true}, worker), 'independent-review')
})

const event = {project: 'a', ticket: 'one', recipient: 'worker', conversation: 'thread',
  kind: 'progress', eventId: 'build', evidence: 'proof', revision: 3}

test('a blocker interrupts a burst, host copies are skipped and a single final item flushes', () => {
  const blocker = {...event, eventId: 'stop', kind: 'blocker'}
  const late = {...event, eventId: 'previous', revision: 2}
  const result = planUpdates([event, blocker, event, late, {...event, eventId: 'copy', hostCovered: true}])
  assert.deepEqual(result.map(group => group.map(item => item.event)), [[blocker], [event, late]])
  assert.equal(planUpdates([event]).length, 1)
  const delivered = new Set(result.flat().map(item => item.key))
  assert.deepEqual(planUpdates([late, event, blocker], delivered), [])
  for (const kind of ['decision', 'failure', 'handoff']) {
    assert.equal(planUpdates([{...event, kind, hostCovered: true}]).length, 1)
  }
})

test('isolate routes, retain mandatory waiter notices and preserve unacknowledged receipts', () => {
  const routes = ['project', 'recipient', 'ticket', 'conversation'].map(field =>
    ({...event, [field]: 'other'}))
  const receipt = {...event, waiter: true, hostCovered: true, acknowledgment: null}
  const sent = planUpdates([receipt, ...routes])
  assert.equal(sent.length, 5)
  assert.deepEqual(sent[0][0].event, receipt)
  assert.throws(() => planUpdates([{...event, recipient: ''}]))
})

test('exact discovery keeps every schema and grant warning with a single identical paragraph', () => {
  const paragraph = 'Checklist coordinates project-scoped tickets, reviews and notes.'
  const catalog = ['task_context', 'work_claim', 'triage_overview', 'review_context'].map(name => ({
    name: 'mcp__checklist__' + name,
    description: [name + ' grant warning', paragraph, 'schema ' + name].join('\n\n'),
  }))
  const names = ['task_context', 'work_claim']
  const reduced = declarations(catalog, names)
  const guide = readFileSync(new URL('../../skills/checklist/references/tool-sets.md', import.meta.url), 'utf8')
  const code = guide.split('```js\n')[1].split('```')[0]
  const shown = []
  runInNewContext(code, {ALL_TOOLS: catalog, text: item => shown.push(item)})
  assert.deepEqual(shown, reduced)
  for (const role of [names, ['triage_overview', 'task_context'], ['review_context', 'work_claim']]) {
    const output = declarations(catalog, role).join(' ')
    assert.equal(output.split(paragraph).length, 2)
    for (const name of role) {
      assert.ok(output.includes(name + ' grant warning'))
      assert.ok(output.includes('schema ' + name))
    }
  }
  assert.throws(() => declarations(catalog, ['unavailable']))
  catalog[1].description += '\n\n' + paragraph + ' Different.'
  assert.ok(declarations(catalog, names)[1].includes('Different.'))
})
