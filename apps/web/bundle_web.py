"""Offline deterministic ES-module and CSS bundler for apps/web releases."""

import re

from bundle_js_lex import parse_module

EXTERNAL_JS = {"checklist_web_core.js", "webcodecs-player.js"}
BASE_MODULES = {"read.js", "dom.js", "events.js", "live-refresh.js", "web-helpers.js"}
SHIM_EXPORTS = {
    "routes.js": ("workspace-boot.js", ("projectSelector", "mediaPaths")),
    "media-host.js": ("workspace-boot.js", ("desktop", "roundSheets", "generalSheets")),
}
LINK_RE = re.compile(r'^[ \t]*<link\s+rel="stylesheet"\s+href="([^"]+\.css)">[ \t]*\n?', re.M)


def toposort_modules(modules, subset):
    """Return modules in dependency-first order; raise ValueError on any static ES cycle."""
    state, order, path = {}, [], []

    def visit(node):
        mark = state.get(node, 0)
        if mark == 2:
            return
        if mark == 1:
            cycle = path[path.index(node):] + [node]
            raise ValueError(f"ES module cycle detected: {' -> '.join(cycle)}")
        state[node] = 1
        path.append(node)
        for dep in modules[node]["static_deps"]:
            if dep in subset:
                visit(dep)
        path.pop()
        state[node] = 2
        order.append(node)

    for node in sorted(subset):
        visit(node)
    return order


def _static_closure(modules, roots, exclude=()):
    seen, stack, excluded = set(), list(roots), set(exclude)
    while stack:
        node = stack.pop()
        if node in seen or node in excluded or node not in modules:
            continue
        seen.add(node)
        stack.extend(modules[node]["static_deps"])
    return seen


def _dynamic_targets(modules, mod_names, excluded=()):
    skip = set(excluded) | EXTERNAL_JS
    found = [dep for name in mod_names for dep in modules[name]["dynamic_deps"] if dep in modules and dep not in skip]
    return list(dict.fromkeys(found))


def _shared_across(closures):
    if len(closures) < 2:
        return set()
    all_mods = set().union(*closures.values())
    return {mod for mod in all_mods if sum(mod in group for group in closures.values()) > 1}


def _assign_group(modules, parent_name, parent_mods, chunks, assigned):
    children = _dynamic_targets(modules, parent_mods, assigned | parent_mods)
    child_closures = {child: _static_closure(modules, [child], assigned | parent_mods) for child in children}
    shared = _shared_across(child_closures) - set(children)
    chunks[parent_name] = parent_mods | shared
    assigned |= chunks[parent_name]
    for child, mods in child_closures.items():
        if child not in assigned:
            _assign_group(modules, child, mods - assigned, chunks, assigned)


def _assign_chunks(modules):
    """Partition all reachable modules into disjoint core + lazy chunks with zero duplication."""
    chunks, assigned = {}, set()
    if "host.js" in modules and not modules["host.js"]["static_deps"]:
        chunks["host.js"] = {"host.js"}
        assigned.add("host.js")
    if "read.js" in modules:
        base = _static_closure(modules, [m for m in BASE_MODULES if m in modules], assigned)
        chunks["read.js"] = base
        assigned |= base
    main_mods = _static_closure(modules, ["main.js"], assigned)
    chunks["main.js"] = main_mods
    assigned |= main_mods
    top_lazy = _dynamic_targets(modules, main_mods, assigned)
    ws_roots = [root for root in top_lazy if root != "workspace-admin.js"]
    for root in ws_roots:
        _assign_group(modules, root, _static_closure(modules, [root], assigned), chunks, assigned)
    if "workspace-admin.js" in top_lazy:
        admin_mods = _static_closure(modules, ["workspace-admin.js"], assigned)
        _assign_group(modules, "workspace-admin.js", admin_mods, chunks, assigned)
    return chunks, assigned


