# Recommended practices: reviews, rework and process measurement

Part of [recommended practices](recommended-practices.md).

## Reviews and rework

**Recheck only what failed.** Carry passing items with their original producer, target and hash. Rerun failed, inconclusive and materially affected cases only. *Why:* rerunning passing work costs time and adds no evidence. *Example:* after a fix to one acceptance item, rerun that item's cases and attach the earlier passes with their original reports.

**Batch rework.** Start each rework when its verdict arrives, and put it in the next combined round with the open work. *Why:* one combined build, test and review wave costs less than one per ticket. *Example:* three returned tickets and two new ones go into the same next round instead of three single-ticket rounds.

**Link for order, not for completion, when that is the need.** When a ticket needs only the implementation of another ticket, use an ordering-only link. *Why:* a required link makes the dependent ticket wait for the other ticket's whole review. *Example:* an import ticket that needs the backup code present links to the backup ticket as ordering-only and starts once that code is in the integration base.

## Measure the process

**Count round trips by cause each round.** Record each return (reject, `evidence_missing`, blocked) with its cause. Fix the most frequent cause first, in a check or a script, not only in a note. *Why:* the same cause returns until a check stops it. *Example:* after two returns for a missing base timing, the team added that check to the pre-submit script.
