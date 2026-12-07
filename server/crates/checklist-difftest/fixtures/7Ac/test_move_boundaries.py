"""Local regressions for move connection, storage and filesystem boundaries."""

from contextlib import contextmanager
from io import BytesIO
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, call, patch

import evidence
import garage
from evidence import Refusal, canonical, require_disjoint_trees, require_move_filesystems, sha
from fixture_garage import remove_bucket
from garage_durability import (COMPOSE, CONTAINER, HOST_CONFIG, HOST_STORAGE, check_receipt, docker, inspect,
                               load_config, recreate, serve_receipts,
                               require_bucket, require_local_storage_files, require_open_sqlite, serve,
                               storage_mount, storage_settings)
from postgres import postgres


DEADLINES = ("statement_timeout", "transaction_timeout", "lock_timeout",
             "idle_in_transaction_session_timeout", "idle_session_timeout")
TRANSPORT = ("tcp_keepalives_idle", "tcp_keepalives_interval", "tcp_keepalives_count",
             "tcp_user_timeout", "client_connection_check_interval")
FORMAT_CASES = {
    "array_nulls": ("off", "on"), "backslash_quote": ("on", "safe_encoding"),
    "bytea_output": ("escape", "hex"), "client_encoding": ("LATIN1", "UTF8"),
    "datestyle": ("German,DMY", "ISO,MDY"), "extra_float_digits": ("-3", "1"),
    "intervalstyle": ("sql_standard", "postgres"), "lc_monetary": ("POSIX", "C"),
    "lc_numeric": ("POSIX", "C"), "lc_time": ("POSIX", "C"), "quote_all_identifiers": ("on", "off"),
    "search_path": ("public", "pg_catalog,pg_temp"), "standard_conforming_strings": ("off", "on"),
    "timezone": ("America/Vancouver", "UTC"), "timezone_abbreviations": ("Australia", "Default"),
    "transform_null_equals": ("on", "off"), "xmlbinary": ("hex", "base64"), "xmloption": ("document", "content"),
}
HEX = "a" * 64
CONFIG = {"data_fsync": True, "metadata_fsync": True, "replication_factor": 1, "consistency_mode": "consistent",
          "db_engine": "sqlite", "metadata_dir": "/var/lib/garage/meta", "data_dir": "/var/lib/garage/data"}
REQUESTS = b"after_probe\nbefore_readback\nafter_readback\nbefore_promotion\n"


