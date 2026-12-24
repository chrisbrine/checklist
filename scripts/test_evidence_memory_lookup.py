#!/usr/bin/env python3
"""Fixture and CLI tests for observation-level shared-memory retrieval (CL-732)."""
from __future__ import annotations
import base64, contextlib, io, json, os, sys, tempfile, unittest
from pathlib import Path
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import evidence_memory_lookup as eml

BASE_EPOCH = 1_798_100_000  # 2026-12-24 UTC reference clock for deterministic staleness checks


def _seed_evidence_files(ev_root: Path) -> None:
    cl_dir, ng_dir, other_dir = ev_root / 'checklist', ev_root / 'nalgrove', ev_root / 'murder-express'
    for folder in (cl_dir, ng_dir, other_dir):
        folder.mkdir(parents=True, exist_ok=True)
    (cl_dir / '2026-12-24-cl-732-valid.md').write_text('# Valid\n- **Status**: confirmed\nObservation lookup verified.\n', encoding='utf-8')
    stale_old = cl_dir / '2026-10-01-cl-732-old.md'
    stale_old.write_text('# Old\n- **Status**: confirmed\nHistorical note.\n', encoding='utf-8')
    os.utime(stale_old, (BASE_EPOCH - 45 * 86_400, BASE_EPOCH - 45 * 86_400))
    (cl_dir / '2026-12-20-cl-732-ruled-out.md').write_text('# Hypothesis\n- **Status**: ruled out\nSuperseded path.\n', encoding='utf-8')
    (cl_dir / '2026-12-21-cl-732-empty.md').write_text('', encoding='utf-8')
    (ng_dir / '2026-12-23-checklist-deploy.md').write_text('# Deploy\n- **Status**: confirmed\n', encoding='utf-8')
    (other_dir / '2026-12-22-private.md').write_text('# Private\n- **Status**: ruled out\nSecret unrelated project evidence\n', encoding='utf-8')
    (cl_dir / 'cross-project-link.md').symlink_to(other_dir / '2026-12-22-private.md')
    (cl_dir / 'cl-732-undated-note.md').write_text('# Undated\n- **Status**: confirmed\n', encoding='utf-8')
    outside = ev_root.parent / 'outside-secret.txt'
    outside.write_text('must never be read\n', encoding='utf-8')
    (cl_dir / 'escape-link.md').symlink_to(outside)


