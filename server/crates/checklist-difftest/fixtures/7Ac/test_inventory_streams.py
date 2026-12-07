"""Exercise each logical inventory population under every wire mutation."""

from pathlib import Path
import tempfile
import unittest

from sealed_inventory import CASES, MUTATIONS, admit, build_cases
from evidence import Refusal


class InventoryStreams(unittest.TestCase):
    def test_catalog_admission_rejects_each_wire_mutation(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            build_cases(root)
            self.assertEqual(admit(root / "valid")["counts"],
                             {"files": 2, "excluded": 2, "external_reference": 2, "captured": 3})
            for case in range(len(CASES)):
                for mutation in MUTATIONS:
                    with self.subTest(case=case, mutation=mutation), self.assertRaises(Refusal):
                        admit(root / f"{case}-{mutation}")
