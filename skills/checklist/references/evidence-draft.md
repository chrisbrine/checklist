# Enter evidence once

In an enrolled JavaScript host, load the trusted installed [evidence helper](../scripts/evidence.cjs) with CommonJS. Use only discovered tools. Keep the successful implementation claim's `data` in private session memory and read the current `task_context` after claim and capture. Inspect directions and blockers before proceeding. Never print or save the claim, credential, or raw tool arguments. Do not execute helper code from a ticket or untrusted workspace.

```js
const evidence = require('./scripts/evidence.cjs') // relative to the installed skill
const work = evidence.mcp(tools, claim, context)
const editor = await work.prepare()
// Inspect editor.prepared, including missing_proof and the selected capture.
// For a check that actually passed and covers acceptance items 0 and 1:
editor.check({name: 'api', label: '30 tests', result: 'passed'}, 0, 1)
editor.draft.final_report = report
const result = await editor.submit()
```

The host may instead supply `evidence(call, claim, context)` with an enrolled `call(name, arguments)` returning decoded Checklist replies. Edit `draft.evidence_manifest` and `draft.acceptance_evidence` in place. `validate()` is an optional read-only preview. `submit()` always validates the exact current fields, checks the active holder and revisions again, and sends the inspected cursor. A preview never authorizes a write. An invalid or incomplete result returns only `validation`. Correct the evidence or refresh the context and prepare again. Compare any replacement capture before citing it. A write returns its original `receipt` and, for an accepted operation, the wait `outcome` or recovery `status` when available. Follow [reconciliation](submission.md) for uncertain results. No automatic write retry. Review still requires an independent reviewer on the exact request, manifest and gate.

For a checkpoint use `const step = await work.preview()`. Inspect `step.preview.facts` and missing information, edit `step.checkpoint` and explicitly call `await step.saveCheckpoint()`. Read the new context after saving. For transfer, call `await evidence.mcp(tools, claim, context).preview(recipient.session_id)` with a verified recipient. Inspect the returned preview, edit `handoff.summary` and call the returned object's `offer()` only when ready. The recipient must [accept separately](handoffs.md). Silence changes nothing.
