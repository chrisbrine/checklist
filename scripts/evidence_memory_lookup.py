#!/usr/bin/env python3
"""Scoped observation-level retrieval for shared-memory graphs and Checklist evidence links."""
from __future__ import annotations
import argparse, base64, hashlib, json, re, sys, time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

DEFAULT_MEMORY_FILE, DEFAULT_EVIDENCE_ROOT = Path('/evidence/memory.jsonl'), Path('/evidence')
DEFAULT_EXCERPT_CHARS, MIN_EXCERPT_CHARS, MAX_EXCERPT_CHARS, CURSOR_VERSION = 280, 64, 2_000, 1
TICKET_KEY_RE = re.compile(r'^[A-Za-z]{1,10}-[ET]?\d+$')
ISO_DATE_RE = re.compile(r'(?<!\d)(\d{4}-\d{2}-\d{2})(?:[T ](\d{1,2}):(\d{2})(?::(\d{2}))?(?:\s*(AM|PM))?(?:\s*(Z|[+-]\d{2}:?\d{2}|UTC|PST|PDT|MST|MDT|EST|EDT))?)?(?!\d)', re.I)
HUMAN_DMY_RE = re.compile(r'\b(\d{1,2})\s+(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*\s+(\d{4})(?:,?\s*(\d{1,2}):(\d{2})\s*(AM|PM)(?:\s*(UTC|PST|PDT|MST|MDT|EST|EDT))?)?\b', re.I)
HUMAN_MDY_RE = re.compile(r'\b(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*\s+(\d{1,2}),?\s+(\d{4})\b', re.I)
EVIDENCE_PATH_RE = re.compile(r'/evidence/([A-Za-z0-9_.-]+)/([A-Za-z0-9_./-]+)')
STALE_MARKER_RE = re.compile(r'\bstatus\s*\*?\*?\s*:\s*\*?\*?\s*(superseded|ruled\s+out|stale)\b', re.I)
SECRET_RES = (
    (re.compile(r'-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----(?:[\s\S]*?-----END [A-Z ]+-----)?'), '[REDACTED_KEY]'),
    (re.compile(r'\b(Bearer)\s+[A-Za-z0-9._~+/=-]{8,}', re.I), r'\1 [REDACTED]'),
    (re.compile(r'\b(?:ghp|gho|ghu|ghs|ghr|gitea|sk|xox[baprs])_[A-Za-z0-9_-]{8,}\b'), '[REDACTED_TOKEN]'),
    (re.compile(r'\b(claim_token|api_key|access_token|refresh_token|secret|password|passwd|token)(["\']?\s*[:=]\s*)(["\']?)[^\s"\',;}{]{6,}\3', re.I), r'\1\2\3[REDACTED]\3'),
)
MONTHS = {m: i for i, m in enumerate(('jan', 'feb', 'mar', 'apr', 'may', 'jun', 'jul', 'aug', 'sep', 'oct', 'nov', 'dec'), 1)}
TZ_OFFSETS = {'UTC': 0, 'Z': 0, 'PST': -8, 'PDT': -7, 'MST': -7, 'MDT': -6, 'EST': -5, 'EDT': -4}


def _slug(value: str) -> str:
    return re.sub(r'[^a-z0-9]+', '-', value.strip().lower()).strip('-')


def _entity_in_scope(name: str, project: str | None, allowed: set[str] | None) -> bool:
    low = name.strip().lower()
    if allowed is not None and low not in allowed:
        return False
    proj = (project or '').strip().lower()
    return (not proj) or low == proj or any(low.startswith(f'{proj}{sep}') for sep in (' ', '-', '_', ':'))


def _effective_topics(project: str | None, topics: list[str] | tuple[str, ...] | set[str] | None) -> set[str] | None:
    if topics is None and not project:
        return None
    return ({_slug(project)} if project and _slug(project) else set()) | ({_slug(i) for i in topics if i.strip()} if topics is not None else set())


def _normalize_obs(raw: Any) -> tuple[str, str | None]:
    return (str(raw.get('text') or raw.get('content') or ''), str(ts) if (ts := raw.get('timestamp') or raw.get('created_at')) else None) if isinstance(raw, dict) else (str(raw), None)


def _extract_graph(obj: Any) -> tuple[list[dict[str, Any]], list[dict[str, Any]]] | None:
    if isinstance(obj, list):
        return obj, []
    if isinstance(obj, dict) and 'entities' in obj:
        return list(obj.get('entities') or []), list(obj.get('relations') or [])
    return ([obj], []) if isinstance(obj, dict) and 'name' in obj and obj.get('type') not in {'entity', 'relation'} else None


