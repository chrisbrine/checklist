#!/usr/bin/env python3
"""Supply 3I-D's store registration to rustc without changing the crate root."""
import os
import pathlib
import re
import subprocess
import sys

rustc, *arguments = sys.argv[1:]
suffix = "checklist-store/src/lib.rs"
root_indices = [i for i, arg in enumerate(arguments) if arg.endswith(suffix)]
if len(root_indices) == 1:
    index = root_indices[0]
    source = pathlib.Path(arguments[index]).resolve()
    contents = source.read_text()
    if not re.search(r"(?m)^pub mod importer;", contents):
        def explicit_path(match):
            name = match[2]
            module = source.with_name(f"{name}.rs")
            if not module.is_file():
                module = source.parent / name / "mod.rs"
            return f'#[path = "{module}"]\n{match[1]}mod {name};'

        contents = re.sub(
            r"(?m)^((?:pub(?:\([^)]*\))? )?)mod (\w+);$", explicit_path, contents
        )
        contents += f'\n#[path = "{source.parent / "importer/mod.rs"}"]\npub mod importer;\n'
        arguments[index] = "-"
        sys.exit(subprocess.run([rustc, *arguments], input=contents.encode(), check=False, close_fds=False).returncode)
os.execvp(rustc, [rustc, *arguments])
