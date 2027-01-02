"""Blind scoring against all 40 existing reports of the same pairing."""
import csv
from collections import Counter
from pathlib import Path

from pilot import Handler, Identity, Report, suggest

PROVIDERS = {"G": "GitHub", "S": "Sentry"}


def identity(channel, number):
    if channel == "M":
        return None
    return Identity(PROVIDERS[channel], "host.invalid", "demo", str(number))


def cases():
    with Path(__file__).with_name("cases.txt").open(encoding="utf8") as stream:
        rows = csv.reader(stream, delimiter="|")
        next(rows)
        for number, (pair, truth, new, old, fixed, title, prior) in enumerate(rows, 1):
            query = Report(f"Q{number}", title, int(new), identity(pair[0], number))
            target = Report(f"T{number}", prior, int(old), identity(pair[1], number),
                            None if fixed == "-" else int(fixed))
            yield pair, truth, query, target


def record(counts, misses, errors, query, target, truth, hits):
    duplicates = [h.target for h in hits if h.kind == "duplicate"]
    counts["suggestions"] += len(duplicates)
    counts["true"] += truth == "duplicate"
    counts["correct"] += truth == "duplicate" and target in duplicates
    if truth == "duplicate" and target not in duplicates:
        misses.append(query.key)
    for candidate in duplicates:
        if truth != "duplicate" or candidate != target:
            errors.append(f"{query.key}->{candidate.key}")
    if any(h.target == target and h.kind == truth for h in hits):
        counts[truth] += 1


def measure(rows):
    pool = [target for _, _, _, target in rows]
    keys = frozenset(row.key for _, _, query, target in rows for row in (query, target))
    actor = Handler("tester", "sandbox", keys, keys)
    counts = Counter()
    misses, false_positives = [], []
    for _, truth, query, target in rows:
        hits = suggest(actor, query, pool, set())
        record(counts, misses, false_positives, query, target, truth, hits)
    return counts, misses, false_positives


def passes(counts):
    return (counts["true"] == 60 and counts["correct"] >= 48
            and 10 * counts["correct"] >= 9 * counts["suggestions"])


def summary(pair, counts):
    tp, offered, total = counts["correct"], counts["suggestions"], counts["true"]
    print(f"{pair} precision {tp}/{offered} ({tp/max(1, offered):.1%}), "
          f"top-three recall {tp}/{total} ({tp/total:.1%}), "
          f"related {counts['related']}/{total//2}, regressions {counts['regression']}/{total//2}")


def main():
    rows = list(cases())
    total = Counter()
    for pair in ("MG", "MS", "GS"):
        counts, misses, errors = measure([row for row in rows if row[0] == pair])
        total.update(counts)
        summary(pair, counts)
        print("  misses", misses, "false positives", errors)
    summary("All", total)
    print("Accuracy gate", "pass" if passes(total) else "fail - explicit search only")


if __name__ == "__main__":
    main()
