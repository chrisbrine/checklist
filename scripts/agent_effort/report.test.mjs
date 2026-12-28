import test from 'node:test'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {compare, report} from './report.mjs'
import {replay} from './round.mjs'

const sample = replay('after')
const usage = sample.find(row => row.kind === 'usage')
const done = sample.at(-1)

test('a matched dispatch, resume, burst and review keeps failed checks and independent review', () => {
  const before = readFileSync(new URL('before.jsonl', import.meta.url), 'utf8').trim().split('\n')
    .map(line => JSON.parse(line))
  assert.deepEqual(before, replay('before'))
  const [{delta, after}] = compare(before, sample).comparison
  assert.equal(delta.start, -1)
  assert.equal(delta.checklist, -3)
  assert.equal(delta.fullRead, -3)
  assert.equal(delta.notice, -2)
  assert.equal(delta.hostNotice, 0)
  assert.equal(delta.failedCheck, 0)
  assert.equal(delta.rework, 0)
  assert.equal(after.byModelRole.find(row => row.role === 'reviewer').all.start, 1)
  assert.equal(after.tickets[0].uncached, 272)
  assert.equal(after.meanPerCompleted.uncached, 272)
})

test('comparison detects extra responses and rejects unmatched work', () => {
  assert.equal(compare(sample, sample).comparison[0].delta.uncached, 0)
  assert.equal(compare(sample, replay('noisy')).comparison[0].delta.uncached, 40)
  assert.throws(() => compare(sample, sample.slice(0, -1)))
})

test('replayed response, duplicate closure and archived child count once', () => {
  const archived = {...usage, archived: true, body: 'sensitive', secret: 'private'}
  const data = report([usage, archived, {...usage, id: 'retry'}, done, {...done, id: 'again'}])
  const [p] = data.projects
  assert.equal(p.completed, 1)
  assert.equal(p.all.responses, 2)
  assert.equal(p.all.uncached, 200)
  assert.doesNotMatch(JSON.stringify(data), /sensitive|private|retry|board|"one"/)
  assert.throws(() => report([usage, {...usage, output: 123}]))
})

test('shared, incomplete and unattributed work stays outside per-ticket means', () => {
  const data = report([usage, done, {...usage, id: 'b', ticket: 'active'},
    {...usage, id: 'c', ticket: null, output: undefined, at: undefined}])
  const [p] = data.projects
  assert.equal(p.unassigned.responses, 1)
  assert.equal(p.unfinished.responses, 1)
  assert.equal(p.all.output, null)
  assert.equal(p.all.elapsedMs, null)
  assert.equal(p.meanPerCompleted.uncached, 100)
  assert.equal(p.all.uncached, 300)
  assert.equal(data.partial, true)
  assert.equal(report([done]).projects[0].all.uncached, null)
  assert.equal(report([usage]).projects[0].meanPerCompleted.cached, null)
})

test('project, model and role groups do not count one joint ticket twice', () => {
  const [p, other] = report([usage, {...usage, id: 'z', role: 'reviewer', model: 'second'},
    done, {...usage, project: 'different'}], false).projects
  assert.equal(p.completed, 1)
  assert.equal(p.byModelRole.length, 2)
  assert.equal(other.completed, 0)
  assert.equal(p.tickets[0].output, 20)
  assert.throws(() => report([{...usage, cached: -1}]))
})

test('Codex counters separate cache reads and reject incoherent usage', () => {
  const event = {...usage, kind: 'codex', response_id: 'private-id',
    usage: {input_tokens: 150, cached_input_tokens: 100, output_tokens: 20}}
  const [p] = report([event, event, done]).projects
  assert.equal(p.all.uncached, 50)
  assert.equal(p.all.cached, 100)
  assert.equal(p.all.output, 20)
  assert.doesNotMatch(JSON.stringify(p), /private-id/)
  assert.throws(() => report([{...event, usage: {...event.usage, input_tokens: 99}}]))
})

test('missing ticket usage cannot become zero in completed means or deltas', () => {
  const second = {ticket: 'two', role: 'worker', model: usage.model}
  const missing = [usage, {...done, role: 'worker'}, {...second, id: 's2', project: usage.project,
    kind: 'start', at: 1}, {...done, ...second, id: 'd2'}]
  const known = [...missing, {...usage, ...second, id: 'u2', uncached: 0, cached: 0, output: 0}]
  const [p] = report(missing, false).projects
  assert.deepEqual(p.tickets.map(t => t.uncached), [100, null])
  for (const group of [p, p.byModelRole[0]]) {
    assert.equal(group.completed, 2)
    assert.equal(group.completedTotals.responses, 1)
    assert.equal(group.completedTotals.missingUsageTickets, 1)
    for (const name of ['uncached', 'cached', 'output']) {
      assert.equal(group.all[name], null)
      assert.equal(group.completedTotals[name], null)
      assert.equal(group.meanPerCompleted[name], null)
    }
  }
  const [pair] = compare(missing, known, false).comparison
  assert.equal(pair.delta.uncached, null)
  assert.equal(pair.after.meanPerCompleted.uncached, 50)
  assert.equal(pair.after.all.missingUsageTickets, 0)
  const [onlyDone] = report(missing.filter(row => row.kind !== 'start')).projects
  assert.equal(onlyDone.byModelRole[0].meanPerCompleted.uncached, null)
})

test('a worker response cannot cover an unmeasured reviewer or ambiguous child starts', () => {
  const start = {...usage, kind: 'start', id: 'review', role: 'reviewer'}
  const missing = [usage, start, done]
  const known = [...missing, {...usage, id: 'answer', role: 'reviewer', uncached: 120}]
  const [row] = compare(known, missing, false).comparison
  assert.equal(row.delta.uncached, null)
  assert.equal(row.after.all.missingUsageRuns, 1)
  assert.equal(row.before.all.uncached, 220)
  const starts = ['first', 'second'].map(id => ({...start, id, run_id: id}))
  const observed = starts.map(s => ({...s, kind: 'usage', uncached: 0}))
  assert.equal(report([...starts, ...observed]).projects[0].all.uncached, 0)
  assert.equal(report([...starts, ...observed.slice(1)]).projects[0].all.uncached, null)
})

test('requesting a complete export cannot mask unknown run totals', () => {
  const result = compare(replay('before'), sample, false)
  assert.equal(result.partial, true)
  assert.ok(result.comparison[0].before.observedUsage.uncached > 0)
  assert.equal(result.comparison[0].delta.uncached, null)
  assert.equal(compare(sample, sample, false).partial, false)
})