def _ref_expr(dep, chunk_name, mod_vars, owner, used_parents):
    dep_chunk = owner[dep]
    if dep_chunk == chunk_name:
        return mod_vars[dep]
    if dep_chunk == "host.js":
        used_parents.add(("host.js", "* as $h"))
        return "$h"
    var = "$c_" + re.sub(r"\W+", "_", dep_chunk)
    used_parents.add((dep_chunk, f"{{$m as {var}}}"))
    return f'{var}["{dep}"]'


def _format_import_binding(specs, expr):
    if not specs:
        return ""
    if len(specs) == 1 and specs[0][0] == "*":
        return f"const {specs[0][1]} = {expr};"
    parts = [local if orig == local else f"{orig}: {local}" for orig, local in specs]
    return f"const {{{', '.join(parts)}}} = {expr};"


def _export_entries_for(exp, chunk_name, mod_vars, owner, used_parents):
    kind, _, _, info, specs = exp
    if kind == "export_decl":
        return [(local, local) for _, local in specs]
    if kind == "export_list":
        return [(local, orig if orig == local else f"{local}: {orig}") for orig, local in specs]
    expr = _ref_expr(info[2:], chunk_name, mod_vars, owner, used_parents)
    if kind == "reexport":
        return [(local, f"{local}: {expr}.{orig}") for orig, local in specs]
    return [("*", f"...{expr}")]


def _rewrite_module(mod, chunk_name, mod_vars, owner, used_parents, css_rewrites):
    replacements, export_entries = [], []
    for start, end, target, specs in mod["imports"]:
        if not target.startswith("./"):
            raise ValueError(f"bare import not allowed in {mod['name']}: {target}")
        expr = _ref_expr(target[2:], chunk_name, mod_vars, owner, used_parents)
        replacements.append((start, end, _format_import_binding(specs, expr)))
    for exp in mod["exports"]:
        replacements.append((exp[1], exp[2], ""))
        export_entries.extend(_export_entries_for(exp, chunk_name, mod_vars, owner, used_parents))
    body = mod["src"]
    for start, end, text in sorted(replacements, key=lambda item: item[0], reverse=True):
        body = body[:start] + text + body[end:]
    if mod["name"] == "workspace-admin.js":
        for old_css, new_css in css_rewrites.items():
            body = body.replace(f'"{old_css}"', f'"{new_css}"').replace(f"'{old_css}'", f"'{new_css}'")
    return body, export_entries


def _emit_chunk(chunk_name, mod_names, modules, owner, css_rewrites):
    if len(mod_names) == 1 and chunk_name in ("host.js", "main.js"):
        return modules[chunk_name]["src"].encode("utf-8")
    ordered = toposort_modules(modules, set(mod_names))
    mod_vars = {name: f"$m_{i}" for i, name in enumerate(ordered)}
    used_parents, blocks, entry_exports = set(), [], []
    for name in ordered:
        body, exports = _rewrite_module(modules[name], chunk_name, mod_vars, owner, used_parents, css_rewrites)
        if name == chunk_name:
            entry_exports = list(dict.fromkeys(key for key, _ in exports if key != "*"))
        ret = ", ".join(entry for _, entry in exports)
        blocks.append(f"/* @module {name} */\nconst {mod_vars[name]} = (() => {{\n{body.rstrip()}\nreturn Object.freeze({{{ret}}});\n}})();\n/* @endmodule {name} */")
    header = [f'import {clause} from "./{dep}";' for dep, clause in sorted(used_parents)]
    registry = ", ".join(f'"{name}": {mod_vars[name]}' for name in ordered)
    footer = [f"export const $m = Object.freeze({{{registry}}});"]
    if entry_exports:
        footer.append(f"export const {{{', '.join(entry_exports)}}} = {mod_vars[chunk_name]};")
    return ("\n".join([*header, *blocks, *footer]) + "\n").encode("utf-8")


