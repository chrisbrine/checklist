from hashlib import sha256
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import tarfile
import tempfile
import unittest

from affected_inputs import discover


PACKAGE = "server/crates/demo"
RUST = f"{PACKAGE}/src/lib.rs"
MANIFEST = f"{PACKAGE}/Cargo.toml"
DEFAULT_MANIFEST = b'[package]\nname = "demo"\n'
SCRIPTS = Path(__file__).resolve().parent
LOCAL = (SCRIPTS / "service-gates.sh").read_text()
REMOTE = (SCRIPTS / "service-gates-remote.sh").read_text()
SNAPSHOT = LOCAL[LOCAL.index("source_snapshot()"):LOCAL.index("# These functions run")]
SYNC = REMOTE.split("# without deleting them.", 1)[1].split("\nPY\n", 1)[0].split("<<'PY'\n", 1)[1]
MARKER = ".gate-build-inputs.json"


class BuildInputDiscoveryTests(unittest.TestCase):
    def paths(self, source, files, *, scripts=None, manifest=DEFAULT_MANIFEST):
        sources = {RUST: source.encode(), MANIFEST: manifest, **(scripts or {})}

        def read(name, origin):
            if name not in files:
                raise ValueError(f"missing {name} referenced by {origin}")
            return files[name]

        return discover(sources, {*files, "assets/unreferenced.txt"}, read)

    def test_compile_time_text_and_bytes_ignore_comments_and_unrelated_files(self):
        source = '''
            include_str!(r#"../../../../assets/hello.txt"#);
            include_bytes!("../../../../assets/hello.bin");
            // include_str!("../../../../assets/line-comment.txt");
            /* /* nested */ include_bytes!("../../../../assets/block-comment.bin"); */
            const EXAMPLE: &str = r#"include_str!("../../../../assets/in-string")"#;
        '''
        self.assertEqual(self.paths(source, {
            "assets/hello.txt": b"text", "assets/hello.bin": b"\x00\xff",
        }), {"assets/hello.txt": {RUST}, "assets/hello.bin": {RUST}})

    def test_path_modules_and_nested_rust_includes(self):
        source = '''
            #[path = "../../../../assets/entry.rs"] mod entry;
            mod nested {
                #[cfg_attr(unix, path = "../../../../../assets/nested.rs")]
                mod alternate;
            }
        '''
        actual = self.paths(source, {
            "assets/entry.rs": b'include_str!("message.txt");',
            "assets/nested.rs": b'include_bytes!("nested.dat");',
            "assets/message.txt": b"message",
            "assets/nested.dat": b"data",
        })
        self.assertEqual(actual, {
            "assets/entry.rs": {RUST}, "assets/nested.rs": {RUST},
            "assets/message.txt": {"assets/entry.rs"}, "assets/nested.dat": {"assets/nested.rs"},
        })

    def test_env_compile_path_uses_manifest_root(self):
        source = '''
            include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../assets/generated.rs"));
            include!(concat!(env!("OUT_DIR"), "/cargo-output.rs"));
        '''
        self.assertEqual(self.paths(source, {"assets/generated.rs": b""}),
                         {"assets/generated.rs": {RUST}})

    def test_default_build_script_tracks_file_directory_and_cc_inputs(self):
        build = f"{PACKAGE}/build.rs"
        script = b'''
            println!("cargo:rerun-if-changed=../../../assets/schema");
            let header = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/schema.h");
            println!("cargo::rerun-if-changed={}", header.display());
            cc::Build::new().files(["../../../assets/a.c", "../../../assets/b.c"]);
        '''
        files = {
            "assets/schema/input.json": b"{}", "assets/schema/nested/rows.csv": b"rows",
            "assets/schema.h": b"header", "assets/a.c": b"a", "assets/b.c": b"b",
        }
        self.assertEqual(self.paths("", files, scripts={build: script}),
                         {name: {build} for name in files})

    def test_manifest_can_name_an_external_build_script(self):
        manifest = DEFAULT_MANIFEST + b'build = "../../../tools/build.rs"\n'
        self.assertEqual(self.paths("", {
            "tools/build.rs": b'std::fs::read("../../../assets/seed.db");',
            "assets/seed.db": b"seed",
        }, manifest=manifest), {"tools/build.rs": {MANIFEST}, "assets/seed.db": {"tools/build.rs"}})

    def test_runtime_fixture_read_resolves_bound_path_and_directory(self):
        source = '''
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
            let fixture = dir.join("assets").join("runtime.json");
            let _ = std::fs::read(&fixture);
            let _ = std::fs::read_dir(dir.join("assets/records"));
            let _ = std::fs::read("../../../assets/relative.txt");
        '''
        files = {"assets/runtime.json": b"{}", "assets/records/a.csv": b"a",
                 "assets/relative.txt": b"relative"}
        self.assertEqual(self.paths(source, files), {name: {RUST} for name in files})

    def test_missing_external_input_reports_its_origin_for_each_form(self):
        forms = (
            ('include_str!("../../../../assets/missing");', {}),
            ('include_bytes!("../../../../assets/missing");', {}),
            ('#[path = "../../../../assets/missing"] mod item;', {}),
            ('include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../assets/missing"));', {}),
            ('std::fs::read("../../../assets/missing");', {}),
            ("", {f"{PACKAGE}/build.rs": b'println!("cargo:rerun-if-changed=../../../assets/missing");'}),
        )
        for source, scripts in forms:
            with self.subTest(source=source, build=bool(scripts)):
                with self.assertRaisesRegex(ValueError, r"missing assets/missing referenced by server/"):
                    self.paths(source, {}, scripts=scripts)


class BuildInputUploadTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="checklist-gate-inputs-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.files = {
            RUST: b'include_str!("../../../../assets/needed.txt");',
            MANIFEST: DEFAULT_MANIFEST,
            "server/scripts/check-quality.sh": b"#!/bin/sh\n",
            "assets/needed.txt": b"needed",
            "assets/unrelated.txt": b"unrelated",
            "quality/baseline.toml": b"# quality input",
        }
        for name, payload in self.files.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(payload)

    def snapshot(self, mode, references="", expected=""):
        # Keep Git out of the fixture. Supply only the candidate path list.
        stub = 'git() { printf "%s\\0" "${fixture_names[@]}"; }\n'
        command = 'mode=$1 ref=$2 expected=$3; shift 3; fixture_names=("$@")\n'
        command += stub + SNAPSHOT + '\nsource_snapshot "$mode" "$ref" "$expected"\n'
        return subprocess.run(
            ["bash", "-euc", command, "--", mode, references, expected, *self.files],
            cwd=self.root / "server", capture_output=True, timeout=15,
            env={**os.environ, "PYTHONPATH": str(SCRIPTS)},
        )

    def digest(self):
        result = self.snapshot("audit-digest")
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.decode().strip()

    def test_quality_upload_has_exact_generated_external_set(self):
        digest = self.digest()
        result = self.snapshot("audit-pack", expected=digest)
        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(fileobj=io.BytesIO(result.stdout)) as archive:
            self.assertEqual(set(archive.getnames()), {"assets/needed.txt", "quality/baseline.toml", MARKER})
            self.assertEqual(json.load(archive.extractfile(MARKER)),
                             {"assets/needed.txt": sha256(b"needed").hexdigest()})
        (self.root / "assets/needed.txt").write_bytes(b"changed")
        rejected = self.snapshot("audit-pack", expected=digest)
        self.assertEqual(rejected.returncode, 1)
        self.assertEqual(rejected.stdout, b"")
        self.assertIn(b"Quality inputs changed before upload", rejected.stderr)

    def test_missing_external_file_fails_before_upload_bytes(self):
        self.files[RUST] = b'include_str!("../../../../assets/missing.txt");'
        (self.root / RUST).write_bytes(self.files[RUST])
        result = self.snapshot("audit-pack", expected="unused")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, b"")
        self.assertIn(f"Missing or excluded Rust build input assets/missing.txt (referenced by {RUST})".encode(),
                      result.stderr)

    def test_paired_upload_scans_the_captured_source(self):
        capture = self.snapshot("pack")
        self.assertEqual(capture.returncode, 0, capture.stderr)
        reference = self.root / "pair"
        reference.mkdir()
        (reference / "candidate.tar").write_bytes(capture.stdout)
        digest = self.digest()
        (reference / "manifest.json").write_text(json.dumps({
            "candidate_archive_sha256": sha256(capture.stdout).hexdigest(),
            "quality_inputs_sha256": digest,
        }))
        (self.root / RUST).write_text('include_str!("../../../../assets/unrelated.txt");')
        result = self.snapshot("audit-pack", reference, digest)
        self.assertEqual(result.returncode, 0, result.stderr)
        with tarfile.open(fileobj=io.BytesIO(result.stdout)) as archive:
            self.assertIn("assets/needed.txt", archive.getnames())
            self.assertNotIn("assets/unrelated.txt", archive.getnames())

    def test_live_and_paired_packs_preserve_snapshot_links(self):
        link = "server/linked-input"
        hidden = "server/linked-input/outside.txt"
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "outside.txt").write_bytes(b"outside")
        (self.root / link).symlink_to(outside, target_is_directory=True)
        self.files.update({link: b"", hidden: b""})
        digest = self.snapshot("digest")
        self.assertEqual(digest.returncode, 0, digest.stderr)
        capture = self.snapshot("pack", expected=digest.stdout.decode().strip())
        self.assertEqual(capture.returncode, 0, capture.stderr)
        reference = self.root / "pair"
        reference.mkdir()
        (reference / "candidate.tar").write_bytes(capture.stdout)
        (reference / "manifest.json").write_text(json.dumps({
            "candidate_archive_sha256": sha256(capture.stdout).hexdigest(),
        }))
        paired = self.snapshot("pack", reference, digest.stdout.decode().strip())
        self.assertEqual(paired.returncode, 0, paired.stderr)
        for result in (capture, paired):
            with tarfile.open(fileobj=io.BytesIO(result.stdout)) as archive:
                member = archive.getmember(link)
                self.assertTrue(member.issym())
                self.assertEqual(member.linkname, str(outside))
                self.assertNotIn(hidden, archive.getnames())

    def test_remote_preflight_refuses_omitted_and_changed_manifest_members(self):
        lane, work, trash = (self.root / name for name in ("lane", "work", "trash"))
        work.mkdir()
        cargo = self.root / "source.tar"
        with tarfile.open(cargo, "w"):
            pass
        data = json.dumps({"assets/needed.txt": sha256(b"needed").hexdigest()}).encode()
        for name, message in ((None, b"Missing"), ("assets/needed.txt", b"Invalid")):
            with self.subTest(member=name):
                with tarfile.open(self.root / "quality.tar", "w") as archive:
                    append_file(archive, MARKER, data)
                    if name is not None:
                        append_file(archive, name, b"changed")
                result = subprocess.run(["python3", "-B", "-", lane, cargo, work, trash],
                                        input=SYNC.encode(), capture_output=True, timeout=12)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(message + b" Rust build input assets/needed.txt in service-gate upload", result.stderr)
                self.assertFalse(lane.exists())