class PostgreSQLSession(unittest.TestCase):
    def test_every_output_and_parsing_setting_is_pinned_at_startup_and_in_the_snapshot(self):
        inherited = " ".join(f"-c {name}={value}" for name, (value, _) in FORMAT_CASES.items())
        with (patch.dict(os.environ, {"PGOPTIONS": inherited, "PGCLIENTENCODING": "LATIN1"}),
              patch("postgres.subprocess.Popen") as child):
            process = child.return_value.__enter__.return_value
            process.stdout = BytesIO(b"true\nmove_verify_end_1\n")
            with postgres():
                startup = child.call_args.args[0][-1]
                first, readiness = [call.args[0].decode() for call in process.stdin.write.call_args_list]
                self.assertEqual(child.call_args.kwargs["env"]["PGCLIENTENCODING"], "UTF8")
                self.assertIn("current_setting('server_encoding')='UTF8'", readiness)
                shown = {"datestyle": "ISO, MDY", "search_path": "pg_catalog, pg_temp"}
                for name, (other, expected) in FORMAT_CASES.items():
                    with self.subTest(setting=name):
                        self.assertIn(f"-c {name}={expected}", startup)
                        self.assertNotIn(f"-c {name}={other}", startup)
                        sql_value = expected if name == "search_path" else f"'{expected}'"
                        self.assertIn(f"SET LOCAL {name}={sql_value};", first)
                        self.assertIn(f"current_setting('{name}')='{shown.get(name, expected)}'", readiness)

    def test_each_timeout_is_overridden_at_connect_and_in_the_snapshot(self):
        inherited = " ".join(f"-c {name}=1" for name in DEADLINES + TRANSPORT)
        with (patch.dict(os.environ, {"PGOPTIONS": inherited, "PGSERVICE": "bounded-role"}),
              patch("postgres.subprocess.Popen") as child):
            process = child.return_value.__enter__.return_value
            process.stdout = BytesIO(b"true\nmove_verify_end_1\n")
            with postgres():
                startup = child.call_args.args[0][-1]
                self.assertIn("options='", startup)
                first, readiness = [call.args[0].decode() for call in process.stdin.write.call_args_list]
                for setting in DEADLINES + TRANSPORT:
                    with self.subTest(setting=setting):
                        self.assertIn(f"-c {setting}=0", startup)
                        self.assertNotIn(f"-c {setting}=1", startup)
                        self.assertIn(f"SET LOCAL {setting}=0;", first)
                for setting in DEADLINES:
                    self.assertIn(f"current_setting('{setting}')='0'", readiness)
                self.assertIn("connect_timeout=10", startup.split())
                for setting in ("keepalives", "tcp_user_timeout"):
                    self.assertIn(f"{setting}=0", child.call_args.args[0][-1].split())
                for setting in ("keepalives_idle", "keepalives_interval", "keepalives_count"):
                    self.assertNotIn(f" {setting}=", startup)

    def test_refuses_nonzero_session_deadline_or_refused_override(self):
        for output in (b"false\nmove_verify_end_1\n", b""):
            with self.subTest(output=output), patch("postgres.subprocess.Popen") as child:
                child.return_value.__enter__.return_value.stdout = BytesIO(output)
                with self.assertRaises(Refusal), postgres():
                    self.fail("deadline clearance was unproved")


class GarageFixtureLifecycle(unittest.TestCase):
    def test_removes_objects_and_aborts_uploads_before_admin_delete(self):
        service = Mock()
        service.client.get_paginator.side_effect = {
            "list_objects_v2": Mock(**{"paginate.return_value": [{}, {"Contents": [{"Key": "completed"}]}]}),
            "list_multipart_uploads": Mock(**{"paginate.return_value": [
                {"Uploads": [{"Key": "pending", "UploadId": "upload-id"}]}, {},
            ]}),
        }.__getitem__
        with (patch("fixture_garage.data_plane"), patch("fixture_garage.Garage", return_value=service),
              patch("fixture_garage.admin", service.admin)):
            service.bucket = "move-fixture"
            remove_bucket("bucket-id", {"bucket": service.bucket})
        self.assertEqual(service.mock_calls, [
            call.client.get_paginator("list_objects_v2"),
            call.client.delete_object(Bucket="move-fixture", Key="completed"),
            call.client.get_paginator("list_multipart_uploads"),
            call.client.abort_multipart_upload(Bucket="move-fixture", Key="pending", UploadId="upload-id"),
            call.admin("DeleteBucket", method="POST", id="bucket-id"),
        ])


