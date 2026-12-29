"""ES-module import/export parser for offline web bundling."""

import re

from bundle_js_tokens import REGEX_PREV, STMT_KEYWORDS, scan_tokens, step_depth

WORD_KINDS = ("ident", "kw_expr", "kw_ctrl")


def _skip_expr_until(tokens, idx, stop_kinds):
    depth = 0
    while idx < len(tokens):
        kind = tokens[idx][0]
        if depth == 0 and kind in stop_kinds:
            return idx
        depth = step_depth(depth, kind)
        idx += 1
    return idx


def _object_entry_name(tokens, idx, names):
    if tokens[idx][0] == "[":
        return _skip_expr_until(tokens, idx + 1, {"]"}) + 1
    if idx + 1 < len(tokens) and tokens[idx + 1][0] == ":":
        return idx + 1
    if tokens[idx][0] in WORD_KINDS:
        names.append(tokens[idx][3])
    return idx + 1


def _extract_object_pattern(tokens, idx, names):
    idx += 1
    while idx < len(tokens) and tokens[idx][0] != "}":
        if tokens[idx][0] in (",", "."):
            idx += 1
            continue
        idx = _object_entry_name(tokens, idx, names)
        if idx < len(tokens) and tokens[idx][0] == ":":
            idx = _extract_binding(tokens, idx + 1, names)
        if idx < len(tokens) and tokens[idx][0] == "=":
            idx = _skip_expr_until(tokens, idx + 1, {",", "}"})
    return idx + 1 if idx < len(tokens) else idx


def _extract_binding(tokens, idx, names):
    if idx >= len(tokens):
        return idx
    kind = tokens[idx][0]
    if kind == "{":
        return _extract_object_pattern(tokens, idx, names)
    if kind == "[":
        idx += 1
        while idx < len(tokens) and tokens[idx][0] != "]":
            if tokens[idx][0] in (",", "."):
                idx += 1
                continue
            idx = _extract_binding(tokens, idx, names)
            if idx < len(tokens) and tokens[idx][0] == "=":
                idx = _skip_expr_until(tokens, idx + 1, {",", "]"})
        return idx + 1 if idx < len(tokens) else idx
    if kind in WORD_KINDS:
        names.append(tokens[idx][3])
        return idx + 1
    return idx


def _is_asi_break(src, tokens, idx):
    if idx == 0:
        return False
    prev = tokens[idx - 1]
    return "\n" in src[prev[2]:tokens[idx][1]] and prev[0] not in REGEX_PREV and tokens[idx][3] in STMT_KEYWORDS


def _extract_var_exports(src, tokens, idx):
    names, depth, expect_name = [], 0, True
    while idx < len(tokens):
        kind, _, _, text = tokens[idx]
        if depth == 0 and expect_name:
            if kind in ("{", "["):
                idx = _extract_binding(tokens, idx, names)
                expect_name = False
                continue
            if kind == "ident":
                names.append(text)
                expect_name = False
                idx += 1
                continue
        if depth == 0 and kind == ",":
            expect_name = True
        elif depth == 0 and (kind == ";" or _is_asi_break(src, tokens, idx)):
            break
        else:
            depth = step_depth(depth, kind)
        idx += 1
    return names


def _parse_specifiers(text):
    specs = []
    for raw in text.strip().strip("{}").split(","):
        part = raw.strip()
        if not part:
            continue
        left, right = [piece.strip() for piece in part.split(" as ", 1)] if " as " in part else (part, part)
        specs.append((left, right))
    return specs


def _find_stmt_end(src, tokens, idx):
    depth = 0
    while idx < len(tokens):
        kind, _, end, _ = tokens[idx]
        if kind in ("(", "[", "{"):
            depth += 1
        elif kind in (")", "]", "}"):
            depth = max(0, depth - 1)
        elif depth == 0 and kind == ";":
            return idx + 1, end
        elif depth == 0 and kind == "str":
            nxt = tokens[idx + 1] if idx + 1 < len(tokens) else None
            return (idx + 2, nxt[2]) if nxt and nxt[0] == ";" else (idx + 1, end)
        idx += 1
    return len(tokens), len(src)


def _parse_import_clause(clause):
    if clause.startswith("{"):
        return _parse_specifiers(clause)
    if clause.startswith("*"):
        return [("*", clause.split(" as ", 1)[1].strip())]
    if "," in clause:
        default_name, rest = clause.split(",", 1)
        return [("default", default_name.strip()), *_parse_specifiers(rest)]
    return [("default", clause)]


