"""Path boundaries for Cargo test targets and their private fixture folders."""

from pathlib import Path, PurePosixPath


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