class GarageStorage(unittest.TestCase):
    def test_move_hook_reports_failure_before_decoding_its_receipt(self):
        from rehearsal import hook

        with TemporaryDirectory() as temp, evidence.Directory(Path(temp).resolve()) as directory:
            for output, status, message in (("", 1, "command failed"),
                                            ("broken", 0, "command returned invalid JSON"),
                                            ("{}", 1, "command failed")):
                with self.subTest(status=status, output=output):
                    script = f"print({output!r}); raise SystemExit({status})"
                    with self.assertRaisesRegex(Refusal, f"move db_import {message}"):
                        hook([sys.executable, "-B", "-c", script], {}, "db_import", directory.fd)

    def test_docker_endpoint_cannot_name_another_hosts_pid_namespace(self):
        with (patch.dict(os.environ, {"DOCKER_HOST": "ssh://other", "DOCKER_CONTEXT": "elsewhere"}),
              patch("garage_durability.subprocess.run") as run):
            docker("inspect", "fixture")
            self.assertEqual(run.call_args.args[0], ["docker", "--host", "unix:///var/run/docker.sock", "inspect", "fixture"])
            self.assertFalse({"DOCKER_HOST", "DOCKER_CONTEXT"} & run.call_args.kwargs["env"].keys())

    def test_host_hook_keeps_one_stream_open_until_the_second_receipt(self):
        from rehearsal import garage_hook

        script = ('import sys\n'
                  'print("first", flush=True)\n'
                  'assert sys.stdin.buffer.readline() == b"before_promotion\\n"\n'
                  'print("second", flush=True)\n')
        with TemporaryDirectory() as temp, evidence.Directory(Path(temp).resolve()) as directory:
            with garage_hook([sys.executable, "-B", "-c", script], {}, directory.fd) as process:
                self.assertEqual(process.stdout.readline(32), b"first\n")
                process.stdin.write(b"before_promotion\n")
                process.stdin.flush()
                self.assertEqual(process.stdout.readline(32), b"second\n")
            self.assertEqual(process.returncode, 0)

    def test_refuses_container_command_or_environment_that_changes_runtime_config(self):
        binds = [["/etc/garage.toml", str(HOST_CONFIG), "bind", False],
                 ["/var/lib/garage", str(HOST_STORAGE), "bind", True], None]
        inspected = {"pid": 1, "image": "dxflrs/garage:v2.6.0", "path": "/garage", "args": ["server"],
                     "overrides": "", "storageMounts": binds, "project": "checklist", "service": "garage",
                     "configFiles": str(COMPOSE), "name": "/" + CONTAINER}
        with patch("garage_durability.docker", return_value=canonical(inspected)) as docker:
            self.assertEqual(inspect("fixture"), inspected)
            template = docker.call_args.args[-2]
            self.assertIn('"GARAGE_CONFIG_FILE"', template)
            self.assertIn('"GARAGE_RPC_HOST"', template)
            for changed in ({"overrides": "GARAGE_CONFIG_FILE"}, {"overrides": "GARAGE_RPC_HOST"},
                            {"args": ["-c", "/other/garage.toml", "server"]}):
                with self.subTest(changed=changed), self.assertRaisesRegex(Refusal, "unrecognized running Garage"):
                    docker.return_value = canonical(inspected | changed)
                    inspect("fixture")
            for changed in ([binds[0], None], [binds[0], ["/var/lib/garage", "/tmp/garage", "bind", True], None],
                            [["/etc/garage.toml", str(HOST_CONFIG), "bind", True], *binds[1:]]):
                with self.subTest(binds=changed), self.assertRaisesRegex(Refusal, "binds differ"):
                    docker.return_value = canonical(inspected | {"storageMounts": changed})
                    inspect("fixture")

    def test_prechecked_file_cannot_admit_an_old_process(self):
        before = {"id": HEX, "pid": 19, "imageId": "image"}
        after = before | {"id": "b" * 64, "pid": 20}
        storage = {"config_sha256": HEX, "settings": CONFIG}
        history = []

        @contextmanager
        def mounted(current, *, require_handles):
            self.assertEqual(current, before)
            self.assertFalse(require_handles)
            history.append("mounted rendered file checked")
            yield storage, []

        def compose(*args, **_kwargs):
            self.assertIn("--force-recreate", args)
            self.assertIn("--no-deps", args)
            self.assertEqual(args[-1], "garage")
            history.append("recreate")

        with (patch("garage_durability.open_storage", side_effect=mounted),
              patch("garage_durability.inspect") as inspect,
              patch("garage_durability.docker", side_effect=compose),
              patch("garage_durability.process_generation") as generation):
            for observed, process in ((before, [19, 51]), (after, [19, 51]),
                                      (after | {"imageId": "other"}, [20, 52])):
                with self.subTest(observed=observed, process=process):
                    inspect.side_effect = [before, observed]
                    generation.side_effect = [[19, 51], process]
                    with self.assertRaisesRegex(Refusal, "did not replace"):
                        recreate(CONTAINER)
            inspect.side_effect = [before, after]
            generation.side_effect = [[19, 51], [20, 52]]
            self.assertEqual(recreate(CONTAINER), (after, [20, 52], storage))
        self.assertEqual(history, ["mounted rendered file checked", "recreate"] * 4)

    def test_a_later_receipt_requires_the_same_process_generation(self):
        current = {"id": HEX, "pid": 20}
        storage = {"settings": CONFIG, "config_sha256": HEX, "directories": [[1, 1], [2, 2]]}
        paths = [(4, "1", "10"), (5, "2", "11")]
        reader, writer = os.pipe()
        self.addCleanup(os.close, writer)

        @contextmanager
        def opened(_current):
            yield storage, paths

        with (patch("garage_durability.recreate", return_value=(current, [20, 51], storage)),
              patch("garage_durability.os.pidfd_open", return_value=reader, create=True),
              patch("garage_durability.inspect", return_value=current),
              patch("garage_durability.process_generation", side_effect=[[20, 51]] * 3 + [[20, 52]]),
              patch("garage_durability.open_storage", side_effect=opened),
              patch("garage_durability.require_bucket", return_value=HEX),
              patch("garage_durability.require_local_storage_files") as walk,
              patch("garage_durability.flush"), patch("garage_durability.sys.stdin") as stdin,
              patch("builtins.print") as output):
            stdin.buffer = BytesIO(REQUESTS)
            with self.assertRaisesRegex(Refusal, "process changed"):
                serve(CONTAINER, "attempt", HEX)
            self.assertEqual(walk.call_args_list, [call(4), call(5)])
            output.assert_called_once()

    def test_mounted_config_identity_and_bytes_without_wall_clock_ordering(self):
        with TemporaryDirectory() as directory:
            proc = Path(directory)
            mounted = proc / "root/etc/garage.toml"
            mounted.parent.mkdir(parents=True)
            raw = "\n".join(f"{name} = {canonical(value).decode()}" for name, value in CONFIG.items()).encode()
            mounted.write_bytes(raw)
            host = proc / "garage.toml"
            os.link(mounted, host)
            with patch("garage_durability.HOST_CONFIG", host):
                self.assertEqual(load_config(proc), (CONFIG, sha(raw)))
                mounted.write_bytes(raw + b"\n# changed bytes")
                self.assertNotEqual(load_config(proc)[1], sha(raw))
                replacement = proc / "replacement.toml"
                replacement.write_bytes(raw)
                replacement.replace(host)
                with self.assertRaisesRegex(Refusal, "differs from its host file"):
                    load_config(proc)

    def test_admin_proves_one_live_local_storage_node_and_exact_bucket(self):
        node = {"id": HEX, "isUp": True, "draining": False, "role": {"capacity": 1}}
        rpc_client = {"id": "client", "isUp": True, "draining": False, "role": None}
        with (patch("garage_durability.docker", return_value=(HEX + "@local\n").encode()),
              patch("garage_durability.admin") as admin):
            admin.side_effect = [{"nodes": [node, rpc_client]}, {"id": "bucket"}]
            self.assertEqual(require_bucket("fixture", "bucket"), HEX)
            self.assertEqual(admin.call_args_list, [call("fixture", "GetClusterStatus", None),
                                                     call("fixture", "GetBucketInfo", {"id": "bucket"})])
            for nodes in ([node, node], [node | {"id": "remote"}], [node | {"isUp": False}],
                          [node | {"draining": True}], [node | {"role": {"capacity": None}}]):
                with self.subTest(nodes=nodes), self.assertRaisesRegex(Refusal, "one live local storage node"):
                    admin.side_effect = [{"nodes": nodes}]
                    require_bucket("fixture", "bucket")
            admin.side_effect = [{"nodes": [node]}, {"id": "another"}]
            with self.assertRaisesRegex(Refusal, "another bucket"):
                require_bucket("fixture", "bucket")

    def test_refuses_each_unproved_configuration_member(self):
        for name, value in (("data_fsync", False), ("metadata_fsync", False), ("data_fsync", None),
                            ("metadata_fsync", None), ("replication_factor", True), ("replication_factor", 3),
                            ("consistency_mode", "degraded"), ("consistency_mode", "dangerous"),
                            ("replication_mode", "none"), ("db_engine", "lmdb"), ("db_engine", "fjall"),
                            ("metadata_dir", "/tmp/meta"), ("data_dir", [{"path": "/tmp/block"}]),
                            ("metadata_dir", "/var/lib/garage/even-if-ext4"), ("data_dir", "/var/lib/garage/alt"),
                            ("data_dir", CONFIG["metadata_dir"] + "/blocks")):
            with self.subTest(name=name, value=value), self.assertRaises(Refusal):
                storage_settings(CONFIG | {name: value})
        default_mode = CONFIG.copy()
        del default_mode["consistency_mode"]
        self.assertEqual(storage_settings(default_mode), CONFIG)

    def test_refuses_unproved_metadata_or_block_mount(self):
        root = Path("/var/lib/garage")
        for directory in ("meta", "data"):
            path = root / directory
            valid = ("1", "8:1", root, b"ext4", {b"rw"})
            self.assertEqual(storage_mount(path, [valid], "1"), "8:1")
            for changed in (("2", "8:1", root, b"ext4", {b"rw"}),
                            ("1", "0:1", root, b"tmpfs", {b"rw"}),
                            ("1", "8:1", root, b"ext4", {b"ro"}),
                            ("1", "8:1", root, b"ext4", {b"rw", b"nobarrier"}),
                            ("1", "8:1", root, b"ext4", {b"rw", b"barrier=0"})):
                with self.subTest(directory=directory, changed=changed), self.assertRaises(Refusal):
                    storage_mount(path, [changed], "1")
            nested = ("2", "8:2", path / "nested", b"ext4", {b"rw"})
            with self.subTest(directory=directory, nested=True), self.assertRaises(Refusal):
                storage_mount(path, [valid, nested], "1")

    def test_receipt_is_bound_to_phase_bucket_attempt_and_successful_sync(self):
        storage = {"settings": CONFIG, "config_sha256": HEX, "directories": [[1, 1], [1, 2]], "node": HEX,
                   "container": HEX, "process": [11, 19]}
        proof = {"storage": storage, "phase": "before_promotion", "bucket_id": HEX,
                 "attempt": "attempt", "synced": True}
        self.assertEqual(check_receipt(proof, "attempt", HEX, "before_promotion"), storage)
        for changed in ({"synced": False}, {"phase": "preflight"}, {"bucket_id": "other"}, {"attempt": "other"}):
            with self.subTest(changed=changed), self.assertRaises(Refusal):
                check_receipt(proof | changed, "attempt", HEX, "before_promotion")

    def test_open_database_and_wal_belong_to_the_verified_metadata_tree(self):
        with TemporaryDirectory() as root:
            # The fixture process holds both descriptors, just as Garage does.
            directory = Path(root)
            with ((directory / "db.sqlite").open("wb") as database,
                  (directory / "db.sqlite-wal").open("wb") as wal,
                  evidence.Directory(directory.resolve()) as metadata):
                proc = directory / "proc"
                fds = proc / "fd"
                fds.mkdir(parents=True)
                for stream in (database, wal):
                    (fds / str(stream.fileno())).symlink_to(stream.name)
                require_open_sqlite(proc, metadata.fd)
                incomplete = directory / "incomplete"
                (incomplete / "fd").mkdir(parents=True)
                (incomplete / "fd/1").symlink_to(database.name)
                with self.assertRaisesRegex(Refusal, "does not hold"):
                    require_open_sqlite(incomplete, metadata.fd)

    def test_refuses_symlinked_block_shard_or_sqlite_wal(self):
        with TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            outside = root / "outside"
            outside.mkdir()
            for index, path in enumerate(("data/af/06", "meta/db.sqlite", "meta/db.sqlite-wal")):
                sample = root / str(index)
                relative = Path(path)
                link = sample / relative
                link.parent.mkdir(parents=True, exist_ok=True)
                link.symlink_to(outside)
                with self.subTest(path=path), evidence.Directory(sample / relative.parts[0]) as directory:
                    with self.assertRaisesRegex(Refusal, "symlink"):
                        require_local_storage_files(directory.fd)

    def test_both_syncs_use_original_error_tracking_descriptors(self):
        current = {"id": HEX}
        storage = {"settings": CONFIG, "config_sha256": HEX, "directories": [[1, 1], [2, 2]]}
        deployment = storage | {"node": HEX, "container": HEX, "process": [11, 19]}
        original, reopened = [(4, "1", "10"), (5, "2", "11")], [(6, "1", "10"), (7, "2", "11")]
        checked = storage, reopened

        @contextmanager
        def opened(_current):
            yield checked

        with (patch("garage_durability.require_bucket", return_value=HEX),
              patch("garage_durability.open_storage", side_effect=opened),
              patch("garage_durability.flush") as flush, patch("garage_durability.sys.stdin") as stdin,
              patch("builtins.print") as output):
            run = lambda: serve_receipts(Mock(), "attempt", HEX, deployment, original, current=current)
            stdin.buffer = BytesIO(REQUESTS)
            run()
            self.assertEqual(flush.call_args_list, [call(4), call(5), call(4), call(5)])
            self.assertEqual(output.call_count, 5)
            flush.reset_mock(side_effect=True)
            flush.side_effect = [None, None, Refusal("Garage filesystem sync failed")]
            stdin.buffer = BytesIO(REQUESTS)
            output.reset_mock()
            with self.assertRaisesRegex(Refusal, "filesystem sync failed"):
                run()
            self.assertEqual(output.call_count, 4)
            for observed, paths in ((storage | {"config_sha256": "b" * 64}, reopened),
                                    (storage | {"directories": [[1, 2], [2, 2]]}, reopened),
                                    (storage, [(6, "1", "20"), reopened[1]])):
                with self.subTest(observed=observed, paths=paths):
                    checked = observed, paths
                    stdin.buffer = BytesIO(REQUESTS)
                    flush.reset_mock(side_effect=True)
                    with self.assertRaisesRegex(Refusal, "changed after preflight"):
                        run()
                    self.assertEqual(flush.call_args_list, [call(4), call(5)])


