# Recommended practices

These are recommendations, not requirements. They come from measured lessons in projects that run their work through Checklist. A project's own rules, its owner's decisions and the product invariants always come first. Use a practice when it fits the project; record in the project's own policy any practice that the project adopts as a rule.

## Parts

- Pre-submit checks and helper briefs below.
- [Measurements, diagnosis, storage and tests](recommended-practices-checks.md).
- [Reviews, rework and process measurement](recommended-practices-rounds.md).

## Before you submit

**Match the evidence to the wording of each acceptance item.** Read each item and name the evidence kind it asks for: an observation on the exact installed build, both appearances, a before and an after measurement, a native display, or an automated test. Attach that kind, or state the limit in plain words. *Why:* a reviewer returns `evidence_missing` when the kind does not match, and each return costs a full round. *Example:* an item that says "light and dark" needs captures in both appearances; a light-only capture with a note is a limit, not a pass.

**Use a pre-submit check.** Run a small script on the packet before `work_submit`. It can refuse a runner report that marks an item FAIL or INCONCLUSIVE without a stated limit, an item that asks for an installed or native observation without a runner report, and a hand-in that has no base timing next to its final timing. *Why:* a refusal before submit costs minutes; a review return costs a round. *Example:* the script finds a `null` base wall time in a hand-in's timing file and blocks the submit until the base run is added.

**Search every document before a rule-text submit.** When a ticket changes a rule, search all tracked documents, skills and user-visible catalog text for the old wording, and fix every copy in the same change. *Why:* one stale copy in another file causes the same rejection again. *Example:* a routing rule changed in the contract still appeared in two skill references; a plain text search for the old phrase would have found both before the first submit.

## Helper sessions and runners

**Give each brief one meaning.** Name one base commit, one workspace and one evidence folder. When the shared rules forbid an action that the task needs, say explicitly in the task that this action is authorized and why. Start a session only after its brief file exists and is not empty. *Why:* a helper that reads two conflicting instructions stops or guesses, and the run is lost. *Example:* a brief whose shared rules said "do not replace a slot" and whose task said "create the slot with --replace" stopped two runners at setup.

**Give exact inputs.** Name the earlier reports to read, the evidence to carry with its original producer, and the cases to rerun. *Why:* a runner that must guess repeats finished work or skips a case. *Example:* "read the round's earlier report for this ticket, carry its passing items, and rerun only items 2 and 4."
