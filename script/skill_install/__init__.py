"""Modules behind `script/install_skill.py`, the Checklist worker skill installer (CL-423/CL-330).

The package reuses the skill package checks in the repository's `scripts/` folder.
"""
from pathlib import Path
import sys

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = str(REPO_ROOT / 'scripts')
if SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, SCRIPTS_DIR)
