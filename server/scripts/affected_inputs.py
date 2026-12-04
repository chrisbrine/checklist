"""Discover repository files read from outside the Rust workspace."""

from collections import defaultdict
import posixpath
from pathlib import PurePosixPath
import re
import tomllib


CHECKOUT = "/@checkout"
WORKSPACE = "server"
TOKENS = re.compile(
    r'//[^\n]*|/\*|'
    r'(?P<raw>r(?P<hash>\#*)"(?s:.*?)"(?P=hash))|'
    r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])\'|'
    r'[a-zA-Z_][a-zA-Z_0-9]*|::|[^\s]'
)
COMMENT_MARKS = re.compile(r"/\*|\*/")
ESCAPE = re.compile(r"\\(?:u\{([\da-fA-F_]+)\}|x([\da-fA-F]{2})|(\n\s*)|(.))")
READS = {"read", "read_to_string", "read_dir", "open", "metadata", "symlink_metadata", "copy"}
C_BUILD_READS = {"file", "files", "include"}


def rust_tokens(source):
    offset = 0
    while match := TOKENS.search(source, offset):
        token = match[0]
        offset = match.end()
        if token == "/*":
            depth = 1
            while depth and (mark := COMMENT_MARKS.search(source, offset)):
                depth += 1 if mark[0] == "/*" else -1
                offset = mark.end()
        elif not token.startswith("//"):
            yield token


def literal(token):
    if token.startswith('"'):
        return ESCAPE.sub(decode_escape, token[1:-1])
    if token.startswith(('r"', 'r#')):
        first, last = token.index('"'), token.rindex('"')
        return token[first + 1:last]
    return None


def decode_escape(match):
    if code := match[1] or match[2]:
        return chr(int(code.replace("_", ""), 16))
    if match[3]:
        return ""
    return {"n": "\n", "r": "\r", "t": "\t", "0": "\0"}.get(match[4], match[4])


def arguments(tokens):
    depth = 0
    start = 0
    for index, token in enumerate(tokens):
        if token in "([{":
            depth += 1
        elif token in ")]}":
            if depth == 0:
                if index > start:
                    yield tokens[start:index], index
                return
            depth -= 1
        elif token == "," and not depth:
            yield tokens[start:index], index
            start = index + 1
    if start < len(tokens):
        yield tokens[start:], len(tokens)


class RustPaths:
    def __init__(self, origin, package):
        self.origin = origin
        self.package = joined(CHECKOUT, package)
        self.bindings = {}

    def value(self, tokens):
        if not tokens:
            return None
        first = tokens[0]
        if first == "&":
            return self.value(tokens[1:])
        value, end = self.atom(tokens)
        while tokens[end:end + 3] == [".", "join", "("]:
            segment, close = next(arguments(tokens[end + 3:]), ([], 0))
            suffix = self.value(segment)
            if value is None or suffix is None:
                return None
            value = joined(value, suffix)
            end += close + 4
        return value

    def atom(self, tokens):
        first = tokens[0]
        if tokens[:4] == ["std", "::", "path", "::"] and len(tokens) > 4:
            value, end = self.atom(tokens[4:])
            return value, end + 4
        if first in self.bindings:
            return self.bindings[first], 1
        if (text := literal(first)) is not None:
            return text, 1
        if first in {"env", "file", "concat"} and tokens[1:3] == ["!", "("]:
            args = [self.value(arg) for arg, _ in arguments(tokens[3:])]
            if first == "env" and args == ["CARGO_MANIFEST_DIR"]:
                return self.package, 6
            if first == "file":
                return joined(CHECKOUT, self.origin), 4
            if first == "concat" and all(arg is not None for arg in args):
                return "".join(args), closing_index(tokens, 3)
        if tokens[:4] in (["Path", "::", "new", "("], ["PathBuf", "::", "from", "("]):
            inner, end = next(arguments(tokens[4:]), ([], 0))
            return self.value(inner), end + 5
        return None, 1

    def include(self, tokens):
        args, _ = next(arguments(tokens), ([], 0))
        value = self.value(args)
        if value is None and args[:3] == ["concat", "!", "("]:
            # Allow Cargo-generated files and internal fixture macros. An
            # external dynamic prefix must be made static to enter the upload.
            prefix = ""
            for part, _ in arguments(args[3:]):
                if (segment := self.value(part)) is None:
                    break
                prefix += segment
            if prefix and external(joined(self.origin.parent.as_posix(), prefix)):
                raise ValueError(f"{self.origin}: external Rust include requires a static path")
        return value