def _bundle_startup_css(raw_files, html, outputs, consumed):
    links = [m.group(1) for m in LINK_RE.finditer(html) if m.group(1) in raw_files]
    if len(links) <= 1 and (not links or links[0] == "style.css"):
        return html
    parts = [raw_files[name].decode("utf-8").rstrip() for name in links]
    outputs["style.css"] = ("\n".join(parts) + "\n").encode("utf-8")
    consumed.update(links)
    first_seen = [False]

    def replace_link(match):
        if match.group(1) not in consumed:
            return match.group(0)
        if not first_seen[0]:
            first_seen[0] = True
            return '  <link rel="stylesheet" href="style.css">\n'
        return ""

    return LINK_RE.sub(replace_link, html)


def _bundle_css_and_html(raw_files, has_base_chunks):
    outputs, consumed, css_rewrites = {}, set(), {}
    html = _bundle_startup_css(raw_files, raw_files["index.html"].decode("utf-8"), outputs, consumed)
    admin_css = sorted(name for name in raw_files if name.startswith("workspace-admin-") and name.endswith(".css") and name not in consumed)
    if len(admin_css) > 1:
        outputs["workspace-admin.css"] = ("\n".join(raw_files[name].decode("utf-8").rstrip() for name in admin_css) + "\n").encode("utf-8")
        consumed.update(admin_css)
        css_rewrites = {name: "workspace-admin.css" for name in admin_css}
    if has_base_chunks and '<link rel="modulepreload"' not in html:
        preloads = '  <link rel="modulepreload" href="host.js">\n  <link rel="modulepreload" href="read.js">\n'
        html = html.replace('  <script type="module" src="main.js"></script>', preloads + '  <script type="module" src="main.js"></script>', 1)
    outputs["index.html"] = html.encode("utf-8")
    return outputs, consumed, css_rewrites


def _emit_shims(owner, outputs):
    for shim_name, (target_chunk, exports) in SHIM_EXPORTS.items():
        if owner.get(shim_name) == target_chunk and shim_name not in outputs:
            names = ", ".join(exports)
            outputs[shim_name] = f'import {{$m}} from "./{target_chunk}";\nexport const {{{names}}} = $m["{shim_name}"];\n'.encode("utf-8")


def _parse_js_sources(raw_files):
    return {
        name: parse_module(name, data.decode("utf-8"))
        for name, data in sorted(raw_files.items())
        if name.endswith(".js") and name not in EXTERNAL_JS
    }


def _validate_bundle_refs(parsed, chunks, assigned, outputs):
    emitted = set(chunks) | set(outputs) | EXTERNAL_JS
    for name in sorted(assigned):
        for dep in parsed[name]["dynamic_deps"]:
            if dep in parsed and dep not in emitted:
                raise ValueError(f"dynamic import target {dep} from {name} is not an emitted chunk")
    hidden = assigned - emitted
    for name in sorted(set(parsed) - assigned):
        for dep in (*parsed[name]["static_deps"], *parsed[name]["dynamic_deps"]):
            if dep in hidden:
                raise ValueError(f"unbundled JS module {name} imports bundled module {dep}")


def _copy_passthrough(raw_files, outputs, consumed_css, assigned):
    skip = set(outputs) | consumed_css | assigned
    for name, data in raw_files.items():
        if name not in skip:
            outputs[name] = data


def bundle_assets(raw_files):
    """Bundle raw source files into deterministic {filename: bytes} release outputs."""
    parsed = _parse_js_sources(raw_files)
    main_mod = parsed.get("main.js")
    if not main_mod or not (main_mod["static_deps"] or main_mod["dynamic_deps"]):
        return dict(raw_files)
    toposort_modules(parsed, set(parsed))
    chunks, assigned = _assign_chunks(parsed)
    outputs, consumed_css, css_rewrites = _bundle_css_and_html(raw_files, "host.js" in chunks and "read.js" in chunks)
    owner = {mod: cname for cname, mods in chunks.items() for mod in mods}
    for cname, mods in sorted(chunks.items()):
        outputs[cname] = _emit_chunk(cname, mods, parsed, owner, css_rewrites)
    _emit_shims(owner, outputs)
    _validate_bundle_refs(parsed, chunks, assigned, outputs)
    _copy_passthrough(raw_files, outputs, consumed_css, assigned)
    return outputs
