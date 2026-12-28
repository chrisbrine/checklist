import assert from 'node:assert/strict'
import test from 'node:test'
import {report} from './report.mjs'

const wake = {kind: 'wake', role: 'coordinator', id: 'private-wake', project: 'a', ticket: 'one', at: 1}
const response = {kind: 'codex', role: wake.role, project: 'a', ticket: 'one', wake_id: wake.id,
  at: 2, response_id: 'r', usage: {input_tokens: 30, cached_input_tokens: 10, output_tokens: 3}}
const done = {kind: 'done', id: 'd', project: 'a', ticket: 'one', at: 4}

test('deduplicate real wake and response IDs without counting host notices as turns', () => {
  const second = {...response, response_id: 'r2', at: 3}
  const rows = [wake, wake, response, response, second, done, {...wake, kind: 'hostNotice'}]
  const [p] = report(rows).projects
  assert.equal(p.wakes.length, 1)
  assert.equal(p.wakes[0].responses, 2)
  assert.deepEqual(p.meanPerWake, {uncached: 40, cached: 20, output: 6})
  assert.equal(p.tickets[0].uncached, 40)
  assert.equal(p.meanPerCompleted.wake, 1)
  assert.doesNotMatch(JSON.stringify(p), /private-wake/)
})

test('missing counters invalidate affected wake, ticket and aggregate only', () => {
  const unknown = {...wake, id: 'unmeasured'}
  const [p] = report([wake, response, unknown, done, {...response, wake_id: null, response_id: 'r3'}]).projects
  assert.equal(p.all.missingUsageWakes, 1)
  assert.equal(p.unlinkedCoordinatorResponses, 1)
  assert.equal(p.wakes[0].uncached, 20)
  assert.equal(p.meanPerWake.uncached, null)
  assert.equal(p.meanPerCompleted.output, null)
  assert.equal(p.tickets[0].cached, null)
})

test('no guessing wake ownership across projects, tickets or roles', () => {
  for (const override of [{ticket: 'two'}, {role: 'worker'}, {project: 'b'}, {wake_id: ''}]) {
    assert.throws(() => report([wake, {...response, ...override}]))
  }
  assert.equal(report([done]).projects[0].meanPerWake.cached, null)
})