class CompletedObjects(unittest.TestCase):
    def setUp(self):
        self.destination = {"endpoint": "http://localhost", "bucket": "attempt"}
        self.namespace = f"system/imports/target/{HEX}/namespace"
        self.token = b"n" * 16
        self.blob = b"committed"
        object_proof = (str(len(self.blob)), sha(self.blob))
        self.journal = {"server": "server", "incarnation": "target", "target_incarnation": "target",
                        "promotion_incarnation": "target", "build": HEX, "bucket": "attempt", "manifest_sha256": HEX,
                        "namespace_verified": True, "namespace_sha256": sha(self.token), "object_namespace": HEX}
        self.receipt = {"target": {"journal": self.journal, "objects": {"objects": 1,
                        "sha256": sha(canonical(["blob", object_proof]) + b"\n")}}}
        self.recorded = {"blob": [*object_proof, True, True]}

    def check(self, objects, *, uploads=(), journal_change=None):
        client = Mock()
        client.get_paginator.return_value.paginate.return_value = [{"Contents": [{"Key": key} for key in objects]}]
        client.get_object.side_effect = lambda Bucket, Key: {"ContentLength": len(objects[Key]),
                                                             "Body": BytesIO(objects[Key])}
        client.list_multipart_uploads.return_value = {"Uploads": uploads, "IsTruncated": False}
        readback = garage.Garage(self.destination, 0, client=client)
        with (patch("garage.postgres") as connection, patch("garage.object_journal", return_value=self.recorded),
              patch("garage.Garage", return_value=readback)):
            db = connection.return_value.__enter__.return_value
            db.one.return_value = self.journal | {"mode": "writable", "promoted": True} | (journal_change or {})
            garage.verify_completed_objects(self.destination, self.receipt)
        return [call.kwargs["Key"] for call in client.get_object.call_args_list]

    def test_exact_completed_inventory_and_bytes_are_read_again(self):
        self.assertEqual(self.check({self.namespace: self.token, "blob": self.blob}), [self.namespace, "blob"])

    def test_refuses_each_missing_extra_corrupt_or_unfinished_object(self):
        good = {self.namespace: self.token, "blob": self.blob}
        for objects, uploads, reason in (({self.namespace: self.token}, (), "object is missing"),
                                         ({"blob": self.blob}, (), "object is missing"),
                                         (good | {"extra": b"x"}, (), "unexpected"),
                                         (good | {"blob": b"z" * len(self.blob)}, (), "object bytes differ"),
                                         (good | {self.namespace: b"z" * 16}, (), "object bytes differ"),
                                         (good, ["upload"], "unfinished uploads")):
            with self.subTest(objects=objects, uploads=uploads), self.assertRaisesRegex(Refusal, reason):
                self.check(objects, uploads=uploads)

    def test_refuses_changed_database_identity_or_object_journal(self):
        good = {self.namespace: self.token, "blob": self.blob}
        for change in ({"incarnation": "another"}, {"bucket": "another"}, {"mode": "read_only"},
                       {"promoted": False}, {"namespace_sha256": "another"}):
            with self.subTest(change=change), self.assertRaisesRegex(Refusal, "another database or namespace"):
                self.check(good, journal_change=change)
        self.recorded["blob"][2] = False
        with self.assertRaisesRegex(Refusal, "unproved object row"):
            self.check(good)


