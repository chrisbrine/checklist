"""Unit tests for CL-691 sql_plans build-guard selection in affected.py."""

import tempfile
import unittest
from pathlib import Path

import affected
from affected import SERVICE_GATES, STORE_LEDGER, WorkspaceRoutes, plan
from test_affected import package


class AffectedSqlPlanTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.real_root = affected.ROOT
        cls.packages = affected.workspace_packages(cls.real_root)
        cls.routes = WorkspaceRoutes(cls.real_root, cls.packages)

    def test_sql_plans_is_registered_as_database_service_gate(self):
        self.assertEqual(SERVICE_GATES["sql_plans"], ("CHECKLIST_TEST_DATABASE_URL",))

    def test_migration_and_sql_files_select_sql_plans(self):
        cases = (
            f"{STORE_LEDGER}/070230_schema_hygiene_fk_indexes.sql",
            "crates/checklist-store-media-authoring/src/lists/listed_items.sql",
            "sql/catalog.json",
            "sql/function_statements.sql",
            "sql/plan-allowlist.toml",
            "sql/production-stats.json",
        )
        for path in cases:
            with self.subTest(path=path):
                _, _, gates = plan(self.real_root, {path}, "test", routes=self.routes)
                self.assertIn("sql_plans", gates)

    def test_sqlx_rust_file_selects_sql_plans_while_non_sqlx_does_not(self):
        sqlx_file = "crates/checklist-store-review/src/claim.rs"
        non_sqlx_file = "crates/checklist-objects/src/lib.rs"
        _, _, sqlx_gates = plan(self.real_root, {sqlx_file}, "test", routes=self.routes)
        _, _, plain_gates = plan(self.real_root, {non_sqlx_file}, "test", routes=self.routes)
        self.assertIn("sql_plans", sqlx_gates)
        self.assertNotIn("sql_plans", plain_gates)

    @staticmethod
    def _demo_routes(root):
        pkgs = [
            package("checklist-store-core", root=root),
            package("demo", ["checklist-store-core"], root=root),
            package(
                "checklist-difftest",
                ["checklist-store-core"],
                [("sql_plans", "tests/sql_plans.rs")],
                root=root,
            ),
        ]
        return WorkspaceRoutes(root, pkgs)

    def test_new_untracked_rust_file_with_sqlx_call_selects_sql_plans(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "server"
            sql_file = root / "crates/demo/src/queries.rs"
            plain_file = root / "crates/demo/src/model.rs"
            sql_file.parent.mkdir(parents=True, exist_ok=True)
            sql_file.write_text('async fn f(db: &mut Pg) { sqlx::query("SELECT 1"); }\n')
            plain_file.write_text("pub struct Model;\n")
            routes = self._demo_routes(root)
            _, _, sql_gates = plan(root, {"crates/demo/src/queries.rs"}, "test", routes=routes)
            _, _, plain_gates = plan(root, {"crates/demo/src/model.rs"}, "test", routes=routes)
            self.assertEqual(sql_gates, {"sql_plans"})
            self.assertEqual(plain_gates, set())

    def test_multiline_aliased_and_all_sqlx_imports_select_sql_plans(self):
        cases = (
            ("multiline.rs", "use sqlx::{\n    PgConnection,\n    query,\n};\n", True),
            ("alias.rs", "use sqlx::query as q;\n", True),
            ("mod_alias.rs", "use sqlx as dbx;\n", True),
            ("raw_sql.rs", "use sqlx::{\n    raw_sql as exec_raw,\n};\n", True),
            ("query_with.rs", "use sqlx::query_as_with;\n", True),
            ("query_file.rs", "use sqlx::query_file_as_unchecked;\n", True),
            ("unchecked.rs", "use sqlx::query_scalar_unchecked;\n", True),
            ("builder_alias.rs", "use sqlx::QueryBuilder as QB;\n", True),
            ("types_only.rs", "use sqlx::{\n    PgConnection,\n    Postgres,\n};\n", False),
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "server"
            src_dir = root / "crates/demo/src"
            src_dir.mkdir(parents=True, exist_ok=True)
            routes = self._demo_routes(root)
            for name, body, expect in cases:
                with self.subTest(name=name):
                    (src_dir / name).write_text(body)
                    _, _, gates = plan(root, {f"crates/demo/src/{name}"}, "test", routes=routes)
                    self.assertEqual("sql_plans" in gates, expect)


if __name__ == "__main__":
    unittest.main()