def _parse_import_stmt(src, tokens, idx):
    start = tokens[idx][1]
    end_idx, end_pos = _find_stmt_end(src, tokens, idx + 1)
    stmt = src[start:end_pos]
    m = re.match(r"""^import\s+([\s\S]+?)\s+from\s+["']([^"']+)["']\s*;?$""", stmt)
    if m:
        return end_idx, (start, end_pos, m.group(2), _parse_import_clause(m.group(1).strip()))
    side = re.match(r"""^import\s+["']([^"']+)["']\s*;?$""", stmt)
    if side:
        return end_idx, (start, end_pos, side.group(1), [])
    raise ValueError(f"unsupported import syntax: {stmt[:80]}")


def _parse_export_decl(src, tokens, idx, start, nxt):
    if nxt[3] in ("let", "var"):
        raise ValueError(f"mutable live-binding export 'export {nxt[3]}' is not supported at {start}")
    if nxt[3] == "const":
        names = _extract_var_exports(src, tokens, idx + 2)
        return idx + 2, ("export_decl", start, nxt[1], "const", [(name, name) for name in names])
    offset = 3 if nxt[3] == "async" else 2 if nxt[3] in ("function", "class") else 0
    if offset:
        name_idx = idx + offset + (1 if tokens[idx + offset][0] == "*" else 0)
        name = tokens[name_idx][3]
        return name_idx + 1, ("export_decl", start, nxt[1], "const", [(name, name)])
    raise ValueError(f"unsupported export at {start}: {src[start:start + 60]}")


def _parse_export_stmt(src, tokens, idx):
    start, nxt = tokens[idx][1], tokens[idx + 1]
    if nxt[0] == "{":
        end_idx, end_pos = _find_stmt_end(src, tokens, idx + 1)
        m = re.match(r"""^export\s*(\{[\s\S]*?\})\s*(?:from\s*["']([^"']+)["'])?\s*;?$""", src[start:end_pos])
        if not m:
            raise ValueError(f"unsupported export list: {src[start:start + 60]}")
        kind = "reexport" if m.group(2) else "export_list"
        return end_idx, (kind, start, end_pos, m.group(2), _parse_specifiers(m.group(1)))
    if nxt[0] == "*":
        end_idx, end_pos = _find_stmt_end(src, tokens, idx + 1)
        m = re.match(r"""^export\s*\*\s*from\s*["']([^"']+)["']\s*;?$""", src[start:end_pos])
        if not m:
            raise ValueError(f"unsupported export star: {src[start:start + 60]}")
        return end_idx, ("export_star", start, end_pos, m.group(1), [])
    return _parse_export_decl(src, tokens, idx, start, nxt)


def _dynamic_target(tokens, idx):
    if idx + 3 >= len(tokens):
        return None
    if tokens[idx][3] == "import" and tokens[idx + 1][0] == "(" and tokens[idx + 2][0] == "str":
        target = tokens[idx + 2][3][1:-1]
        return target[2:] if target.startswith("./") else None
    return None


def _is_static_import(tokens, idx):
    return tokens[idx][3] == "import" and idx + 1 < len(tokens) and tokens[idx + 1][0] not in ("(", ".")


def _collect_static_deps(imports, exports):
    deps = [imp[2][2:] for imp in imports if imp[2].startswith("./")]
    deps.extend(exp[3][2:] for exp in exports if exp[0] in ("reexport", "export_star") and exp[3].startswith("./"))
    return list(dict.fromkeys(deps))


def _check_mutable_exports(name, exports, top_mut):
    for exp in exports:
        if exp[0] == "export_list":
            mut = [orig for orig, _ in exp[4] if orig in top_mut]
            if mut:
                raise ValueError(f"mutable live-binding export {mut!r} in {name} is not supported")


def parse_module(name, src):
    """Parse top-level ES imports, exports and dynamic imports for one module."""
    tokens = scan_tokens(src)
    imports, exports, dynamic_deps, top_mut = [], [], [], set()
    depth, idx = 0, 0
    while idx < len(tokens):
        kind, _, _, text = tokens[idx]
        if depth == 0 and _is_static_import(tokens, idx):
            idx, imp = _parse_import_stmt(src, tokens, idx)
            imports.append(imp)
            continue
        if depth == 0 and text == "export":
            idx, exp = _parse_export_stmt(src, tokens, idx)
            exports.append(exp)
            continue
        if depth == 0 and text in ("let", "var"):
            top_mut.update(_extract_var_exports(src, tokens, idx + 1))
        target = _dynamic_target(tokens, idx)
        if target:
            dynamic_deps.append(target)
        depth = step_depth(depth, kind)
        idx += 1
    _check_mutable_exports(name, exports, top_mut)
    return {
        "name": name, "src": src, "imports": imports, "exports": exports,
        "static_deps": _collect_static_deps(imports, exports), "dynamic_deps": list(dict.fromkeys(dynamic_deps)),
    }