class ServiceGateSyncLinkTests(unittest.TestCase):
    def setUp(self):
        fixture = Path(tempfile.mkdtemp(prefix="checklist-gate-sync-", dir=Path.home())).resolve()
        self.addCleanup(self.retire_fixture, fixture)
        self.lane, self.work, self.trash, self.outside = (
            fixture / name for name in ("lane", "work", "run-trash", "outside")
        )
        for directory in (self.lane, self.work, self.trash, self.outside):
            directory.mkdir()
        self.source = self.work / "source.tar"
        self.quality = self.work / "quality.tar"

    @staticmethod
    def retire_fixture(fixture):
        trash = Path.home() / ".Trash"
        trash.mkdir(exist_ok=True)
        fixture.rename(trash / fixture.name)

    def archive(self, bundle, files, external=None):
        with tarfile.open(bundle, "w") as snapshot:
            if bundle == self.quality:
                files = {".gate-build-inputs.json": json.dumps(external or {}).encode(), **files}
            for name, data in files.items():
                member = tarfile.TarInfo(name)
                if isinstance(data, str):
                    member.type = tarfile.SYMTYPE
                    member.linkname = data
                    snapshot.addfile(member)
                else:
                    member.mode = 0o644
                    member.size = len(data)
                    snapshot.addfile(member, io.BytesIO(data))

    def sync(self, source=None, quality=None, external=None):
        self.archive(self.source, source or {})
        self.archive(self.quality, quality or {}, external)
        return subprocess.run(
            ["python3", "-B", "-", self.lane, self.source, self.work, self.trash],
            input=SYNC, capture_output=True, text=True, timeout=12,
        )

    def plant(self, destination, placement, contents=None):
        parent = destination.parent if placement == "parent" else destination
        parent.parent.mkdir(parents=True, exist_ok=True)
        target = self.outside if placement == "parent" else self.outside / "outside-entry"
        parent.symlink_to(target, target_is_directory=placement == "parent")
        entry = self.outside / destination.name if placement == "parent" else target
        if contents is not None:
            entry.write_bytes(contents)
            entry.chmod(0o600)
        return entry

    def inventory(self):
        return {
            str(entry.relative_to(self.outside)): (
                stat.S_IMODE(entry.stat().st_mode),
                entry.stat().st_mtime_ns,
                entry.read_bytes() if entry.is_file() else None,
            )
            for entry in self.outside.rglob("*")
        }

    def test_directory_creation_refuses_links(self):
        for placement in ("leaf", "parent"):
            with self.subTest(placement=placement):
                self.lane = self.outside.parent / f"slot-{placement}"
                self.lane.mkdir()
                destination = self.lane / "server/target"
                self.plant(destination, placement)
                before = self.inventory()
                self.assertNotEqual(self.sync().returncode, 0)
                self.assertEqual(self.inventory(), before)

    def check_regular_link(self, placement, contents, payload, external=False, directory_target=False):
        self.lane = self.outside.parent / f"slot-{placement}"
        self.lane.mkdir()
        name = "external/data.txt" if external else "server/src/input.txt"
        target = self.plant(self.lane / name, placement, contents)
        if placement == "leaf" and directory_target:
            target.mkdir()
        before = self.inventory()
        if external:
            result = self.sync(quality={name: payload}, external={name: sha256(payload).hexdigest()})
        else:
            result = self.sync({name: payload})
        self.assertEqual(self.inventory(), before)
        if placement == "leaf":
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse((self.lane / name).is_symlink())
            self.assertEqual((self.lane / name).read_bytes(), payload)
            self.assertEqual(stat.S_IMODE((self.lane / name).stat().st_mode), 0o644)
        else:
            self.assertNotEqual(result.returncode, 0, result.stderr)

    def test_compare_refuses_links(self):
        for placement in ("leaf", "parent"):
            with self.subTest(placement=placement):
                contents = None if placement == "leaf" else b"old"
                self.check_regular_link(placement, contents, b"new", directory_target=True)

    def test_write_refuses_links(self):
        for placement in ("leaf", "parent"):
            with self.subTest(placement=placement):
                self.check_regular_link(placement, None, b"new", external=True)

    def test_permissions_refuse_links(self):
        for placement in ("leaf", "parent"):
            with self.subTest(placement=placement):
                self.check_regular_link(placement, b"same", b"same")

    def test_snapshot_links_are_copied_as_links(self):
        path = "server/src/input"
        stale = self.plant(self.lane / path, "leaf", b"outside")
        before = self.inventory()
        link = str(stale) + ".missing"
        result = self.sync({path: link})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(os.readlink(self.lane / path), link)
        self.assertEqual(self.inventory(), before)

    def test_snapshot_link_creation_refuses_linked_parent(self):
        path = "server/links/input"
        self.plant(self.lane / path, "parent")
        before = self.inventory()
        self.assertNotEqual(self.sync({path: "target"}).returncode, 0)
        self.assertEqual(self.inventory(), before)

    def test_failed_link_replace_unlinks_only_temporary_entry(self):
        name = "server/links/input"
        destination = self.lane / name
        destination.mkdir(parents=True)
        (destination / "keep").write_bytes(b"existing directory")
        (self.outside / "keep").write_bytes(b"outside data")
        before = self.inventory()
        result = self.sync({name: str(self.outside)})
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertEqual(list(destination.parent.iterdir()), [destination])
        self.assertEqual((destination / "keep").read_bytes(), b"existing directory")
        self.assertEqual(self.inventory(), before)

    def test_manifest_refuses_links(self):
        for placement in ("leaf", "parent"):
            with self.subTest(placement=placement):
                self.lane = self.outside.parent / f"slot-{placement}"
                self.plant(self.lane / "source-files", placement, b"")
                before = self.inventory()
                self.assertNotEqual(self.sync().returncode, 0)
                self.assertEqual(self.inventory(), before)

    def test_retirement_does_not_follow_links(self):
        name = "server/stale/old"
        self.plant(self.lane / name, "leaf", b"outside")
        (self.lane / "source-files").write_text(f"{name}\n")
        before = self.inventory()
        result = self.sync()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.trash / name).is_symlink())
        self.assertEqual(self.inventory(), before)

    def test_retirement_refuses_linked_source_and_destination_parents(self):
        for endpoint in ("source", "trash"):
            with self.subTest(endpoint=endpoint):
                self.lane = self.outside.parent / f"slot-{endpoint}"
                self.trash = self.outside.parent / f"trash-{endpoint}"
                name = f"server/stale/{endpoint}"
                start = self.lane / name
                if endpoint == "source":
                    self.plant(start, "parent", b"outside")
                else:
                    start.parent.mkdir(parents=True)
                    start.write_bytes(b"retired")
                    self.plant(self.trash / name, "parent")
                (self.lane / "source-files").write_text(f"{name}\n")
                before = self.inventory()
                self.assertNotEqual(self.sync().returncode, 0)
                self.assertEqual(self.inventory(), before)

    def test_empty_folder_retirement_does_not_follow_links(self):
        (self.outside / "empty").mkdir()
        (self.lane / "server").mkdir()
        stale = self.lane / "server/stale"
        stale.symlink_to(self.outside, target_is_directory=True)
        before = self.inventory()
        result = self.sync()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(stale.is_symlink())
        self.assertEqual(self.inventory(), before)

    def test_empty_folder_retirement_refuses_linked_scope_parent(self):
        (self.outside / "macos/Sources/empty").mkdir(parents=True)
        (self.lane / "apps").symlink_to(self.outside, target_is_directory=True)
        before = self.inventory()
        self.assertNotEqual(self.sync().returncode, 0)
        self.assertEqual(self.inventory(), before)

    def test_empty_folder_retirement_refuses_linked_trash_parent(self):
        path = "server/empty"
        (self.lane / path).mkdir(parents=True)
        self.plant(self.trash / "empty-source-folders" / path, "parent")
        before = self.inventory()
        self.assertNotEqual(self.sync().returncode, 0)
        self.assertEqual(self.inventory(), before)
        self.assertTrue((self.lane / path).is_dir())

    def test_reference_refuses_linked_leaf_and_parent(self):
        for placement in ("leaf", "parent"):
            with self.subTest(placement=placement):
                self.work = self.outside.parent / f"work-{placement}"
                self.work.mkdir()
                self.source, self.quality = self.work / "source.tar", self.work / "quality.tar"
                self.plant(self.work / "reference/catalog.json", placement)
                before = self.inventory()
                self.assertNotEqual(self.sync({"reference/catalog.json": b"{}"}).returncode, 0)
                self.assertEqual(self.inventory(), before)

    def test_mount_roots_refuse_links(self):
        self.plant(self.lane / "Package.swift", "leaf", b"outside")
        before = self.inventory()
        result = self.sync(quality={"Package.swift": str(self.outside)})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Linked service-gate mount source", result.stderr)
        self.assertEqual(os.readlink(self.lane / "Package.swift"), str(self.outside))
        self.assertEqual(self.inventory(), before)

    def test_bundle_retirement_does_not_follow_trash_leaf(self):
        self.plant(self.trash / "source.tar", "leaf", b"outside")
        before = self.inventory()
        result = self.sync()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.trash / "source.tar").is_symlink())
        with tarfile.open(self.trash / "source.tar") as snapshot:
            self.assertEqual(snapshot.getnames(), [])
        self.assertEqual(self.inventory(), before)

    def test_bundle_retirement_refuses_linked_trash_parent(self):
        self.trash = self.outside.parent / "linked-trash"
        self.trash.symlink_to(self.outside, target_is_directory=True)
        before = self.inventory()
        self.assertNotEqual(self.sync().returncode, 0)
        self.assertTrue(self.source.is_file())
        self.assertEqual(self.inventory(), before)

    def test_slot_lease_refuses_linked_leaf_and_parent(self):
        start = REMOTE.index("\nslot_path_is_linked() {")
        end = REMOTE.index("\nacquire_slot() {", start)
        for placement in ("leaf", "parent"):
            with self.subTest(placement=placement):
                root = self.outside.parent / f"root-{placement}"
                lane = root / "slots/2"
                self.plant(lane / "lease", placement, b"outside")
                before = self.inventory()
                script = REMOTE[start:end] + '\nroot=$1; slot_path_is_linked "$2"\n'
                result = subprocess.run(["bash", "-c", script, "--", root, lane], timeout=12)
                self.assertEqual(result.returncode, 0)
                self.assertEqual(self.inventory(), before)

    def test_host_input_refuses_linked_leaf_and_parent(self):
        start = REMOTE.index("\ncheck_host_input() {")
        end = REMOTE.index("\nprepare_s5_scratch() {", start)
        script = REMOTE[start:end] + '\nlane=$1; check_host_input server/tests/fixture\n'
        for placement in ("leaf", "parent"):
            with self.subTest(placement=placement):
                self.lane = self.outside.parent / f"slot-{placement}"
                self.plant(self.lane / "server/tests/fixture", placement, b"outside")
                before = self.inventory()
                result = subprocess.run(["bash", "-c", script, "--", self.lane], timeout=12)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(self.inventory(), before)