def closing_index(tokens, start):
    return start + max((end for _, end in arguments(tokens[start:])), default=0) + 1


def joined(base, path):
    return posixpath.normpath(posixpath.join(str(base), str(path)))


def external(path):
    if path.startswith(f"{CHECKOUT}/"):
        path = path[len(CHECKOUT) + 1:]
    if path.startswith("/") or path in (".", "server") or path.startswith("server/"):
        return None
    if path == ".." or path.startswith("../"):
        raise ValueError("Rust build input escapes the repository")
    if any(mark in path for mark in ("\0", "\n", "\r", ":")):
        raise ValueError("External Rust build input has an unsupported path")
    return path


def initial_module_dir(origin):
    if origin.stem in {"lib", "main", "mod", "build"} or origin.parent.name in {
        "tests", "examples", "benches", "bin",
    }:
        return origin.parent
    return origin.with_suffix("")


def rust_references(source, origin, package, build_script, *, follow_modules=False):
    tokens = list(rust_tokens(source))
    paths = RustPaths(origin, package)
    modules = []
    depth = 0
    for index, token in enumerate(tokens):
        following = tokens[index + 1:index + 4]
        if token == "{" or token == "}":
            depth += 1 if token == "{" else -1
            if modules and depth < modules[-1][0]:
                modules.pop()
        elif token == "mod":
            if following[1:2] == ["{"]:
                modules.append((depth + 1, following[0]))
            elif follow_modules and following[1:2] == [";"]:
                yield from module_files(origin, modules, following[0])
        elif following[:2] == ["!", "("] and token in {"include", "include_bytes", "include_str"}:
            value = paths.include(tokens[index + 3:])
            if value is not None:
                yield joined(origin.parent, value), False
        elif (token == "path" and len(following) > 1 and following[0] == "="
              and path_attribute(tokens, index)):
            if value := literal(following[1]):
                for base in module_dirs(origin, modules, follow_modules and bool(modules)):
                    yield joined(base, value), False
        elif token == "let":
            capture_binding(paths, tokens, index)
        elif following[:1] == ["("] and (token in READS or build_script and token in C_BUILD_READS):
            yield from read_arguments(paths, tokens[index + 2:], directory=token in {"read_dir", "include"})
        elif build_script and "rerun-if-changed=" in token:
            if value := build_directive(paths, token, tokens[index + 1:]):
                yield joined(paths.package, value), True


def module_dirs(origin, modules, alternate):
    directory = initial_module_dir(origin)
    bases = {directory} if modules else {origin.parent}
    if alternate:
        # A Cargo target can name any root file. A module introduced by
        # #[path] can also have a different search directory from mod name;.
        bases.update((origin.parent, directory))
    names = [name for _, name in modules]
    return {base.joinpath(*names) for base in bases}


def module_files(origin, modules, name):
    for base in module_dirs(origin, modules, alternate=True):
        yield joined(base, f"{name}.rs"), False
        yield joined(base, f"{name}/mod.rs"), False


def checkout_relative(path):
    path = path.removeprefix(f"{CHECKOUT}/")
    if path.startswith(("/", "../")) or path in {".", "..", WORKSPACE}:
        return None
    if any(mark in path for mark in ("\0", "\n", "\r", ":")):
        return None
    return path


class TestInputs:
    """Index literal Rust inputs by the Cargo integration tests that compile them."""

    def __init__(self, root, package, targets):
        self.files = defaultdict(set)
        self.directories = defaultdict(set)
        parsed = {}
        for target, source in targets.items():
            entry = (PurePosixPath(root.name) / source).as_posix()
            for path, directory in test_references(root.parent, package, entry, parsed):
                mapping = self.directories if directory else self.files
                mapping[path.removeprefix(f"{root.name}/")].add(target)

    def for_path(self, path):
        targets = self.files.get(path, set()).copy()
        for directory, readers in self.directories.items():
            if path == directory or path.startswith(f"{directory}/"):
                targets.update(readers)
        return targets


