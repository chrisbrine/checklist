# Combined build rounds

Part of [coordination](coordinate.md). Next: [qualification runs, build scopes and round names](coordinate-rounds-builds.md).

At every completed build/round/check boundary, also save a
`python3 script/clean_builds.py --preview` report. Apply eligible authorized
retirement to the Trash with explicit `--keep PATH` entries for all assigned idle
slots, unfinished hand-ins and retained qualification copies. The install hook
handles old captured outputs and legacy scratch; the command handles remaining
builds, evidence whose owning tickets are all Done, and unused test slots. It
retains unknown identities/statuses/use and never stops a running slot. For an
owned bounded check, save external evidence and use `check --destroy-after-check`
or destroy its slot after the GUI closes; retain promotion slots until finished.
See [local cleanup](../../../docs/monorepo-workspace.md#local-build-and-hand-in-cleanup).
Register every new folder with its tickets when you create it (CL-359): `clean_scratch.py --mark ... --ticket KEY` for work folders, `build_and_run.sh --stage --ticket KEY` for build folders, `test_instances.py create --ticket KEY` for slot store copies, `measure_build_times.py --ticket KEY` for qualification caches and `python3 script/evidence_folder.py new --ticket KEY NAME` for hand-in and round evidence folders under `.local/evidence` (`--existing` registers one that exists). `CHECKLIST_TICKETS=CL-1,CL-2` supplies the keys to all of them. The tools refuse a folder without keys; `clean_builds.py` lists the remaining unregistered folders in its summary.
Each install is a round boundary: the post-install hook of `build_and_run.sh` runs the `--release-done` step for the installing session in the foreground of the install (CL-372), so finished tickets' folders are released without a manual step; open tickets' folders stay, and the next apply keeps folders that a running process uses.
At each round boundary, run `python3 script/clean_scratch.py --release-done` (again, for sessions other than the installer), then `python3 script/clean_builds.py --apply --evidence-notes <round evidence>/evidence-notes.jsonl --post-notes` and the `clean_scratch.py --apply` step (CL-359); no manual Trash step is needed.
This complements the session scratch cleanup below; neither command authorizes
retiring an active pass or its evidence.
