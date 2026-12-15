"""Where Claude, Codex and Gemini/Antigravity discover user skills on this host (CL-330).

A route is available only when its host folder exists, so nothing is installed for a host
that is not set up. Codex reads both `~/.agents/skills` and `~/.codex/skills`: an existing
copy is managed where it is, a second copy is only reported, and a new copy goes to
`~/.agents` when that folder exists, otherwise to `~/.codex`.
"""
from pathlib import Path
import re

import skill_manifest

from .common import SkillError, tree_files

HOSTS = ('claude', 'codex', 'gemini')
HEX64 = re.compile(r'^[0-9a-f]{64}$')
CLAUDE_ROOT = Path('.claude')
CLAUDE_TARGET = Path('.claude/skills/checklist')
CODEX_ROUTES = (
    ('codex_user_agent_skills', Path('.agents'), Path('.agents/skills/checklist')),
    ('codex_home_skills', Path('.codex'), Path('.codex/skills/checklist')),
)
GEMINI_ROOT = Path('.gemini/config')
GEMINI_TARGET = Path('.gemini/config/skills/checklist')
GEMINI_ROUTE = 'gemini_antigravity_skills'
T3_ANTIGRAVITY = Path('.t3/userdata/providers/antigravity')


def present(path):
    return path.exists() or path.is_symlink()


def route(name, target, available, root_present, reason=None):
    info = {
        'discovery_route': name,
        'target': target,
        'route_available': available,
        'host_root_present': root_present,
    }
    if reason:
        info['unavailable_reason'] = reason
    return info


def observe_copy(path):
    """Read-only facts about a skill copy that this run does not manage."""
    observation = {'path': str(path), 'present': True, 'is_symlink': path.is_symlink()}
    if path.is_dir():
        observation['skill_name'] = skill_manifest.skill_name(path)
        try:
            observation['digest'] = skill_manifest.manifest_digest(tree_files(path.resolve()))
        except (OSError, SkillError):
            observation['digest'] = None
    return observation


def discover_claude(home):
    root_present = (home / CLAUDE_ROOT).is_dir()
    reason = None if root_present else 'the Claude folder ~/.claude is not present on this host'
    return route('claude_user_skills', home / CLAUDE_TARGET, root_present, root_present, reason)


def discover_codex(home):
    routes = [(name, home / root, home / target) for name, root, target in CODEX_ROUTES]
    existing = [entry for entry in routes if present(entry[2])]
    rooted = [entry for entry in routes if entry[1].is_dir()]
    name, _, target = (existing or rooted or routes)[0]
    available = bool(existing or rooted)
    reason = None if available else 'the Codex folders ~/.agents and ~/.codex are not present on this host'
    info = route(name, target, available, bool(rooted), reason)
    if len(existing) > 1:
        info['duplicate_discovery'] = observe_copy(existing[1][2])
    return info


def discover_gemini(home):
    config_root = home / GEMINI_ROOT
    skills_root = config_root / 'skills'
    target = home / GEMINI_TARGET
    if not config_root.is_dir():
        reason = 'the Gemini/Antigravity folder ~/.gemini/config is not present on this host'
        info = route(GEMINI_ROUTE, target, False, False, reason)
    elif present(skills_root) and not skills_root.is_dir():
        reason = 'the Gemini/Antigravity skills path ~/.gemini/config/skills is not a usable folder'
        info = route(GEMINI_ROUTE, target, False, True, reason)
    else:
        info = route(GEMINI_ROUTE, target, True, True)
    profiles = inspect_t3_antigravity(home, skills_root)
    if profiles:
        info['t3_profiles'] = profiles
    return info


def inspect_t3_antigravity(home, global_skills):
    """Count T3 Antigravity profiles whose `config/skills` links to the global skills folder."""
    root = home / T3_ANTIGRAVITY
    if not root.is_dir():
        return None
    resolved = global_skills.resolve() if global_skills.exists() else None
    counts = {'total': 0, 'linked_to_global': 0, 'unlinked': 0, 'unlinked_with_checklist': 0}
    for entry in sorted(root.iterdir()):
        if not (HEX64.match(entry.name) and entry.is_dir()):
            continue
        counts['total'] += 1
        skills_dir = entry / 'config/skills'
        if resolved is not None and skills_dir.exists() and skills_dir.resolve() == resolved:
            counts['linked_to_global'] += 1
        else:
            counts['unlinked'] += 1
            counts['unlinked_with_checklist'] += int((skills_dir / 'checklist/SKILL.md').is_file())
    return counts if counts['total'] else None


DISCOVERERS = {'claude': discover_claude, 'codex': discover_codex, 'gemini': discover_gemini}


def discover_host(host, home):
    """The managed target folder and route facts for one host; reads only."""
    return DISCOVERERS[host](home)
