import assert from 'node:assert/strict'
import test from 'node:test'
import {ticketStatuses} from '../../skills/checklist/scripts/reads.mjs'

const row = n => ({id: 'ticket' + n, key: 'EX-' + n, revision: n, status_name: 'Done'})
const first = row(1)
const second = row(2)
const keys = [second.key, first.key]
const page = (tasks, next_cursor = null) => ({tasks, total: 2, next_cursor, has_more: !!next_cursor})

test('one call preserves order, identity, duplicate requests and exact projection', async () => {
  let calls = 0
  const read = args => {
    calls++
    assert.deepEqual(args, {project_id: 'p', keys, archived: false, fields: ['status_name'], limit: 2})
    return page([first, second])
  }
  assert.deepEqual(await ticketStatuses(read, 'p', ['ex-2', ' EX-1 ', 'EX-2']), [second, first, second])
  assert.equal(calls, 1)
})

test('paging keeps archive and scope, no cross-project or broad fallback', async () => {
  const requests = []
  const read = args => {
    requests.push(args)
    return args.cursor ? page([second]) : page([first], 'next')
  }
  assert.deepEqual(await ticketStatuses(read, 'p', keys, true), [second, first])
  assert.equal(requests.length, 2)
  assert.equal(requests[0].archived, true)
  assert.deepEqual(requests[1], {...requests[0], cursor: 'next'})
  let calls = 0
  await assert.rejects(ticketStatuses(() => { calls++; throw Error('FORBIDDEN') }, 'p', keys), /FORBIDDEN/)
  assert.equal(calls, 1)
})

test('reject partial or ambiguous status before releasing any result', async () => {
  for (const value of [
    page([first]), page([first, row(3)]), page([first, first]),
    page([first, {...second, id: first.id}]), page([first, {...second, status_name: null}]),
    page([first, {...second, id: ' '}]), page([first, {...second, status_name: {}}]),
    page([first, {...second, revision: '2'}]), page([first], ' '),
    {...page([first, second]), total: 201}, page([], 'next'), {...page([first]), has_more: true},
  ]) await assert.rejects(ticketStatuses(() => value, 'p', keys))
})

test('empty, invalid and over-limit selectors never turn into unfiltered reads', async () => {
  let calls = 0
  const read = () => { calls++ }
  assert.deepEqual(await ticketStatuses(read, 'p', []), [])
  await assert.rejects(ticketStatuses(read, '', keys))
  await assert.rejects(ticketStatuses(read, ' ', keys))
  await assert.rejects(ticketStatuses(read, 'p', [' ']))
  await assert.rejects(ticketStatuses(read, 'p', Array.from({length: 201}, (_, i) => row(i).key)))
  assert.equal(calls, 0)
})