def _parse_text_graph(stripped: str) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    if not stripped:
        return [], []
    try:
        parsed = json.loads(stripped)
        if (pair := _extract_graph(parsed)) is not None:
            return pair
        if not (isinstance(parsed, dict) and parsed.get('type') in {'entity', 'relation'}):
            raise ValueError('unsupported JSON memory payload')
    except json.JSONDecodeError:
        pass
    entities, relations = [], []
    for lineno, row in enumerate((line.strip() for line in stripped.splitlines()), 1):
        if not row:
            continue
        try:
            rec = json.loads(row)
        except json.JSONDecodeError as exc:
            raise ValueError(f'invalid JSONL on line {lineno}: {exc}') from exc
        if rec.get('type') in {'entity', 'relation'}:
            (entities if rec['type'] == 'entity' else relations).append(rec)
    return entities, relations


def _scope_graph(entities: list[dict[str, Any]], relations: list[dict[str, Any]],
                 project: str | None, allow: set[str] | None, raw_bytes: int | None) -> dict[str, Any]:
    scoped = [e for e in entities if _entity_in_scope(str(e.get('name', '')), project, allow)]
    names = {str(e.get('name', '')) for e in scoped}
    rels = [r for r in relations if r.get('from') in names and r.get('to') in names]
    size = raw_bytes if raw_bytes is not None else len(json.dumps({'entities': entities, 'relations': relations}, separators=(',', ':')).encode())
    return {'entities': scoped, 'relations': rels,
            'meta': {'entities_scanned': len(entities), 'entities_excluded': len(entities) - len(scoped), 'raw_input_bytes': size}}


def load_memory_source(source: Path | str | dict[str, Any] | list[dict[str, Any]], *, project: str | None = None,
                       allowed_entities: list[str] | tuple[str, ...] | set[str] | None = None) -> dict[str, Any]:
    allow = {i.strip().lower() for i in allowed_entities if i.strip()} if allowed_entities else None
    if isinstance(source, (Path, str)):
        text = source.read_text(encoding='utf-8') if isinstance(source, Path) else source
        return _scope_graph(*_parse_text_graph(text.strip()), project, allow, len(text.encode()))
    if (pair := _extract_graph(source)) is None:
        raise ValueError('unsupported memory payload structure')
    return _scope_graph(*pair, project, allow, None)


def sanitize_observation(text: str, *, allowed_evidence_topics: set[str] | None = None,
                         redact_secrets: bool = True) -> tuple[str, bool, list[str], int]:
    clean, redacted, paths, seen, oos = text, False, [], set(), 0
    if redact_secrets:
        for pat, rep in SECRET_RES:
            clean, count = pat.subn(rep, clean)
            redacted = redacted or bool(count)
    def _sub_ev(m: re.Match[str]) -> str:
        nonlocal oos, redacted
        rest = m.group(2).rstrip('.,;:\'")]}')
        if allowed_evidence_topics is not None and _slug(m.group(1)) not in allowed_evidence_topics:
            oos, redacted = oos + 1, True
            return '[REDACTED_OUT_OF_SCOPE_EVIDENCE]'
        if rest and (full := f'/evidence/{m.group(1)}/{rest}') not in seen:
            seen.add(full)
            paths.append(full)
        return m.group(0)
    return EVIDENCE_PATH_RE.sub(_sub_ev, clean), redacted, paths, oos


def _tz_offset(tz_s: str | None) -> int:
    up = (tz_s or '').upper().replace(':', '')
    if up in TZ_OFFSETS:
        return TZ_OFFSETS[up] * 3600
    return ((1 if up[0] == '+' else -1) * (int(up[1:3]) * 3600 + int(up[3:5]) * 60)) if len(up) == 5 and up[0] in '+-' and up[1:].isdigit() else 0


