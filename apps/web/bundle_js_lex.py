"""Minimal JS lexer and ES-module import/export parser for offline web bundling."""

import re

REGEX_PREV = {
    "start", "kw_expr", "(", "[", "{", ",", ";", ":", "=", "?", "!", "~",
    "&", "|", "^", "+", "-", "*", "/", "%", "<", ">", "=>",
}
EXPR_KEYWORDS = {
    "return", "throw", "case", "in", "of", "typeof", "void", "delete",
    "new", "await", "yield", "else", "do",
}
STMT_KEYWORDS = {"import", "export", "const", "let", "var", "function", "class", "async", "if", "for", "while", "try"}


def _skip_string(src, i):
    quote, n = src[i], len(src)
    i += 1
    while i < n:
        ch = src[i]
        if ch == "\\":
            i += 2
        elif ch == quote:
            return i + 1
        else:
            i += 1
    return n


def _skip_template(src, i):
    i, n = i + 1, len(src)
    while i < n:
        ch = src[i]
        if ch == "\\":
            i += 2
        elif ch == "`":
            return i + 1
        elif src.startswith("${", i):
            i = _skip_balanced_brace(src, i + 2)
        else:
            i += 1
    return n


def _skip_balanced_brace(src, i):
    depth, prev, n = 1, "start", len(src)
    while i < n and depth > 0:
        kind, _, end, _ = _next_token(src, i, prev)
        if kind == "eof":
            return n
        depth += 1 if kind == "{" else -1 if kind == "}" else 0
        prev, i = kind, end
    return i


def _skip_regex(src, i):
    i, n, in_class = i + 1, len(src), False
    while i < n:
        ch = src[i]
        if ch == "\\":
            i += 2
        elif ch == "[":
            in_class, i = True, i + 1
        elif ch == "]":
            in_class, i = False, i + 1
        elif ch == "/" and not in_class:
            i += 1
            while i < n and src[i].isalpha():
                i += 1
            return i
        else:
            i += 1
    return n


def _skip_ws_and_comments(src, i):
    n = len(src)
    while i < n:
        if src[i].isspace():
            i += 1
        elif src.startswith("//", i):
            nl = src.find("\n", i + 2)
            i = n if nl < 0 else nl + 1
        elif src.startswith("/*", i):
            end = src.find("*/", i + 2)
            i = n if end < 0 else end + 2
        else:
            break
    return i


def _scan_word(src, i):
    end, n = i + 1, len(src)
    while end < n and (src[end].isalnum() or src[end] in ("_", "$")):
        end += 1
    word = src[i:end]
    return ("kw_expr" if word in EXPR_KEYWORDS else "ident"), i, end, word


def _scan_num(src, i):
    end, n = i + 1, len(src)
    while end < n and (src[end].isalnum() or src[end] in (".", "_")):
        end += 1
    return "num", i, end, src[i:end]


def _next_token(src, i, prev_kind):
    i = _skip_ws_and_comments(src, i)
    if i >= len(src):
        return "eof", len(src), len(src), ""
    ch = src[i]
    if ch in ("'", '"'):
        end = _skip_string(src, i)
        return "str", i, end, src[i:end]
    if ch == "`":
        end = _skip_template(src, i)
        return "tpl", i, end, src[i:end]
    if ch == "/" and prev_kind in REGEX_PREV:
        end = _skip_regex(src, i)
        return "regex", i, end, src[i:end]
    if ch.isalpha() or ch in ("_", "$"):
        return _scan_word(src, i)
    if ch.isdigit():
        return _scan_num(src, i)
    if src.startswith(("=>", "++", "--"), i):
        op = src[i:i + 2]
        return op, i, i + 2, op
    return ch, i, i + 1, ch


def _scan_tokens(src):
    tokens, i, prev = [], 0, "start"
    while True:
        tok = _next_token(src, i, prev)
        if tok[0] == "eof":
            return tokens
        tokens.append(tok)
        prev, i = tok[0], tok[2]


def _extract_pattern_names(tokens, idx):
    names, depth = [], 0
    while idx < len(tokens):
        kind, _, _, text = tokens[idx]
        if depth == 0 and kind in ("=", ",", ";"):
            break
        if kind in ("{", "["):
            depth += 1
        elif kind in ("}", "]"):
            depth -= 1
        elif kind == "ident" and (idx + 1 >= len(tokens) or tokens[idx + 1][0] != ":"):
            names.append(text)
        idx += 1
    return names, idx


def _is_asi_break(src, tokens, idx):
    if idx == 0:
        return False
    prev = tokens[idx - 1]
    return "\n" in src[prev[2]:tokens[idx][1]] and prev[0] not in REGEX_PREV and tokens[idx][3] in STMT_KEYWORDS


def _step_depth(depth, kind):
    if kind in ("(", "[", "{"):
        return depth + 1
    return max(0, depth - 1) if kind in (")", "]", "}") else depth


def _extract_var_exports(src, tokens, idx):
    names, depth, expect_name = [], 0, True
    while idx < len(tokens):
        kind, _, _, text = tokens[idx]
        if depth == 0 and expect_name:
            if kind in ("{", "["):
                found, idx = _extract_pattern_names(tokens, idx)
                names.extend(found)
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
            depth = _step_depth(depth, kind)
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
    if nxt[3] in ("const", "let", "var"):
        names = _extract_var_exports(src, tokens, idx + 2)
        return idx + 2, ("export_decl", start, nxt[1], nxt[3], [(name, name) for name in names])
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


def parse_module(name, src):
    """Parse top-level ES imports, exports and dynamic imports for one module."""
    tokens = _scan_tokens(src)
    imports, exports, dynamic_deps = [], [], []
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
        target = _dynamic_target(tokens, idx)
        if target:
            dynamic_deps.append(target)
        depth = _step_depth(depth, kind)
        idx += 1
    return {
        "name": name, "src": src, "imports": imports, "exports": exports,
        "static_deps": _collect_static_deps(imports, exports), "dynamic_deps": list(dict.fromkeys(dynamic_deps)),
    }