class DirectoryAliases(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name).resolve()
        self.workspace, self.source = root / "workspace", root / "preserved"
        self.workspace.mkdir()
        self.source.mkdir()
        (self.source / "data").mkdir()
        (self.workspace / "attempt").mkdir()
        workspace_root = patch("evidence.workspace_root", return_value=root)
        workspace_root.start()
        self.addCleanup(workspace_root.stop)
        self.native_mount = (root, evidence.MOVE_FILESYSTEMS[sys.platform], root.stat().st_dev)
        mounts = patch("evidence.mount_points", return_value=[self.native_mount])
        mounts.start()
        self.addCleanup(mounts.stop)

    def test_bind_root_alias_of_an_internal_directory_in_either_direction(self):
        for alias, original in ((self.workspace, self.source / "data"), (self.source, self.workspace / "attempt")):
            alias_id = evidence.file_id(alias.stat())
            original_id = evidence.file_id(original.stat())
            file_id = evidence.file_id
            with (self.subTest(alias=alias.name), patch("evidence.file_id", side_effect=lambda info:
                  original_id if file_id(info) == alias_id else file_id(info)),
                  self.assertRaisesRegex(Refusal, "must be disjoint")):
                require_disjoint_trees(self.workspace, self.source)

    def test_directory_hardlink_or_cycle_repeats_identity(self):
        first, repeated = self.source / "data", self.source / "duplicate"
        repeated.mkdir()
        first_id = evidence.file_id(first.stat())
        repeated_id = evidence.file_id(repeated.stat())
        file_id = evidence.file_id
        with (patch("evidence.file_id", side_effect=lambda info:
              first_id if file_id(info) == repeated_id else file_id(info)),
              self.assertRaisesRegex(Refusal, "repeated directory identity")):
            require_disjoint_trees(self.workspace, self.source)

    def test_actual_file_hardlink_alias_precedes_any_workspace_write(self):
        from rehearsal import operate

        source = self.source / "protected"
        source.write_bytes(b"protected")
        attempt_file = self.workspace / "attempt" / "alias"
        os.link(source, attempt_file)
        baseline = source.stat()
        with patch("rehearsal.workspace_lock") as lock, self.assertRaisesRegex(Refusal, "must be disjoint"):
            operate({"scratch": str(self.workspace), "preserved": {"root": str(self.source)}}, HEX, "cutover")
        lock.assert_not_called()
        self.assertTrue(source.samefile(attempt_file))
        self.assertEqual(source.stat().st_nlink, baseline.st_nlink)
        self.assertEqual(source.stat().st_ctime_ns, baseline.st_ctime_ns)

    def test_source_and_workspace_each_require_the_native_filesystem(self):
        for platform, native in (("darwin", "apfs"), ("linux", "ext4")):
            with patch.object(evidence.sys, "platform", platform):
                accepted = [(self.source, native, 1), (self.workspace, native, 2)]
                require_move_filesystems({1, 2}, accepted)
                for device in (1, 2):
                    for kind in ("ecryptfs", "tmpfs", "ramfs", "overlay", "nullfs", "nfs", "fuse.ext4",
                                 "ext4" if platform == "darwin" else "apfs", "unknown", None):
                        with self.subTest(platform=platform, device=device, kind=kind), self.assertRaises(Refusal):
                            mounts = [(path, kind if mounted == device else fs, mounted)
                                      for path, fs, mounted in accepted if mounted != device or kind is not None]
                            require_move_filesystems({1, 2}, mounts)

    def test_workspace_must_be_strictly_below_documented_root_before_any_write(self):
        from rehearsal import operate

        declared = self.workspace.parent / "approved"
        declared.mkdir()
        approved = declared / "move"
        approved.mkdir()
        with patch("evidence.workspace_root", return_value=declared):
            evidence.require_workspace_root(approved)
            for path in (self.workspace, declared, approved / ".."):
                profile = {"scratch": str(path), "preserved": {"root": str(self.source)}}
                with (self.subTest(path=path), patch("rehearsal.workspace_lock") as lock,
                      self.assertRaisesRegex(Refusal, "documented root")):
                    operate(profile, HEX, "cutover")
                lock.assert_not_called()

    def test_mount_inside_either_tree_including_same_device_file_bind(self):
        for root in (self.workspace, self.source):
            directory, file = root / "mount", root / "file"
            directory.mkdir()
            file.touch()
            for mount in (directory, file):
                with (self.subTest(root=root.name, mount=mount.name),
                      patch("evidence.mount_points", return_value=[self.native_mount, (mount, *self.native_mount[1:])]),
                      self.assertRaisesRegex(Refusal, "nested mount")):
                    require_disjoint_trees(self.workspace, self.source)

    @unittest.skipUnless(sys.platform == "darwin", "macOS APFS system and data volumes required")
    def test_actual_apfs_firmlink_and_data_volume_group_alias(self):
        alias = Path("/System/Volumes/Data") / self.source.relative_to("/")
        if not alias.exists() or not alias.samefile(self.source):
            self.skipTest("fixture is outside the boot volume group")
        for workspace, preserved in ((alias / "data", self.source), (alias, self.source / "data")):
            with self.subTest(workspace=workspace), self.assertRaisesRegex(Refusal, "must be disjoint"):
                require_disjoint_trees(workspace, preserved)