class LinuxAuditTests(unittest.TestCase):
    def test_darwin_strict_audit_runs_both_platforms_and_preserves_failure(self):
        self.assert_audit("Darwin", ["--strict-clippy"], "cargo\nlinux\n", linux_status=17)

    def test_source_only_and_linux_strict_do_not_start_remote_audit(self):
        cases = (("Darwin", ["--source-only"]), ("Linux", ["--strict-clippy"]),
                 ("Darwin", ["--strict-clippy", "--clippy-target", "x86_64-unknown-linux-gnu"]))
        for platform, flags in cases:
            with self.subTest(platform=platform, flags=flags):
                self.assert_audit(platform, flags, "cargo\n")

    def assert_audit(self, platform, flags, expected, linux_status=0):
        with tempfile.TemporaryDirectory(prefix="checklist-audit-") as directory:
            root = Path(directory)
            scripts = root / "server/scripts"
            scripts.mkdir(parents=True)
            audit = scripts / "check-quality.sh"
            audit.write_bytes((SCRIPTS / audit.name).read_bytes())
            for name, body in {
                "uname": f"printf '%s\\n' {platform}",
                "cargo": 'printf "cargo\\n"',
                "service-gates.sh": 'test "$*" = "--linux-audit --strict-clippy"; '
                                    f'printf "linux\\n"; exit {linux_status}',
            }.items():
                path = scripts / name
                path.write_text(f"#!/bin/sh\nset -eu\n{body}\n")
                path.chmod(0o700)
            result = subprocess.run(["sh", audit, *flags], text=True, capture_output=True, timeout=12,
                                    env={**os.environ, "PATH": f"{scripts}:{os.environ['PATH']}"})
            self.assertEqual(result.returncode, linux_status, result.stderr)
            self.assertEqual(result.stdout, expected)

    def test_worker_mounts_prebuilt_target_and_source_read_only(self):
        setup = REMOTE.split("\ncargo_mounts=()\n", 1)[1].split("\nif $has_recovery_probe", 1)[0]
        command = ('cargo_mounts=() cargo_env=(-e CARGO_HOME=/scratch/cargo)\nrole=$1\n'
                   'shared=/fixture/shared lane=/fixture/lane has_server_base=true has_native_cli=false\n'
                   + setup + '\nprintf "mount %s\\n" "${cargo_mounts[@]}"\n'
                             'printf "env %s\\n" "${cargo_env[@]}"\n')
        for role in ("single", "build", "test"):
            with self.subTest(role=role):
                run = subprocess.run(["bash", "-euc", command, "--", role], text=True,
                                     capture_output=True, timeout=12, check=True)
                if role == "test":
                    self.assertIn("/fixture/lane/server:/scratch/server:ro\n", run.stdout)
                    self.assertIn("/fixture/shared/artifacts/target:/scratch/server/target:ro\n", run.stdout)
                    self.assertIn("CHECKLIST_SERVER_BASE_WORK=/gate-run/server-base-fixtures", run.stdout)
                else:
                    self.assertIn("/fixture/lane/server:/scratch/server\n", run.stdout)
                self.assertEqual("CHECKLIST_GATE_PREBUILT=1" in run.stdout, role != "single")

    def test_nalgrove_audit_always_covers_assembled_and_forwards_strict_mode(self):
        configure = REMOTE.split("\ncheck_gate_quality()", 1)[1].split("\nbuild_selected_gates()", 1)[0]
        command = ('name=checklist-gates-fixture network=fixture lane=/fixture/lane rust_image=fixture\n'
                   'external_mounts=(-v /fixture/inputs:/scratch/inputs:ro)\n'
                   'create_container() { printf "%s\\n" "$@"; }; timeout() { :; }\n'
                   'CHECKLIST_GATE_STRICT=$1\ncheck_gate_quality()' + configure + '\ncheck_gate_quality')
        for strict in ("true", "false"):
            with self.subTest(strict=strict):
                result = subprocess.run(["bash", "-euc", command, "--", strict],
                                        text=True, capture_output=True, timeout=12, check=True)
                self.assertIn("--clippy-assembled\n", result.stdout)
                self.assertIn("/fixture/inputs:/scratch/inputs:ro\n", result.stdout)
                self.assertEqual("--strict-clippy\n" in result.stdout, strict == "true")


def append_file(archive, name, payload):
    member = tarfile.TarInfo(name)
    member.size = len(payload)
    archive.addfile(member, io.BytesIO(payload))


if __name__ == "__main__":
    unittest.main()
