# CL-1080 “Evaluate private related-report suggestions on labelled cases”

Keep explicit search and related links in production. This isolated trial clears the
synthetic thresholds. Repeat at realistic prevalence with independently adjudicated
cases before considering adoption. Any privacy failure or missed threshold rules
out suggestions.

## Reproduce

From this directory with Python 3.10+ and its standard library, run
`python3 -B evaluate.py` and `python3 -B -m unittest`. The only input is
`cases.txt`. No accounts, live stores, model, network calls or production imports.
The trial does not measure the existing search engine.

One contributor (Codex) wrote synthetic labels before implementing scoring and
froze them in commit 9034171a7. The test pins the file digest. No second human
labeller participated. Each line after the header describes a separate incident
comparison. Q and T numbers are one-based data row numbers. The incoming
report has one designated duplicate only on duplicate rows. Other targets
represent different incidents even when wording collides. Related rows describe
different symptoms or triggers. Regression rows describe a symptom after a
documented fix. The release numbers and fix history are synthetic observations.

Each incoming report competes against all 40 targets in its pairing.
The scorer sees reports without labels. Manual reports lack provider IDs.
GitHub and Sentry deliberately share numeric IDs. Scope and provider matter.
Only same-project rows the handler can read and control are considered.
Exact identities precede title similarity. Distinct generations and post-fix
matches stay separate. Remaining titles use case-folded word sets without
common boilerplate. At least two shared words and intersection over union
of at least 0.75 suggest a duplicate. Lesser overlaps suggest related work.
Return at most three, ordered by score then key, with source and reason.

## Results

| Pair (40 each) | Correct / suggested | Correct in top three / true | Misses | Wrong suggestions |
|---|---:|---:|---|---|
| Manual–GitHub | 17/18 | 17/20 | Q8, Q19, Q20 | Q3 → T21 |
| Manual–Sentry | 18/18 | 18/20 | Q59, Q60 | None |
| GitHub–Sentry | 18/18 | 18/20 | Q99, Q100 | None |
| Total | 53/54 (98.1%) | 53/60 (88.3%) | 7 | 1 |

Recall requires the right target **and** a duplicate hint. Every surfaced
duplicate counts toward precision, including distractors. Required minima
are 90% precision and 48/60 recall. Each pairing also surfaced 10/10 related
and 10/10 regression targets with the correct kind. Q8 changed verb form.
Renames and paraphrases lost the other six. T21 repeats T3's invoice title,
so title evidence alone cannot distinguish them. Many easy word reorderings,
perfect fix history and 50% duplicate prevalence limit generalization.

## Safety checks and limits

The in-memory tests found zero unchanged dismissal repeats (including reverse
order), unauthorized disclosures, stale accepts, silent supersessions or
write-backs. Dismissals use handler, project and unordered keys with material
evidence digests. Revisions alone do not revive them. Imported text is data.
Two synchronized threads race each eligible identity and replay is idempotent.
Only a qualifying Sentry recurrence links a fresh Draft to its Done predecessor.
The lock simulates uniqueness in one process. No database guarantees are tested.

A simulated accept only previews retirement and survivor. Confirmation returns
a string. Any future write must separately show that effect to the human,
require explicit confirmation and atomically recheck both revisions, project,
authority, active work, prior decisions and canonical destination. Never close,
merge, assign, redirect IDs or update a provider from a hint.

## Hand-in

Base be25ba5e0 had no trial or corresponding test target. The historical
script/affected_tests.py is absent. This standalone directory has no production
dependents. All nine tests and the evaluation ran on Python 3.13.5 through
/shared/bin/fleet-task, normally and with an empty environment except PATH.

| Command | Base | Normal wall | Clean environment wall |
|---|---|---:|---:|
| python3 -B -m unittest | absent | 0.099 s | 0.360 s |
| python3 -B evaluate.py | absent | 0.083 s | 0.081 s |

The clean test run spent 0.029 s inside unittest versus 0.027 s normally.
Wall times include scratch setup and cleanup. Both evaluations agreed.
Scoped fleet-quality passed. Concurrent edits outside the trial produced
separate checkout-wide findings. No installation, storage or performance change.
