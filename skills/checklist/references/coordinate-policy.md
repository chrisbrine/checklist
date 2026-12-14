# Rule changes, blockers and comment mentions

Part of [coordination](coordinate.md).

Prefer a simple assignment preset (Claude coordinates/Codex works, Shared work, Codex-led) and explicit per-task exceptions. Change project rules with `policy_apply`: read `policy_get`, change only what is needed, send the complete policy with a reason. Agents may apply rule changes unless the owner set `agent_rule_changes=owner_only`; only the owner moves that switch. Use `policy_propose` when a change should be reviewed before it applies. Future-work mode preserves the current round's completion contract; checkpoint-active mode explicitly revises affected contracts and requires reconciliation. Current access revocations take effect immediately. Never promote your own role or silently change a running session's model/assignee. A project brief/pinned decision is inherited context; changed relevant human direction still needs a recorded disposition.

When current work is blocked, preserve the cause, claim safety and continuation context. After two identical failures, change approach or report the actual blocker; do not repeat unchanged communication/startup loops. Human-contact restrictions follow the project's policy, while incoming human direction remains visibly sourced from the human.


## Ordinary comment mentions

For an ordinary comment with tags, discover the actual preparation tool, prepare the exact body in its project/ticket/reply context, select exact candidates if ambiguous, then send using the returned token and unchanged body. Do not use disabled personal-assistant contact routes, a global worker catalog, a display-name guess, a prior native address or a previous author's route. Only conversations needed for that comment should be tagged. Replying/commenting grants no subscription. Refresh after `RECIPIENT_CHANGED`; retain command identities after unknown outcomes. Do not infer acknowledgment from pickup/transport or a prepared route.
