"""Workspace paths, Cargo package roots and test fixture ownership."""

import json
import os
from pathlib import Path, PurePosixPath
import subprocess


def within(path, prefix):
    return path == prefix or path.startswith(f"{prefix}/")


def owns_test_path(path, target, root, test_directory):
    source = PurePosixPath(Path(target["src_path"]).relative_to(root).as_posix())
    if path == source.as_posix():
        return True
    # Cargo accepts both tests/name.rs and tests/name/main.rs. Either may
    # keep its private helpers and fixtures under tests/name/.
    if within(source.as_posix(), test_directory):
        folder = PurePosixPath(test_directory) / target["name"]
        return within(path, folder.as_posix())
    return False


def git_changed_paths(root, base):
    commit = subprocess.check_output(
        ["git", "rev-parse", "--verify", "--end-of-options", f"{base}^{{commit}}"], cwd=root
    ).strip().decode("ascii")
    commands = (
        ["git", "diff", "--name-only", "--no-renames", "--relative", "-z", commit, "--"],
        ["git", "ls-files", "--others", "--exclude-standard", "-z", "--"],
    )
    return {
        os.fsdecode(path).removeprefix(f"{root.name}/")
        for command in commands
        for path in subprocess.check_output(command, cwd=root.parent).split(b"\0")
        if path
    }


def workspace_packages(root):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=root
    ))
    return [p for p in metadata["packages"] if p["id"] in metadata["workspace_members"]]