def test_references(checkout, package, entry, parsed):
    checkout = checkout.resolve()
    pending = [entry]
    seen = set()
    while pending:
        source = pending.pop()
        if source in seen:
            continue
        seen.add(source)
        if source not in parsed:
            parsed[source] = read_test_references(checkout, package, source)
        for path, directory in parsed[source]:
            if (relative := checkout_relative(path)) is not None:
                yield relative, directory
                if relative.endswith(".rs") and not directory:
                    pending.append(relative)


def read_test_references(checkout, package, source):
    path = (checkout / source).resolve()
    if not path.is_relative_to(checkout):
        return ()
    try:
        content = path.read_text(encoding="utf-8")
    except (FileNotFoundError, NotADirectoryError, UnicodeDecodeError):
        return ()
    return tuple(rust_references(content, PurePosixPath(source), package, False, follow_modules=True))


def build_directive(paths, token, following):
    if (value := literal(token)) is None:
        return None
    directive = re.fullmatch(r"cargo:{1,2}rerun-if-changed=(.+)", value)
    if directive is None:
        return None
    if directive[1] == "{}" and following[:1] == [","]:
        argument, _ = next(arguments(following[1:]), ([], 0))
        return paths.value(argument)
    return directive[1]


def path_attribute(tokens, index):
    if tokens[index - 2:index] == ["#", "["]:
        return True
    if tokens[index - 1:index] != [","]:
        return False
    for start in range(index - 2, 0, -1):
        if tokens[start] in {"[", "]", ";", "{"}:
            return tokens[start - 1:start + 2] == ["#", "[", "cfg_attr"]
    return False


def capture_binding(paths, tokens, index):
    start = index + 1
    if tokens[start:start + 1] == ["mut"]:
        start += 1
    if tokens[start + 1:start + 2] == ["="]:
        name = tokens[start]
        # Path selectors only. An unrelated literal binding is harmless until
        # it is used in an input read.
        paths.bindings.pop(name, None)
        if (value := paths.value(tokens[start + 2:])) is not None:
            paths.bindings[name] = value


def read_arguments(paths, tokens, directory):
    args, _ = next(arguments(tokens), ([], 0))
    candidates = (item for item, _ in arguments(args[1:])) if args[:1] == ["["] else (args,)
    for candidate in candidates:
        if (value := paths.value(candidate)) is not None:
            yield joined(paths.package, value), directory


def package_root(origin, manifests):
    return next((folder for folder in origin.parents if folder in manifests), origin.parent)


def discover(sources, known_files, read_external):
    """Map external paths to their Rust origins. Read only candidate sources."""
    manifests = {
        PurePosixPath(name).parent: tomllib.loads(payload.decode())
        for name, payload in sources.items() if PurePosixPath(name).name == "Cargo.toml"
    }
    pending = {
        name: (payload, package_root(PurePosixPath(name), manifests))
        for name, payload in sources.items() if name.endswith(".rs")
    }
    external_inputs = defaultdict(set)
    scanned = set()

    def add_input(path, directory, origin, package):
        name = external(path)
        if name is None:
            return
        paths = [entry for entry in known_files if entry.startswith(f"{name}/")] if directory else []
        for entry in paths or [name]:
            if entry not in external_inputs:
                payload = read_external(entry, origin)
                if entry.endswith(".rs"):
                    pending[entry] = payload, package
            external_inputs[entry].add(origin)

    for folder, manifest in manifests.items():
        build = manifest.get("package", {}).get("build")
        if isinstance(build, str):
            add_input(joined(folder, build), False, str(folder / "Cargo.toml"), folder)
    while pending:
        name, (payload, package) = pending.popitem()
        if name in scanned:
            continue
        scanned.add(name)
        origin = PurePosixPath(name)
        build = manifests.get(package, {}).get("package", {}).get("build", "build.rs")
        build_script = isinstance(build, str) and name == joined(package, build)
        for path, directory in rust_references(payload.decode(), origin, package, build_script):
            add_input(path, directory, name, package)
    return dict(sorted(external_inputs.items()))
