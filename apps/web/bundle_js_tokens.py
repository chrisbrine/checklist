"""Minimal JS tokenizer for offline ES-module bundling."""

REGEX_PREV = {
    "start", "kw_expr", "ctrl_close", "(", "[", "{", ",", ";", ":", "=", "?", "!", "~",
    "&", "|", "^", "+", "-", "*", "/", "%", "<", ">", "=>",
}
EXPR_KEYWORDS = {
    "return", "throw", "case", "in", "of", "typeof", "void", "delete",
    "new", "await", "yield", "else", "do",
}
CTRL_KEYWORDS = {"if", "while", "for", "with"}
STMT_KEYWORDS = {"import", "export", "const", "let", "var", "function", "class", "async", "if", "for", "while", "try"}
LINE_BREAKS = ("\n", "\r", "\u2028", "\u2029")


def step_depth(depth, kind):
    if kind in ("(", "[", "{"):
        return depth + 1
    return max(0, depth - 1) if kind in (")", "]", "}") else depth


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


def _advance_prev(kind, prev, paren_stack):
    if kind == "(":
        paren_stack.append(prev == "kw_ctrl")
    elif kind == ")" and paren_stack:
        return "ctrl_close" if paren_stack.pop() else ")"
    return kind


def _skip_balanced_brace(src, i):
    depth, prev, parens, n = 1, "start", [], len(src)
    while i < n and depth > 0:
        kind, _, end, _ = _next_token(src, i, prev)
        if kind == "eof":
            return n
        depth += 1 if kind == "{" else -1 if kind == "}" else 0
        prev, i = _advance_prev(kind, prev, parens), end
    return i


def _skip_regex(src, i):
    i, n, in_class = i + 1, len(src), False
    while i < n:
        ch = src[i]
        if ch in LINE_BREAKS:
            return None
        if ch == "\\":
            if i + 1 >= n or src[i + 1] in LINE_BREAKS:
                return None
            i += 2
        elif ch in ("[", "]"):
            in_class, i = (ch == "["), i + 1
        elif ch == "/" and not in_class:
            i += 1
            while i < n and src[i].isalpha():
                i += 1
            return i
        else:
            i += 1
    return None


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


def _scan_word(src, i, prev_kind):
    end, n = i + 1, len(src)
    while end < n and (src[end].isalnum() or src[end] in ("_", "$")):
        end += 1
    word = src[i:end]
    if prev_kind == ".":
        return "ident", i, end, word
    if word in CTRL_KEYWORDS or (prev_kind == "kw_ctrl" and word == "await"):
        return "kw_ctrl", i, end, word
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
        if end is not None:
            return "regex", i, end, src[i:end]
    if ch.isalpha() or ch in ("_", "$"):
        return _scan_word(src, i, prev_kind)
    if ch.isdigit():
        return _scan_num(src, i)
    if src.startswith(("=>", "++", "--"), i):
        op = src[i:i + 2]
        return op, i, i + 2, op
    return ch, i, i + 1, ch


def scan_tokens(src):
    tokens, i, prev, parens = [], 0, "start", []
    while True:
        tok = _next_token(src, i, prev)
        if tok[0] == "eof":
            return tokens
        tokens.append(tok)
        prev, i = _advance_prev(tok[0], prev, parens), tok[2]