def _to_candidate(y: int, mo: int, d: int, hr: str | None = None, mn: str | None = None, sec: str | None = None, ampm: str | None = None, tz_s: str | None = None) -> tuple[int, str] | None:
    try:
        if hr is not None and mn is not None:
            hour = (int(hr) % 12 + (12 if ampm.upper() == 'PM' else 0)) if ampm else int(hr)
            ep = int(datetime(y, mo, d, hour, int(mn), int(sec or '0'), tzinfo=timezone.utc).timestamp()) - _tz_offset(tz_s)
            return ep, datetime.fromtimestamp(ep, tz=timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')
        return int(datetime(y, mo, d, tzinfo=timezone.utc).timestamp()), f'{y:04d}-{mo:02d}-{d:02d}'
    except ValueError:
        return None


def _scan_dates(text: str) -> list[tuple[int, str]]:
    found = [c for m in ISO_DATE_RE.finditer(text) if (c := _to_candidate(*map(int, m.group(1).split('-')), *m.groups()[1:]))]
    found += [c for m in HUMAN_DMY_RE.finditer(text) if (c := _to_candidate(int(m.group(3)), MONTHS[m.group(2)[:3].lower()], int(m.group(1)), m.group(4), m.group(5), None, m.group(6), m.group(7)))]
    found += [c for m in HUMAN_MDY_RE.finditer(text) if (c := _to_candidate(int(m.group(3)), MONTHS[m.group(1)[:3].lower()], int(m.group(2))))]
    return found


def extract_timestamp(text: str, explicit_ts: str | None = None) -> tuple[str | None, int | None]:
    found = (_scan_dates(explicit_ts) if explicit_ts else []) or _scan_dates(EVIDENCE_PATH_RE.sub(' ', text)) or _scan_dates(text)
    if not found:
        return None, None
    ep, iso = max(found, key=lambda p: (p[0], len(p[1])))
    return iso, ep


def _bad_link(path: str, status: str, reason: str, extra: dict[str, Any] | None = None) -> dict[str, Any]:
    return {**(extra or {}), 'path': path, 'status': status, 'stale': True, 'reason': reason}


def _resolve_evidence_target(evidence_path: str, root: Path, topics: set[str] | None) -> tuple[Path | None, dict[str, Any] | None]:
    parts = [p for p in evidence_path.removeprefix('/evidence/').split('/') if p] if evidence_path.startswith('/evidence/') else []
    if not parts or any(p in {'.', '..'} for p in parts):
        return None, _bad_link(evidence_path, 'invalid', 'invalid_path')
    try:
        resolved = root.joinpath(*parts).resolve()
    except OSError:
        return None, _bad_link(evidence_path, 'invalid', 'unresolvable_path')
    if not resolved.is_relative_to(root):
        return None, _bad_link(evidence_path, 'invalid', 'outside_evidence_root')
    rel_parts = resolved.relative_to(root).parts
    if topics is not None and (not rel_parts or _slug(rel_parts[0]) not in topics):
        return None, _bad_link(evidence_path, 'invalid', 'outside_evidence_scope')
    return resolved, None


def inspect_evidence_link(evidence_path: str, evidence_root: Path | None, *, check_evidence: bool = True, stale_after_days: int | None = None,
                          now_epoch: float | None = None, allowed_evidence_topics: set[str] | None = None) -> dict[str, Any]:
    if not check_evidence or evidence_root is None:
        return {'path': evidence_path, 'status': 'unchecked', 'stale': False}
    resolved, err = _resolve_evidence_target(evidence_path, evidence_root.resolve(), allowed_evidence_topics)
    return err if err is not None else (_check_existing(evidence_path, resolved, stale_after_days, now_epoch) if resolved and resolved.exists() else _bad_link(evidence_path, 'missing', 'file_not_found'))


def _check_existing(evidence_path: str, cand: Path, stale_after_days: int | None, now_epoch: float | None) -> dict[str, Any]:
    st = cand.stat()
    info: dict[str, Any] = {'path': evidence_path, 'status': 'valid', 'stale': False, 'mtime': datetime.fromtimestamp(st.st_mtime, tz=timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')}
    if cand.is_file():
        info['size_bytes'] = st.st_size
        if st.st_size == 0:
            return _bad_link(evidence_path, 'stale', 'empty_file', info)
        try:
            header = cand.read_bytes()[:512].decode('utf-8', errors='replace')
        except OSError:
            return _bad_link(evidence_path, 'stale', 'unreadable_file', info)
        if marker := STALE_MARKER_RE.search(header):
            return _bad_link(evidence_path, 'stale', f"marked_{'_'.join(marker.group(1).lower().split())}", info)
    elif cand.is_dir() and not any(cand.iterdir()):
        return _bad_link(evidence_path, 'stale', 'empty_dir', info)
    if stale_after_days is not None and (age := max(0.0, ((time.time() if now_epoch is None else now_epoch) - st.st_mtime) / 86_400.0)) > stale_after_days:
        return _bad_link(evidence_path, 'stale', 'older_than_threshold', {**info, 'age_days': round(age, 1)})
    return info


def _compile_patterns(query: str | None, ticket: str | None, topic: str | None) -> list[re.Pattern[str]]:
    tokens = ([ticket.strip()] if ticket and ticket.strip() else []) + [t for s in (query, topic) for t in (s or '').split()]
    return [re.compile(rf'(?<![A-Za-z0-9]){re.escape(tok)}(?![A-Za-z0-9])'
                       if ((i == 0 and bool(ticket and ticket.strip())) or TICKET_KEY_RE.match(tok))
                       else re.escape(tok), re.I) for i, tok in enumerate(tokens)]


def _match_observation(text: str, patterns: list[re.Pattern[str]]) -> tuple[bool, tuple[int, int] | None, int]:
    if not patterns:
        return True, (0, 0), 0
    first_span, total = None, 0
    for pat in patterns:
        if not (hits := list(pat.finditer(text))):
            return False, None, 0
        total += len(hits)
        first_span = hits[0].span() if (first_span is None or hits[0].start() < first_span[0]) else first_span
    return True, first_span, total


def make_bounded_excerpt(text: str, span: tuple[int, int] | None, max_chars: int = DEFAULT_EXCERPT_CHARS) -> tuple[str, bool]:
    limit, compact = max(MIN_EXCERPT_CHARS, min(MAX_EXCERPT_CHARS, max_chars)), re.sub(r'\s+', ' ', text).strip()
    if len(compact) <= limit:
        return compact, False
    anchor, budget = (len(re.sub(r'\s+', ' ', text[: span[0]]).lstrip()) if span else 0), limit - 6
    start = max(0, min(anchor - budget // 3, len(compact) - budget))
    end = min(len(compact), start + budget)
    if start > 0 and (ws := compact.find(' ', start, min(end, start + 24))) != -1 and ws < anchor:
        start = ws + 1
    if end < len(compact) and (ws := compact.rfind(' ', max(start + 16, end - 24), end)) != -1:
        end = ws
    out = f"{'...' if start > 0 else ''}{compact[start:end].strip()}{'...' if end < len(compact) else ''}"
    return (out[: limit - 3].rstrip() + '...', True) if len(out) > limit else (out, True)


def _cursor_codec(fp: str, *, key: list[Any] | None = None, cursor: str | None = None) -> Any:
    if key is not None:
        return base64.urlsafe_b64encode(json.dumps({'v': CURSOR_VERSION, 'q': fp, 'k': key}, separators=(',', ':')).encode()).decode().rstrip('=')
    try:
        data = json.loads(base64.urlsafe_b64decode(f'{cursor}' + '=' * (-len(str(cursor)) % 4)).decode())
    except Exception as exc:
        raise ValueError('invalid pagination cursor') from exc
    k = data.get('k') if isinstance(data, dict) else None
    if not isinstance(data, dict) or data.get('v') != CURSOR_VERSION or not isinstance(k, list) or len(k) != 5 or any(type(v) is not t for v, t in zip(k, (int, int, int, str, str))):
        raise ValueError('unsupported pagination cursor')
    if data.get('q') != fp:
        raise ValueError('pagination cursor does not match query or project scope')
    return tuple(k)


def _collect_matches(entities: list[dict[str, Any]], patterns: list[re.Pattern[str]], topics: set[str] | None, order: str, redact_secrets: bool) -> tuple[list[dict[str, Any]], int, int]:
    matched, scanned = [], 0
    full_bytes = len(json.dumps({'entities': entities, 'relations': []}, separators=(',', ':')).encode())
    for ent in entities:
        name, etype = str(ent.get('name', '')), str(ent.get('entityType', ''))
        for idx, raw_obs in enumerate(ent.get('observations') or []):
            scanned += 1
            raw_text, explicit_ts = _normalize_obs(raw_obs)
            clean, redacted, ev_paths, oos = sanitize_observation(raw_text, allowed_evidence_topics=topics, redact_secrets=redact_secrets)
            compact = re.sub(r'\s+', ' ', clean).strip()
            ok, span, hits = _match_observation(compact, patterns)
            if not ok:
                continue
            ts_iso, ts_epoch = extract_timestamp(compact, explicit_ts)
            oid = hashlib.sha256(f'{name}\0{idx}\0{raw_text}'.encode()).hexdigest()[:16]
            skey = (0 if ts_epoch is not None else 1, (ts_epoch or 0) if order == 'oldest' else -(ts_epoch or 0), idx if order == 'oldest' else -idx, name, oid)
            matched.append({'sort_key': skey, 'entity': name, 'entity_type': etype, 'observation_index': idx, 'observation_id': oid, 'clean_chars': len(clean),
                            'clean_text': compact, 'span': span, 'match_count': hits, 'timestamp': ts_iso, 'evidence_paths': ev_paths, 'oos': oos, 'redacted': redacted})
    return matched, scanned, full_bytes


def _finalize_page(rows: list[dict[str, Any]], max_chars: int, evidence_root: Path | None, check_evidence: bool, stale_after_days: int | None, now_epoch: float | None, topics: set[str] | None) -> tuple[list[dict[str, Any]], int, int]:
    items, cache, stale_total = [], {}, 0
    for r in rows:
        excerpt, truncated = make_bounded_excerpt(r['clean_text'], r['span'], max_chars=max_chars)
        links = [cache.setdefault(p, inspect_evidence_link(p, evidence_root, check_evidence=check_evidence, stale_after_days=stale_after_days, now_epoch=now_epoch, allowed_evidence_topics=topics)) for p in r['evidence_paths']]
        stale_total += sum(int(link['stale']) for link in links)
        items.append({'entity': r['entity'], 'entity_type': r['entity_type'], 'observation_index': r['observation_index'], 'observation_id': r['observation_id'],
                      'timestamp': r['timestamp'], 'match_count': r['match_count'], 'excerpt': excerpt, 'observation_chars': r['clean_chars'],
                      'truncated': truncated, 'redacted': r['redacted'], 'evidence_links': links, 'has_stale_evidence': any(l['stale'] for l in links), 'out_of_scope_evidence_count': r['oos']})
    return items, (len(cache) if check_evidence and evidence_root is not None else 0), stale_total


def _scope_fp(query: str | None, ticket: str | None, topic: str | None, project: str | None, allowed_entities: Any, topics: set[str] | None, order: str) -> str:
    body = json.dumps({'q': (query or '').strip().lower(), 't': (ticket or '').strip().lower(), 'tp': (topic or '').strip().lower(), 'p': (project or '').strip().lower(), 'o': order,
                       'e': sorted(e.strip().lower() for e in allowed_entities) if allowed_entities else None, 'et': sorted(topics) if topics is not None else None}, sort_keys=True, separators=(',', ':'))
    return hashlib.sha256(body.encode()).hexdigest()[:16]


def query_observations(source: Path | str | dict[str, Any] | list[dict[str, Any]], *, query: str | None = None, ticket: str | None = None, topic: str | None = None, project: str | None = None,
                       allowed_entities: list[str] | tuple[str, ...] | set[str] | None = None, allowed_evidence_topics: list[str] | tuple[str, ...] | set[str] | None = None,
                       order: str = 'newest', limit: int = 10, cursor: str | None = None, max_excerpt_chars: int = DEFAULT_EXCERPT_CHARS, evidence_root: Path | None = None,
                       check_evidence: bool = True, stale_after_days: int | None = None, now_epoch: float | None = None, redact_secrets: bool = True) -> dict[str, Any]:
    if order not in {'newest', 'oldest'} or not (1 <= limit <= 200):
        raise ValueError('order must be newest/oldest and limit between 1 and 200')
    graph, topics = load_memory_source(source, project=project, allowed_entities=allowed_entities), _effective_topics(project, allowed_evidence_topics)
    fp = _scope_fp(query, ticket, topic, project, allowed_entities, topics, order)
    ckey = _cursor_codec(fp, cursor=cursor) if cursor else None
    matched, scanned, full_bytes = _collect_matches(graph['entities'], _compile_patterns(query, ticket, topic), topics, order, redact_secrets)
    matched.sort(key=lambda r: r['sort_key'])
    rem = [r for r in matched if ckey is None or r['sort_key'] > ckey]
    page, has_more = rem[:limit], len(rem) > limit
    next_cursor = _cursor_codec(fp, key=list(page[-1]['sort_key'])) if has_more and page else None
    items, checked, stale = _finalize_page(page, max_excerpt_chars, evidence_root, check_evidence, stale_after_days, now_epoch, topics)
    res: dict[str, Any] = {'mode': 'excerpts', 'query': {'query': query, 'ticket': ticket, 'topic': topic, 'project': project, 'order': order}, 'items': items,
                           'pagination': {'limit': limit, 'returned': len(items), 'total_matches': len(matched), 'has_more': has_more, 'next_cursor': next_cursor},
                           'stats': {'entities_scanned': graph['meta']['entities_scanned'], 'entities_in_scope': len(graph['entities']), 'entities_excluded': graph['meta']['entities_excluded'],
                                     'observations_scanned': scanned, 'observations_matched': len(matched), 'observations_returned': len(items), 'evidence_files_checked': checked,
                                     'stale_evidence_links': stale, 'scoped_full_entity_bytes': full_bytes, 'response_bytes': 0, 'byte_reduction_ratio': 0.0}}
    res['stats']['response_bytes'] = len(json.dumps(res, separators=(',', ':')).encode())
    res['stats']['byte_reduction_ratio'] = round(max(0.0, 1.0 - res['stats']['response_bytes'] / full_bytes), 4) if full_bytes > 0 else 0.0
    return res


def export_whole_entities(source: Path | str | dict[str, Any] | list[dict[str, Any]], *, project: str | None = None, allowed_entities: list[str] | tuple[str, ...] | set[str] | None = None,
                          allowed_evidence_topics: list[str] | tuple[str, ...] | set[str] | None = None, observation_limit: int | None = None, redact_secrets: bool = True, raw_mcp: bool = False) -> dict[str, Any]:
    graph, topics = load_memory_source(source, project=project, allowed_entities=allowed_entities), _effective_topics(project, allowed_evidence_topics)
    entities = []
    for ent in graph['entities']:
        raw_obs = list(ent.get('observations') or [])
        sliced = raw_obs if observation_limit is None else raw_obs[: max(0, observation_limit)]
        item: dict[str, Any] = {'name': str(ent.get('name', '')), 'entityType': str(ent.get('entityType', '')),
                                'observations': [sanitize_observation(_normalize_obs(o)[0], allowed_evidence_topics=topics, redact_secrets=redact_secrets)[0] for o in sliced]}
        if observation_limit is not None:
            item['observationCount'] = len(raw_obs)
        entities.append(item)
    payload: dict[str, Any] = {'entities': entities, 'relations': graph['relations']}
    return payload if raw_mcp else {'mode': 'whole_entity', **payload, 'stats': graph['meta']}


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__)
    for f, k in (('--input', {'default': str(DEFAULT_MEMORY_FILE)}), ('--mode', {'choices': ('excerpts', 'whole_entity'), 'default': 'excerpts'}), ('--query', {}), ('--ticket', {}),
                 ('--topic', {}), ('--project', {}), ('--entity', {'action': 'append'}), ('--allow-evidence-topic', {'action': 'append'}), ('--order', {'choices': ('newest', 'oldest'), 'default': 'newest'}),
                 ('--limit', {'type': int, 'default': 10}), ('--cursor', {}), ('--max-excerpt-chars', {'type': int, 'default': DEFAULT_EXCERPT_CHARS}), ('--observation-limit', {'type': int}),
                 ('--evidence-root', {'type': Path, 'default': DEFAULT_EVIDENCE_ROOT}), ('--no-check-evidence', {'action': 'store_true'}), ('--stale-after-days', {'type': int}),
                 ('--no-redact', {'action': 'store_true'}), ('--raw-mcp', {'action': 'store_true'})):
        p.add_argument(f, **k)
    a = p.parse_args(argv)
    try:
        src: Path | str = sys.stdin.read() if a.input == '-' else Path(a.input)
        common = {'project': a.project, 'allowed_entities': a.entity, 'allowed_evidence_topics': a.allow_evidence_topic, 'redact_secrets': not a.no_redact}
        res = (export_whole_entities(src, **common, observation_limit=a.observation_limit, raw_mcp=a.raw_mcp) if a.mode == 'whole_entity' else
               query_observations(src, **common, query=a.query, ticket=a.ticket, topic=a.topic, order=a.order, limit=a.limit, cursor=a.cursor, max_excerpt_chars=a.max_excerpt_chars,
                                  evidence_root=a.evidence_root, check_evidence=not a.no_check_evidence, stale_after_days=a.stale_after_days))
    except (OSError, ValueError) as exc:
        print(f'evidence_memory_lookup error: {exc}', file=sys.stderr)
        return 2
    print(json.dumps(res, ensure_ascii=False))
    return 0


if __name__ == '__main__':
    sys.exit(main())