class LocalDurability(unittest.TestCase):
    def test_platform_flush_and_error_propagation(self):
        for platform, invoke in (("darwin", call(42, 51)), ("linux", call(42))):
            with (self.subTest(platform=platform), patch.object(evidence.sys, "platform", platform),
                  patch.object(evidence.fcntl, "F_FULLFSYNC", 51, create=True),
                  patch.object(evidence.fcntl, "fcntl") as full_sync, patch.object(evidence.os, "fsync") as fsync):
                active, unused = (full_sync, fsync) if platform == "darwin" else (fsync, full_sync)
                evidence.sync_local(42)
                self.assertEqual(active.call_args_list, [invoke])
                unused.assert_not_called()
                active.side_effect = OSError("synthetic sync failure")
                with self.assertRaisesRegex(OSError, "synthetic sync failure"):
                    evidence.sync_local(42)

    def test_file_flush_precedes_directory_flush(self):
        with TemporaryDirectory() as root:
            path = Path(root).resolve() / "cutover.json"
            observed = []

            def sync(fd):
                observed.append((os.path.samestat(os.fstat(fd), path.parent.stat()), path.exists()))

            with patch("evidence.sync_local", side_effect=sync):
                evidence.write_json(path, {"durable": True})
            self.assertEqual(observed, [(False, False), (True, True)])