def _build_large_fixture(ev_root: Path) -> dict[str, object]:
    """Build a 260-observation (>115 KB) graph with late matches, repeats, missing dates and unrelated projects."""
    _seed_evidence_files(ev_root)
    filler = ' '.join(f'routine_metric_{j}=ok' for j in range(22))
    obs = [f'2026-12-09 deploy baseline #{i}: CL-{100 + i} passed checks ({filler}) /evidence/checklist/2026-12-09-baseline-{i:03d}.md'
           for i in range(240)]
    obs.extend([
        '2026-12-24 decoys: CL-7320 and ACL-732 are unrelated ticket keys.',
        'Undated early CL-732 note without timestamp referencing /evidence/checklist/cl-732-undated-note.md.',
        '2026-12-20 CL-732 ruled-out link /evidence/checklist/2026-12-20-cl-732-ruled-out.md and empty /evidence/checklist/2026-12-21-cl-732-empty.md.',
        'Dec 21, 2026 CL-732 missing link /evidence/checklist/2026-12-21-cl-732-missing.md and traversal /evidence/checklist/../../outside-secret.txt.',
        '22 Dec 2026, 2:15 PM MST CL-732 old file /evidence/checklist/2026-10-01-cl-732-old.md and symlink /evidence/checklist/escape-link.md.',
        '2026-12-23 CL-732 repeat check: CL-732 cites /evidence/checklist/2026-12-24-cl-732-valid.md twice (/evidence/checklist/2026-12-24-cl-732-valid.md) plus host /evidence/nalgrove/2026-12-23-checklist-deploy.md.',
        '2026-12-24 03:47 AM MST ' + ('background context ' * 45) + 'CL-732 deep match with claim_token=supersecretvalue123456 Bearer abcdefghij123456 and cross-project /evidence/murder-express/2026-12-22-private.md plus /evidence/checklist/2026-12-24-cl-732-valid.md.',
        'Undated later CL-732 follow-up with invalid date 2026-02-31 and /evidence/checklist/cl-732-undated-note.md.',
        '2026-12-24T15:30:00Z CL-732 newest verification note /evidence/checklist/2026-12-24-cl-732-valid.md.',
    ])
    obs.extend(f'2026-12-24 trailing unrelated observation #{k}: {filler}' for k in range(len(obs), 260))
    return {
        'entities': [
            {'name': 'Checklist', 'entityType': 'project', 'observations': obs},
            {'name': 'Checklist Pass 40 (CL-T166)', 'entityType': 'milestone', 'observations': ['2026-12-24T12:00:00Z Triage CL-T166 includes CL-732 retrieval scope.']},
            {'name': 'Murder Express', 'entityType': 'project', 'observations': ['2026-12-24T23:59:00Z Murder Express mentioned Checklist CL-732 in passing /evidence/murder-express/2026-12-22-private.md.']},
            {'name': 'Rallytails', 'entityType': 'project', 'observations': ['2026-12-24 Rallytails unrelated project mentioning CL-732 and Checklist.']},
            {'name': 'Heir to the Darklord', 'entityType': 'project', 'observations': [f'2026-12-24 darklord item {i} mentioning Checklist' for i in range(20)]},
        ],
        'relations': [
            {'from': 'Checklist', 'to': 'Checklist Pass 40 (CL-T166)', 'relationType': 'tracks'},
            {'from': 'Checklist', 'to': 'Murder Express', 'relationType': 'cross_project_link'},
        ],
    }


class EvidenceMemoryLookupTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.ev_root = self.root / 'evidence'
        self.graph = _build_large_fixture(self.ev_root)

    def test_late_matches_newest_first_ordering_and_missing_dates(self):
        res = eml.query_observations(
            self.graph, ticket='CL-732', project='Checklist', limit=20,
            evidence_root=self.ev_root, stale_after_days=30, now_epoch=BASE_EPOCH,
        )
        items = res['items']
        self.assertEqual(len(items), 9)
        self.assertTrue(all(i['entity'].startswith('Checklist') for i in items))
        # Decoy CL-7320 / ACL-732 (obs 240) and baseline 0..239 must not match.
        self.assertFalse(any(i['observation_index'] == 240 and i['entity'] == 'Checklist' for i in items))
        timestamps = [i['timestamp'] for i in items]
        self.assertEqual(timestamps[:7], [
            '2026-12-24T15:30:00Z', '2026-12-24T12:00:00Z', '2026-12-24T10:47:00Z',
            '2026-12-23', '2026-12-22T21:15:00Z', '2026-12-21', '2026-12-20',
        ])
        # Undated observations come after dated matches in descending insertion order.
        self.assertEqual(timestamps[7:], [None, None])
        self.assertGreater(items[7]['observation_index'], items[8]['observation_index'])
        oldest = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', order='oldest', limit=20, check_evidence=False)
        self.assertEqual([i['timestamp'] for i in oldest['items'][:2]], ['2026-12-20', '2026-12-21'])
        self.assertEqual([i['timestamp'] for i in oldest['items'][-2:]], [None, None])

    def test_bounded_excerpts_centered_on_deep_match_and_deduplicated_repeats(self):
        res = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', limit=10,
                                     max_excerpt_chars=180, evidence_root=self.ev_root, now_epoch=BASE_EPOCH)
        deep = next(i for i in res['items'] if i['timestamp'] == '2026-12-24T10:47:00Z')
        self.assertTrue(deep['truncated'])
        self.assertLessEqual(len(deep['excerpt']), 180)
        self.assertIn('CL-732', deep['excerpt'])
        self.assertGreater(deep['observation_chars'], 900)
        repeat = next(i for i in res['items'] if i['timestamp'] == '2026-12-23')
        self.assertEqual(repeat['match_count'], 4)
        self.assertEqual([l['path'] for l in repeat['evidence_links']], ['/evidence/checklist/2026-12-24-cl-732-valid.md'])
        self.assertEqual(repeat['out_of_scope_evidence_count'], 1)

    def test_topic_query_filename_date_fallback_and_structured_observations(self):
        mini = {'entities': [{'name': 'Checklist', 'entityType': 'project', 'observations': [
            'Backup retention check passed (/evidence/checklist/2026-12-22-backup.md).',
            {'text': 'Backup retention follow-up completed.', 'timestamp': '2026-12-24T18:00:00Z'},
            'Unrelated UI animation note on 2026-12-24.',
        ]}]}
        res = eml.query_observations(mini, topic='backup retention', project='Checklist', check_evidence=False)
        self.assertEqual(len(res['items']), 2)
        self.assertEqual([i['timestamp'] for i in res['items']], ['2026-12-24T18:00:00Z', '2026-12-22'])

    def test_stable_keyset_pagination_across_pages_and_concurrent_append(self):
        seen_ids: list[str] = []
        cursor, pages = None, 0
        while True:
            page = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', limit=2,
                                          cursor=cursor, check_evidence=False)
            pages += 1
            seen_ids.extend(i['observation_id'] for i in page['items'])
            cursor = page['pagination']['next_cursor']
            if not page['pagination']['has_more']:
                self.assertIsNone(cursor)
                break
        self.assertEqual(pages, 5)
        self.assertEqual(len(seen_ids), 9)
        self.assertEqual(len(set(seen_ids)), 9)
        # Appending a newer observation between page 1 and page 2 must not duplicate page 1's last item.
        p1 = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', limit=3, check_evidence=False)
        mutated = json.loads(json.dumps(self.graph))
        mutated['entities'][0]['observations'].append('2026-12-25T01:00:00Z CL-732 brand new entry.')
        p2 = eml.query_observations(mutated, ticket='CL-732', project='Checklist', limit=3,
                                    cursor=p1['pagination']['next_cursor'], check_evidence=False)
        p1_ids = {i['observation_id'] for i in p1['items']}
        p2_ids = {i['observation_id'] for i in p2['items']}
        self.assertTrue(p1_ids.isdisjoint(p2_ids))
        self.assertEqual(len(p2_ids), 3)

    def test_cursor_rejects_tampering_and_scope_mismatch(self):
        p1 = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', limit=2, check_evidence=False)
        cur = p1['pagination']['next_cursor']
        self.assertIsNotNone(cur)
        for kwargs in ({'ticket': 'CL-732', 'project': 'Murder Express', 'cursor': cur},
                       {'ticket': 'CL-719', 'project': 'Checklist', 'cursor': cur},
                       {'ticket': 'CL-732', 'project': 'Checklist', 'cursor': 'not-valid-base64!!!'}):
            with self.assertRaises(ValueError):
                eml.query_observations(self.graph, **kwargs, check_evidence=False)

    def test_privacy_project_scope_isolation_and_secret_redaction(self):
        res = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', limit=20,
                                     evidence_root=self.ev_root, now_epoch=BASE_EPOCH)
        self.assertEqual(res['stats']['entities_scanned'], 5)
        self.assertEqual(res['stats']['entities_in_scope'], 2)
        self.assertEqual(res['stats']['entities_excluded'], 3)
        serialized = json.dumps(res)
        for forbidden in ('Murder Express', 'Rallytails', 'Darklord', 'supersecretvalue123456',
                          'abcdefghij123456', '/evidence/murder-express/'):
            self.assertNotIn(forbidden, serialized)
        deep = next(i for i in res['items'] if i['timestamp'] == '2026-12-24T10:47:00Z')
        self.assertTrue(deep['redacted'])
        self.assertIn('[REDACTED]', deep['excerpt'])
        self.assertIn('[REDACTED_OUT_OF_SCOPE_EVIDENCE]', deep['excerpt'])
        # Querying for a redacted secret or out-of-scope evidence path yields zero oracle hits.
        self.assertEqual(eml.query_observations(self.graph, query='supersecretvalue123456', project='Checklist', check_evidence=False)['items'], [])
        # Explicit opt-in unions /evidence/nalgrove/ with /evidence/checklist/ without widening to unrelated projects (f-1).
        with_ng = eml.query_observations(self.graph, ticket='CL-732', project='Checklist',
                                         allowed_evidence_topics=['nalgrove'], evidence_root=self.ev_root)
        repeat = next(i for i in with_ng['items'] if i['timestamp'] == '2026-12-23')
        self.assertEqual([l['path'] for l in repeat['evidence_links']], [
            '/evidence/checklist/2026-12-24-cl-732-valid.md',
            '/evidence/nalgrove/2026-12-23-checklist-deploy.md',
        ])
        self.assertEqual(repeat['out_of_scope_evidence_count'], 0)
        self.assertNotIn('Murder Express', json.dumps(with_ng))

    def test_stale_missing_empty_superseded_and_escaping_evidence_links(self):
        res = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', limit=20,
                                     evidence_root=self.ev_root, stale_after_days=30, now_epoch=BASE_EPOCH)
        by_path = {link['path']: link for item in res['items'] for link in item['evidence_links']}
        self.assertEqual((by_path['/evidence/checklist/2026-12-24-cl-732-valid.md']['status'],
                          by_path['/evidence/checklist/2026-12-24-cl-732-valid.md']['stale']), ('valid', False))
        self.assertEqual((by_path['/evidence/checklist/2026-12-21-cl-732-missing.md']['status'],
                          by_path['/evidence/checklist/2026-12-21-cl-732-missing.md']['reason']), ('missing', 'file_not_found'))
        self.assertEqual((by_path['/evidence/checklist/2026-12-21-cl-732-empty.md']['status'],
                          by_path['/evidence/checklist/2026-12-21-cl-732-empty.md']['reason']), ('stale', 'empty_file'))
        self.assertEqual((by_path['/evidence/checklist/2026-12-20-cl-732-ruled-out.md']['status'],
                          by_path['/evidence/checklist/2026-12-20-cl-732-ruled-out.md']['reason']), ('stale', 'marked_ruled_out'))
        self.assertEqual((by_path['/evidence/checklist/2026-10-01-cl-732-old.md']['status'],
                          by_path['/evidence/checklist/2026-10-01-cl-732-old.md']['reason']), ('stale', 'older_than_threshold'))
        self.assertEqual((by_path['/evidence/checklist/../../outside-secret.txt']['status'],
                          by_path['/evidence/checklist/../../outside-secret.txt']['reason']), ('invalid', 'invalid_path'))
        self.assertEqual((by_path['/evidence/checklist/escape-link.md']['status'],
                          by_path['/evidence/checklist/escape-link.md']['reason']), ('invalid', 'outside_evidence_root'))
        self.assertNotIn('must never be read', json.dumps(res))
        unchecked = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', limit=2,
                                           evidence_root=self.ev_root, check_evidence=False)
        self.assertEqual(unchecked['stats']['evidence_files_checked'], 0)
        self.assertTrue(all(l['status'] == 'unchecked' for i in unchecked['items'] for l in i['evidence_links']))

    def test_whole_entity_compatibility_and_bytes_and_reads_reduction(self):
        whole = eml.export_whole_entities(self.graph, project='Checklist', raw_mcp=True)
        self.assertEqual(sorted(whole.keys()), ['entities', 'relations'])
        self.assertEqual([e['name'] for e in whole['entities']], ['Checklist', 'Checklist Pass 40 (CL-T166)'])
        self.assertEqual(len(whole['entities'][0]['observations']), 260)
        self.assertEqual(len(whole['relations']), 1)
        self.assertNotIn('supersecretvalue123456', json.dumps(whole))
        capped = eml.export_whole_entities(self.graph, allowed_entities=['Checklist'], observation_limit=2, raw_mcp=True)
        self.assertEqual((len(capped['entities'][0]['observations']), capped['entities'][0]['observationCount']), (2, 260))

        full_bytes = len(json.dumps(whole, separators=(',', ':')).encode('utf-8'))
        full_obs_reads = sum(len(e['observations']) for e in whole['entities'])
        self.assertGreater(full_bytes, 110_000)
        self.assertGreaterEqual(full_obs_reads, 260)

        excerpts = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', limit=3,
                                          evidence_root=self.ev_root, now_epoch=BASE_EPOCH)
        self.assertEqual(excerpts['stats']['observations_returned'], 3)
        self.assertLess(excerpts['stats']['response_bytes'], full_bytes * 0.05)
        self.assertGreaterEqual(excerpts['stats']['byte_reduction_ratio'], 0.95)
        self.assertLessEqual(excerpts['stats']['evidence_files_checked'], 2)
        self.assertGreater(full_obs_reads / excerpts['stats']['observations_returned'], 80)

    def test_cli_jsonl_stdin_whole_entity_and_error_exit(self):
        jsonl_path = self.root / 'memory.jsonl'
        lines = [json.dumps({'type': 'entity', **e}) for e in self.graph['entities']]
        lines += [json.dumps({'type': 'relation', **r}) for r in self.graph['relations']]
        jsonl_path.write_text('\n'.join(lines) + '\n', encoding='utf-8')

        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = eml.main(['--input', str(jsonl_path), '--project', 'Checklist', '--ticket', 'CL-732',
                           '--limit', '2', '--evidence-root', str(self.ev_root)])
        self.assertEqual(rc, 0)
        data = json.loads(buf.getvalue())
        self.assertEqual((data['mode'], len(data['items']), data['pagination']['total_matches']), ('excerpts', 2, 9))

        mcp_json = json.dumps({'entities': self.graph['entities'], 'relations': self.graph['relations']})
        buf_in = io.StringIO()
        with patch.object(sys, 'stdin', io.StringIO(mcp_json)), contextlib.redirect_stdout(buf_in):
            rc_whole = eml.main(['--input', '-', '--mode', 'whole_entity', '--project', 'Checklist', '--raw-mcp'])
        self.assertEqual(rc_whole, 0)
        whole_cli = json.loads(buf_in.getvalue())
        self.assertEqual([e['name'] for e in whole_cli['entities']], ['Checklist', 'Checklist Pass 40 (CL-T166)'])

        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            rc_err = eml.main(['--input', str(jsonl_path), '--cursor', 'bad-cursor'])
        self.assertEqual(rc_err, 2)
        self.assertIn('invalid pagination cursor', err.getvalue())

    def test_review_regressions_cross_project_symlink_multiline_excerpt_and_hardening(self):
        # f-2: symlink inside /evidence/checklist/ pointing to /evidence/murder-express/ must be rejected before stat/read.
        sym_graph = {'entities': [{'name': 'Checklist', 'entityType': 'project', 'observations': [
            '2026-12-24 CL-732 cross-topic symlink /evidence/checklist/cross-project-link.md',
        ]}]}
        sym_res = eml.query_observations(sym_graph, ticket='CL-732', project='Checklist', evidence_root=self.ev_root)
        link = sym_res['items'][0]['evidence_links'][0]
        self.assertEqual((link['status'], link['stale'], link['reason']), ('invalid', True, 'outside_evidence_scope'))
        self.assertNotIn('size_bytes', link)
        self.assertNotIn('mtime', link)

        # f-3: multi-line / repeated-whitespace observations must center bounded excerpts on the actual match.
        raw_ml = ('prefix   \n\n\n   ' * 40) + 'CL-732 TARGET MATCH HERE ' + ('tail ' * 60)
        ml_graph = {'entities': [{'name': 'Checklist', 'entityType': 'project', 'observations': [raw_ml]}]}
        ml_res = eml.query_observations(ml_graph, ticket='CL-732', project='Checklist', max_excerpt_chars=120, check_evidence=False)
        ml_ex = ml_res['items'][0]['excerpt']
        self.assertLessEqual(len(ml_ex), 120)
        self.assertIn('CL-732 TARGET MATCH HERE', ml_ex)
        direct_ex, direct_trunc = eml.make_bounded_excerpt(raw_ml, (raw_ml.index('CL-732'), raw_ml.index('CL-732') + 6), max_chars=120)
        self.assertTrue(direct_trunc)
        self.assertIn('CL-732 TARGET MATCH HERE', direct_ex)

        # a-1: JSON-quoted secret keys are redacted cleanly while preserving JSON quoting.
        js_graph = {'entities': [{'name': 'Checklist', 'entityType': 'project', 'observations': [
            '2026-12-24 CL-732 payload {"claim_token": "supersecretvalue123456", "api_key": "mysecretapikey99"}',
        ]}]}
        js_res = eml.query_observations(js_graph, ticket='CL-732', project='Checklist', check_evidence=False)
        self.assertTrue(js_res['items'][0]['redacted'])
        self.assertNotIn('supersecretvalue123456', js_res['items'][0]['excerpt'])
        self.assertNotIn('mysecretapikey99', js_res['items'][0]['excerpt'])
        self.assertIn('"claim_token": "[REDACTED]"', js_res['items'][0]['excerpt'])

    def test_review_regressions_cursor_types_entity_intersection_and_cli_topic_union(self):
        # a-2: crafted cursor keeping valid q with mistyped k entries raises ValueError (CLI exit 2), never TypeError.
        p1 = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', limit=2, check_evidence=False)
        cur = p1['pagination']['next_cursor']
        decoded = json.loads(base64.urlsafe_b64decode(cur + '=' * (-len(cur) % 4)).decode())
        for bad_k in (['0', -1, -1, 'Checklist', 'abc'], [True, 0, 0, 'Checklist', 'abc'], [0, 0, 0, 99, 'abc']):
            bad_cur = base64.urlsafe_b64encode(json.dumps({**decoded, 'k': bad_k}, separators=(',', ':')).encode()).decode().rstrip('=')
            with self.assertRaises(ValueError):
                eml.query_observations(self.graph, ticket='CL-732', project='Checklist', cursor=bad_cur, check_evidence=False)
            err = io.StringIO()
            with patch.object(sys, 'stdin', io.StringIO(json.dumps(self.graph))), contextlib.redirect_stderr(err):
                self.assertEqual(eml.main(['--input', '-', '--project', 'Checklist', '--ticket', 'CL-732', '--cursor', bad_cur, '--no-check-evidence']), 2)

        # a-3: --entity intersects with --project and never widens past --project.
        blocked = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', allowed_entities=['Murder Express'], check_evidence=False)
        self.assertEqual((blocked['items'], blocked['stats']['entities_in_scope']), ([], 0))
        blocked_whole = eml.export_whole_entities(self.graph, project='Checklist', allowed_entities=['Murder Express'], raw_mcp=True)
        self.assertEqual(blocked_whole['entities'], [])
        narrowed = eml.query_observations(self.graph, ticket='CL-732', project='Checklist', allowed_entities=['Checklist'], check_evidence=False)
        self.assertEqual({i['entity'] for i in narrowed['items']}, {'Checklist'})
        self.assertEqual(narrowed['pagination']['total_matches'], 8)

        # f-1 CLI check: --project Checklist --allow-evidence-topic nalgrove keeps both checklist and nalgrove links.
        out = io.StringIO()
        with patch.object(sys, 'stdin', io.StringIO(json.dumps(self.graph))), contextlib.redirect_stdout(out):
            rc = eml.main(['--input', '-', '--project', 'Checklist', '--ticket', 'CL-732',
                           '--allow-evidence-topic', 'nalgrove', '--evidence-root', str(self.ev_root)])
        self.assertEqual(rc, 0)
        cli_rep = next(i for i in json.loads(out.getvalue())['items'] if i['timestamp'] == '2026-12-23')
        self.assertEqual([l['path'] for l in cli_rep['evidence_links']], [
            '/evidence/checklist/2026-12-24-cl-732-valid.md',
            '/evidence/nalgrove/2026-12-23-checklist-deploy.md',
        ])


if __name__ == '__main__':
    unittest.main()
