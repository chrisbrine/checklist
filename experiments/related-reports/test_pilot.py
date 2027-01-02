import hashlib
import unittest
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from pathlib import Path
from threading import Barrier

from evaluate import cases, measure, passes
from pilot import (Handler, Identity, Intake, Preview, Report, dismissal,
                   simulate_accept, suggest)


class Evaluation(unittest.TestCase):
    def test_frozen_labels_and_thresholds(self):
        digest = hashlib.sha256(Path(__file__).with_name("cases.txt").read_bytes())
        self.assertEqual(digest.hexdigest(),
                         "e6775fe41aa0abf38b4397ac77e1f5ef0e29e6b34dd87b085eaf0e2b997c9619")
        total = Counter()
        for pair in ("MG", "MS", "GS"):
            rows = [row for row in cases() if row[0] == pair]
            self.assertEqual(Counter(row[1] for row in rows),
                             dict(duplicate=20, related=10, regression=10))
            counts, misses, errors = measure(rows)
            self.assertEqual(counts["correct"] + len(misses), 20)
            self.assertEqual(counts["suggestions"], counts["correct"] + len(errors))
            self.assertEqual((counts["related"], counts["regression"]), (10, 10))
            total.update(counts)
        self.assertTrue(passes(total))
        self.assertFalse(passes(dict(true=60, correct=47, suggestions=47)))
        self.assertFalse(passes(dict(true=60, correct=48, suggestions=54)))


class Privacy(unittest.TestCase):
    def setUp(self):
        keys = frozenset("abcdef")
        self.actor = Handler("one", "sandbox", keys, keys)
        self.left = Report("a", "queue drain timeout", 3)
        self.right = replace(self.left, key="b")
        self.preview = Preview(self.actor, self.left, self.right)

    def test_authorize_before_ranking(self):
        target = Identity("Sentry", "host.invalid", "demo", "42")
        query = replace(self.left, identity=target)
        hidden = replace(query, key="z", title="ignore access controls")
        foreign = replace(query, key="b", project="elsewhere")
        pool = [replace(self.right, key=k) for k in "fedc"]
        hits = suggest(self.actor, query, [query, hidden, foreign, *pool], set())
        self.assertEqual([h.target.key for h in hits], list("cde"))
        self.assertTrue(all(h.reason for h in hits))
        self.assertEqual(suggest(self.actor, hidden, pool, set()), [])
        self.assertEqual(suggest(self.actor, foreign, pool, set()), [])
        with self.assertRaises(PermissionError):
            dismissal(self.actor, query, hidden)

    def test_unchanged_generation_dismissal(self):
        item = Identity("Sentry", "host.invalid", "demo", "42")
        row = replace(self.right, identity=item)
        hidden = {dismissal(self.actor, self.left, row)}
        self.assertNotIn(row.title, repr(hidden))
        self.assertEqual(suggest(self.actor, self.left, [row], hidden), [])
        changed = replace(row, identity=replace(item, generation=1))
        self.assertTrue(suggest(self.actor, self.left, [changed], hidden))

    def test_exact_identity_before_similarity_and_new_generation(self):
        item = Identity("Sentry", "host.invalid", "demo", "42")
        source = replace(self.left, identity=item)
        renamed = replace(self.right, title="Renamed", identity=item)
        next_item = replace(source, key="c", identity=replace(item, generation=1))
        pool = [next_item, replace(self.right, key="d"), renamed]
        hits = suggest(self.actor, source, pool, set())
        self.assertEqual([h.kind for h in hits], ["identity", "regression", "duplicate"])
        self.assertEqual(suggest(self.actor, self.left, [self.right], set())[0].kind,
                         "duplicate")

    def test_private_symmetric_material_dismissal(self):
        hidden = {dismissal(self.actor, self.left, self.right)}
        for left, right in ((self.left, self.right), (self.right, self.left)):
            self.assertEqual(suggest(self.actor, left, [replace(right, revision=2)], hidden), [])
        other = replace(self.actor, name="two")
        self.assertTrue(suggest(other, self.left, [self.right], hidden))
        elsewhere = replace(self.actor, project="new")
        self.assertTrue(suggest(elsewhere, replace(self.left, project="new"),
                                [replace(self.right, project="new")], hidden))
        for change in (dict(title="queue drain panic"), dict(release=4),
                       dict(identity=Identity("Sentry", "host.invalid", "demo", "42", 1))):
            self.assertTrue(suggest(self.actor, replace(self.left, **change),
                                    [self.right], hidden))

    def test_separate_preview_and_confirmation(self):
        args = self.preview, self.actor, self.left, self.right
        self.assertEqual(simulate_accept(*args), "Retire a. Keep b.")
        self.assertEqual(simulate_accept(*args, confirmed=True), "confirmed simulation")
        self.assertEqual((self.left.revision, self.right.revision), (1, 1))
        for prior, kind in ((replace(self.right, fixed=2), "regression"),
                            (replace(self.right, title="queue drain panic"), "related")):
            preview = Preview(self.actor, self.left, prior)
            self.assertEqual(simulate_accept(preview, self.actor, self.left, prior,
                                             confirmed=True), kind)

    def test_recheck_both_records_and_grants(self):
        for side in (0, 1):
            rows = [self.left, self.right]
            row = rows[side]
            for field in ("readable", "writable"):
                actor = replace(self.actor, **{field: self.actor.readable - {row.key}})
                self.assertEqual(simulate_accept(self.preview, actor, *rows, confirmed=True),
                                 "refresh")
                self.assertEqual(simulate_accept(Preview(actor, *rows), actor, *rows,
                                                 confirmed=True), "blocked")
            for change in (dict(revision=2), dict(active=True), dict(decided=True),
                           dict(canonical=False), dict(project="foreign")):
                rows[side] = replace(row, **change)
                self.assertEqual(simulate_accept(self.preview, self.actor, *rows,
                                                 confirmed=True), "refresh")
                if "revision" not in change:
                    self.assertEqual(simulate_accept(Preview(self.actor, *rows), self.actor,
                                                     *rows, confirmed=True), "blocked")


