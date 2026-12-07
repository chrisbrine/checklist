"""Keep snapshot file permissions separate from the original executable flag."""

from contextlib import closing
from copy import deepcopy
import shutil
from types import SimpleNamespace

from bundle import Bundle
from capture import descriptors, open_capture
from evidence import Refusal, canonical, decode, sha
from projection_frames import canonical_identity
from projections import Ledger, TABLES
from record_contract import FAMILIES
from streams import check_staged
from test_verify import Fixture, record, sample_bundle
from verify import capture_material, check_preserved_capture


class BackupModes(Fixture):
    def snapshot(self, case="normal", *, link=False):
        root, fence, _ = self.legacy(case)
        manifest_path = root / "manifest.json"
        manifest = decode(manifest_path.read_bytes())
        index, entry = next((index, entry) for index, entry in enumerate(descriptors(manifest))
                            if entry["descriptor"]["relativePath"].endswith("b.txt" if link else "a.txt"))
        loc = entry["descriptor"]["relativePath"]
        if manifest["format"] == 1:
            entry["descriptor"]["executable"] = True
        else:
            manifest["objects"]["entries"][index][4] = 1
        manifest_bytes = canonical(manifest)
        manifest_path.write_bytes(manifest_bytes)
        marker = decode(fence.read_bytes()) | {"source_manifest_sha256": sha(manifest_bytes)}
        marker_bytes = canonical(marker)
        fence.write_bytes(marker_bytes)
        if not link:
            (root / "managed" / loc).chmod(0o600)
        profile = {"capture": str(root), "fence": str(fence), "fence_sha256": sha(marker_bytes)}
        return profile, loc, manifest

    def preserved(self, action):
        profile, loc, manifest = self.snapshot()
        source = self.work / "preserved"
        shutil.copytree(profile["capture"], source, symlinks=True)
        for path in source.rglob("*"):
            if not path.is_symlink() and path.is_file():
                path.chmod(0o400)
        config = {"root": str(source), "source_root": manifest["sourceRoot"],
                  "database": "database.sqlite", "managed_prefix": "managed/"}
        return profile | {"action": action, "preserved": config}, source / "managed" / loc

    def test_capture_material_uses_manifest_flag_in_every_format(self):
        for case in ("normal", "compact-2", "compact-3"):
            with self.subTest(case=case):
                profile, loc, manifest = self.snapshot(case)
                expected = []
                for entry in descriptors(manifest):
                    desc = entry["descriptor"]
                    expected.append((desc["relativePath"], desc["kind"], loc == desc["relativePath"],
                                     entry["size"], entry["sha256"], sorted(desc["authorities"])))
                self.assertEqual(capture_material(profile)["managed"], sha(canonical(sorted(expected))))

    def test_preserved_backup_uses_manifest_flag(self):
        profile, _ = self.preserved("rehearse")
        self.assertEqual(check_preserved_capture(profile), capture_material(profile))

    def test_preserved_live_source_checks_executable_mode(self):
        profile, path = self.preserved("cutover")
        with self.assertRaisesRegex(Refusal, "managed executable mode differs"):
            check_preserved_capture(profile)
        path.chmod(0o500)
        self.assertEqual(check_preserved_capture(profile), capture_material(profile))

    def test_backup_link_still_requires_non_executable_descriptor(self):
        profile, _, _ = self.snapshot(link=True)
        with self.assertRaisesRegex(Refusal, "captured link cannot be executable"):
            capture_material(profile)

    def test_exported_inventory_still_checks_executable_flag(self):
        profile, loc, _ = self.snapshot()
        root = self.work / "bundle"
        with open_capture(profile["capture"], profile["fence"], profile["fence_sha256"]) as capture:
            digest = sample_bundle(root, capture)
            bundle = Bundle.load(root, capture, digest, FAMILIES)
            row = next(row for row in bundle.manifest["managed_inventory"] if row.get("source_locator") == loc)
            self.assertIs(row["executable"], True)
            row["executable"] = False
            with self.assertRaisesRegex(Refusal, "managed source inventory differs"):
                bundle.check_inventory()

    def test_destination_row_still_checks_executable_flag(self):
        profile, loc, manifest = self.snapshot()
        capture_material(profile)
        desc = next(entry["descriptor"] for entry in descriptors(manifest)
                    if entry["descriptor"]["relativePath"] == loc)
        file = {"path": "a.txt", "kind": "file", "executable": desc["executable"]}
        line = record("source_capture", "fixture-source_capture", {"files": [file]}, "1")
        data = canonical(line) + b"\n"
        staged = [1, canonical_identity("records", line["key"]).hex(), 1, data[:-1].hex()]
        check_staged(staged, data, line, "records", 1)
        file["executable"] = False
        staged[3] = canonical(line).hex()
        file["executable"] = True
        with self.assertRaisesRegex(Refusal, "PostgreSQL staged bytes, identity or ordinal differs"):
            check_staged(staged, data, line, "records", 1)

        table = "workflow_records"
        bundle = SimpleNamespace(manifest={"managed_inventory": []})
        with closing(Ledger(self.work / "expected.sqlite", bundle)) as ledger:
            ledger.expect("records", "source_capture", line)
            actual = ledger.expected_row(table, "fixture-source_capture")
            del actual["_body"]
            actual.update(details=deepcopy(line["body"]["data"]), payload_id=None)
            actual["details"]["files"][0]["executable"] = False
            with self.assertRaisesRegex(Refusal, "target workflow_records/source_capture differs: _body"):
                ledger.match(table, TABLES[table], actual)
            actual["details"]["files"][0]["executable"] = True
            ledger.match(table, TABLES[table], actual)
