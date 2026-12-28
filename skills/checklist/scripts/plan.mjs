// No network, host access, conversation bodies or credentials. Emit a single dispatch plan.
import {readFileSync} from 'node:fs'
import {planBurst} from './coordinator.mjs'

try {
  const input = JSON.parse(readFileSync(0, 'utf8'))
  console.log(JSON.stringify(planBurst(input)))
} catch {
  console.error('Check the project, event destinations and identifiers. No plan emitted.')
  process.exitCode = 1
}