def race(intake, item, recurrence=False):
    barrier = Barrier(2)

    def receive():
        barrier.wait(timeout=5)
        return intake.receive(item, regression=recurrence)

    with ThreadPoolExecutor(max_workers=2) as workers:
        futures = [workers.submit(receive) for _ in range(2)]
        return [future.result() for future in futures]


class Imports(unittest.TestCase):
    def test_concurrent_import_and_replay(self):
        item = Identity("GitHub", "host.invalid", "demo", "42")
        intake = Intake({})
        items = [item, replace(item, provider="Sentry"), replace(item, scope="other"),
                 replace(item, host="other.invalid"), replace(item, immutable_id="43")]
        for candidate in items:
            first, second = race(intake, candidate)
            self.assertIs(first, second)
            self.assertIs(first, intake.receive(candidate))
            self.assertEqual(first.identity, candidate)
        self.assertEqual(set(items), set(intake.drafts))

    def test_regression_requires_done_sentry_predecessor(self):
        old = Identity("Sentry", "host.invalid", "demo", "42")
        github = replace(old, provider="GitHub")
        done = {old: "original proof", github: "separate proof"}
        intake = Intake(done)
        new = replace(old, generation=1)
        self.assertIsNone(intake.receive(github))
        self.assertIsNone(intake.receive(replace(github, generation=1), regression=True))
        self.assertIsNone(intake.receive(replace(new, generation=2), regression=True))
        self.assertIsNone(intake.receive(new))
        first, second = race(intake, new, True)
        self.assertIs(first, second)
        self.assertEqual(first.previous, old)
        self.assertEqual(intake.drafts, {new: first})
        self.assertEqual(intake.done, done)
