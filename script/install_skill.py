#!/usr/bin/env python3
"""Install and diagnose the Checklist worker skill for Claude, Codex and Gemini (CL-423/CL-330).

Discovery routes; a route is available only when its host folder exists:
- Claude: `~/.claude/skills/checklist` (needs `~/.claude`).
- Codex: `~/.agents/skills/checklist` or `~/.codex/skills/checklist`. Codex reads both, so
  an existing copy is managed where it is and a second copy is only reported; a new copy
  goes to `~/.agents` when that folder exists, otherwise to `~/.codex`.
- Gemini/Antigravity: `~/.gemini/config/skills/checklist` (needs `~/.gemini/config`); T3
  Antigravity profiles whose `config/skills` links to that folder are counted.

Rules for each target folder:
- No folder: install.
- A receipt whose files still match it: replace (or `current` when the files,
  manifest and server contract already equal the source).
- A receipt whose files differ: the user changed the copy; skip and report.
- No receipt and `SKILL.md` front matter says `name: checklist`: replace,
  even if the copy was changed; the old copy goes to the Trash. The changed
  copy is kept rule applies once a receipt exists.
- An old folder moves to the Trash with a unique name; nothing is deleted.
  The Trash is `/workspaces/.trash/` in containers and `~/.Trash` on macOS.
  A read-only old folder gives a read-only new copy.
- A missing skill never starts another runtime or changes permissions.

Each receipt records the installer, source, skill version, digest, server contract,
linked references and file hashes; the installed manifest is verified after each copy.
`--status` and `--preview` read only; `--apply` changes the available targets. Recovery
instructions name this installer and the source by absolute path, so they work from any folder.
Exit 0 when no target failed, 1 on failure (or drift with `--fail-on-drift`), 2 on bad source.
"""
import sys

from skill_install.cli import main

if __name__ == '__main__':
    sys.exit(main(description=__doc__))
