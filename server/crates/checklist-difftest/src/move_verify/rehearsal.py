"""Run an offline move once against a destination owned by this attempt."""

from contextlib import ExitStack, contextmanager
from json import JSONDecodeError
import fcntl
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
from uuid import uuid4

from capture import check_sidecars, preserved_tree, read_legacy_file, uuid_text
from confirmation import confirm_owner
from evidence import (Directory, Refusal, canonical, decode, exact, require, require_disjoint_trees,
                      require_workspace_root, sha, sync_local, write_json)
from garage import Garage, probe_key, verify_completed_objects
from garage_durability import check_receipt
from inventory_streams import admit_catalogs
from move_limits import LIMITS
from move_progress import PreserveVerification, enter_promotion, report, tracking
from postgres import postgres, require_isolated
from promotion_delta import verify_approval, verify_promotion
from promotion_gate import await_promotion
from rehearsal_metrics import elapsed, rss, stamp, step_metrics
from schema_audit import acl_digest
from source_frames import check_sealed_streams, read_export_manifest
from source_preflight import scan_source
from target_checks import verify_empty_destination
from verify import (capture_material, check_managed_projection, check_preserved_capture, receipt_identity,
                    registered_identity, require_current_graph, verify)


HOOK_LIMIT = 64 * 1024


@contextmanager
def hook_process(action, environment, phase, lock, stdin):
    require(isinstance(action, list) and action and all(isinstance(arg, str) for arg in action),
            "invalid move command")
    with subprocess.Popen(action, env=os.environ | environment, stdin=stdin,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          start_new_session=True, pass_fds=(lock,)) as process:
        try:
            yield process
        except BaseException:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            raise
    require(process.returncode == 0, f"move {phase} command failed")


def hook(action, environment, phase, lock):
    limit = 512 * 1024 if phase == "preflight_import" else HOOK_LIMIT
    with hook_process(action, environment, phase, lock, subprocess.DEVNULL) as process:
        output = process.stdout.read(limit + 1)
        require(len(output) <= limit, "move command response exceeds its bound")
    try:
        return hook_output(output, limit)
    except JSONDecodeError:
        raise Refusal(f"move {phase} command returned invalid JSON") from None


def hook_output(output, limit=HOOK_LIMIT):
    require(len(output) <= limit, "move command response exceeds its bound")
    value = decode(output)
    require(isinstance(value, dict), "move command must return a JSON object")
    return value


@contextmanager
def garage_hook(action, environment, lock):
    with hook_process(action, environment, "garage_durability", lock, subprocess.PIPE) as process:
        yield process
        process.stdin.close()
        require(process.stdout.read(1) == b"", "Garage durability command returned extra output")


@contextmanager
def workspace_lock(scratch):
    with Directory(scratch) as directory:
        # Older runs used a separate lock file. Keep honoring it where present.
        if not directory.exists("move.lock"):
            fcntl.flock(directory.fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            yield directory.fd
            return
        flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        lock = os.open("move.lock", flags, dir_fd=directory.fd)
        try:
            info = os.fstat(lock)
            require(stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid() and not info.st_mode & 0o077,
                    "private move lock required")
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            yield lock
        finally:
            os.close(lock)


class Move:
    def __init__(self, profile, profile_sha, root, lock):
        self.root = root
        self.lock = lock
        self.profile = profile | {"scratch": str(root), "capture": str(root / "capture"),
                                  "fence": str(root / "source-fence.json"), "bundle": str(root / "bundle")}
        self.profile_sha = profile_sha
        self.phases = {}
        self.baseline = None
        self.material = None
        self.offline_since = None
        self.provision_started = False
        self.importer_build = None
        self.garage_bucket_id = None
        self.garage_storage = None
        self.garage_process = None

    def command_inputs(self, phase, args, extra):
        keys = ("capture", "fence", "fence_sha256", "bundle", "manifest_sha256")
        env = {"MOVE_VERIFY_" + name.upper(): self.profile[name] for name in keys if name in self.profile}
        env |= {"MOVE_VERIFY_PHASE": phase, "MOVE_VERIFY_WORK": str(self.root),
                "MOVE_VERIFY_PROFILE_SHA256": self.profile_sha, "MOVE_VERIFY_ATTEMPT": self.root.name,
                "MOVE_VERIFY_PRESERVED": self.profile["preserved"]["root"]}
        if "destination" in self.profile:
            env["MOVE_VERIFY_DESTINATION"] = self.profile["destination"]["incarnation"]
        action = self.profile["commands"].get(phase)
        require(isinstance(action, list) and action, f"missing or invalid {phase} move command")
        return [*action, *args], env | extra

    def command(self, phase, *, args=(), **extra):
        action, environment = self.command_inputs(phase, args, extra)
        return hook(action, environment, phase, self.lock)

    def phase(self, name, work):
        started = stamp()
        result = work()
        finished = stamp()
        self.phases[name] = {"start": started, "end": finished, "elapsed_ns": elapsed(started, finished),
                             "observed": result}
        return result

    def source_check(self):
        proof = self.command("source_offline")
        require(proof.get("stopped") is True and proof.get("checkpointed") is True
                and proof.get("launch_agent_disabled") is True
                and (self.profile["action"] == "cutover" or proof.get("newest_protected_backup_copy") is True),
                "quiescent source proof is missing")
        if self.offline_since is None and elapsed(proof.get("offline_since"), stamp()) is not None:
            self.offline_since = proof["offline_since"]
        baseline = preserved_tree(self.profile["preserved"])
        require(self.baseline is None or exact(self.baseline, baseline), "preserved Swift bytes changed")
        self.baseline = baseline

    def sealed_source(self):
        require(exact(capture_material(self.profile), self.material), "protected capture changed")
        self.source_check()

    def capture(self):
        result = self.command("capture")
        require(result.get("protected_capture_verified") is True, "protected capture command lacks proof")
        with Directory(self.root) as directory:
            _, fence_sha = directory.json("source-fence.json", 16384)
        self.profile["fence_sha256"] = fence_sha
        self.material = check_preserved_capture(self.profile)
        self.source_check()
        return self.material

    def export(self):
        self.command("export")
        with Directory(self.profile["bundle"]) as directory:
            manifest, exact_manifest = read_export_manifest(directory)
            metrics = admit_catalogs(directory, manifest)
            check_sealed_streams(directory, manifest)
        self.profile["manifest_sha256"] = exact_manifest
        check_managed_projection(self.profile, manifest)
        result = self.command("preflight_import")
        self.importer_build = check_import_preflight(result, exact_manifest)
        require("destination" not in self.profile or exact(self.importer_build, self.profile["destination"]["build"]),
                "import preflight used a different pinned build")
        verify(self.profile, source_only=True, preflight=True)
        return {"manifest_sha256": exact_manifest} | metrics

    def provision(self, resources):
        self.provision_started = True
        nonce = uuid4().hex
        provision = self.command("provision", MOVE_VERIFY_GARAGE_PROBE=nonce,
                                 MOVE_VERIFY_IMPORTER_BUILD=self.importer_build)
        require(provision.get("service_stopped") is True
                and provision.get("attempt") == self.root.name, "destination service is not stopped for this attempt")
        destination = provision["destination"]
        uuid_text(destination["server"])
        uuid_text(destination["incarnation"])
        require("destination" not in self.profile or exact(self.profile["destination"], destination),
                "provisioned destination differs from the pinned destination")
        require(exact(self.importer_build, destination.get("build")), "provisioned importer build differs")
        self.profile["destination"] = destination
        check_bucket_provision(provision, destination["bucket"], nonce)
        with postgres() as db:
            require_isolated(db, self.profile["service_role"])
            verify_empty_destination(db, destination)
            require(exact(acl_digest(db), self.profile["schema_acl_sha256"]), "provisioned database grants differ")
        self.garage_bucket_id = provision["created_bucket_id"]
        action, environment = self.command_inputs("garage_durability", (), {"MOVE_VERIFY_GARAGE_BUCKET_ID": self.garage_bucket_id})
        self.garage_process = resources.enter_context(garage_hook(action, environment, self.lock))
        self.garage_storage = self.garage_receipt("preflight")
        self.profile["garage_storage"] = self.garage_storage
        Garage(destination, 60).verify_provisioned(nonce, provision["mover_access_key_id"])
        self.check_garage("after_probe")
        return destination | {"garage_storage": self.garage_storage}

    def garage_receipt(self, phase):
        output = self.garage_process.stdout.readline(HOOK_LIMIT + 1)
        require(output.endswith(b"\n"), "Garage durability command did not return a complete receipt")
        proof = hook_output(output)
        return check_receipt(proof, self.root.name, self.garage_bucket_id, phase)

    def check_garage(self, phase):
        self.garage_process.stdin.write(phase.encode("ascii") + b"\n")
        self.garage_process.stdin.flush()
        require(exact(self.garage_receipt(phase), self.garage_storage), "Garage deployment changed after preflight")

    def import_fresh(self):
        invocation = str(uuid4())
        result = self.command("db_import", MOVE_VERIFY_INVOCATION=invocation)
        return step_metrics(result, invocation, self.profile["manifest_sha256"])

    def verification(self):
        with tracking():
            return self.readback()

    def readback(self):
        identity = receipt_identity(self.profile)
        observed = self.command("begin_verification", args=("--verifier-build", identity["verifier_build"]))
        self.check_garage("before_readback")
        report("target-registered")
        result = verify(self.profile, identity=registered_identity(identity, observed))
        self.check_garage("after_readback")
        require(exact(result["target"]["journal"]["projected"], self.phases["import"]["observed"]["digest"]),
                "verification is bound to another import")
        self.source_check()
        require(exact(result["source"], self.material), "verification checked a different protected capture")
        write_json(self.root / "verification.json", result)
        write_json(self.root / "signed-verification.json", result["promotion_proof"])
        return result

    def approval(self, result):
        proof = result["promotion_proof"]
        require("signature" in proof, "cutover requires an independent signature")
        approval = confirm_owner(self.profile, proof)
        verify_approval(result, approval)
        write_json(self.root / "owner-approval.json", approval)
        return approval

    def promote(self, result, approval, resources):
        before = require_current_graph(self.profile, result["target"]["database_graph_sha256"])
        self.check_garage("before_promotion")
        resources.close()
        enter_promotion()
        self.command("promote")
        delta = verify_promotion(self.profile, result, approval, before)
        self.sealed_source()
        return delta

    def run(self, incomplete):
        with ExitStack() as resources:
            return self.run_locked(resources, incomplete)

    def run_locked(self, resources, incomplete):
        self.phase("capture", self.capture)
        self.phase("export", self.export)
        for attempt in incomplete:
            attempt.discard()
        self.phase("provision", lambda: self.provision(resources))
        self.phase("import", self.import_fresh)
        if self.profile["action"] == "cutover":
            write_json(self.root / "retained-import.json", {
                "attempt": self.root.name, "profile_sha256": self.profile_sha,
                "projected_sha256": self.phases["import"]["observed"]["digest"],
            })
        result = self.phase("verification", self.verification)
        # Keep the full graph in its private receipt. Record its identity with the clocks.
        graph = result["target"]
        self.phases["verification"]["observed"] = {
            "identity": result["identity"], "target_graph_sha256": result["target_graph_sha256"],
            "objects": graph["objects"], "payloads": graph["payloads"]}
        if self.profile["action"] == "cutover":
            await_promotion(self.profile, self.root, result, profile_sha256=self.profile_sha)
            approved = self.phase("approval", lambda: self.approval(result))
            self.phases["approval"]["observed"] = {"verified_graph_sha256": result["target_graph_sha256"]}
            self.phase("promotion", lambda: self.promote(result, approved, resources))
        else:
            self.check_garage("before_promotion")
        return {"format": "checklist-move-run-v1", "action": self.profile["action"],
                "attempt": self.root.name, "destination": self.profile["destination"],
                "profile_sha256": self.profile_sha, "phases": self.phases, "rss_bytes": rss(),
                "offline_since": self.offline_since,
                "target_graph_sha256": result["target_graph_sha256"]}

    def discard(self, *, destination=True):
        revoke_markers(self.root, "cutover.fsync.json", "retained-import.json")
        if destination:
            self.discard_destination()
        shutil.rmtree(self.root)
        with Directory(self.root.parent) as workspace:
            sync_local(workspace.fd)

    def discard_destination(self):
        proof = self.command("discard")
        require(proof.get("attempt") == self.root.name and proof.get("discarded") is True,
                "isolated destination cleanup is unconfirmed")


def check_import_preflight(result, manifest_sha):
    require(exact(result.get("manifest_sha256"), manifest_sha), "import preflight manifest differs")
    report = result.get("refusals")
    require(isinstance(report, dict) and type(report.get("total")) is int and report["total"] >= 0
            and isinstance(report.get("entries"), list) and len(report["entries"]) == min(report["total"], LIMITS["source_refusal_entries"]),
            "invalid private import preflight report")
    if report["total"]:
        raise Refusal("source rows cannot be imported: " + canonical(report).decode())
    build = result.get("importer_build")
    require(isinstance(build, str) and len(build) == 64 and all(ch in "0123456789abcdef" for ch in build),
            "invalid import preflight build digest")
    return build


def check_bucket_provision(provision, bucket, nonce):
    info = provision["garage_bucket"]
    created = provision.get("created_bucket_id")
    require(type(created) is str and len(created) == 64 and set(created) <= set("0123456789abcdef")
            and info["id"] == created and bucket in info["globalAliases"],
            "Garage bucket was not created for this attempt")
    require(not info.get("lifecycleRules"), "Garage bucket has automatic lifecycle actions")
    writers = []
    for key in info["keys"]:
        write, owner = (key["permissions"][name] for name in ("write", "owner"))
        require(type(write) is bool and type(owner) is bool, "Garage bucket permissions are unproved")
        if write or owner:
            writers.append([key["accessKeyId"], write])
    require(exact(writers, [[provision["mover_access_key_id"], True]]), "Garage bucket has another writer or owner")
    inspected = provision["garage_probe"]
    versions = inspected["versions"]
    require(exact((inspected["bucketId"], inspected["key"]), (created, probe_key(nonce)))
            and len(versions) == 1 and exact(versions[0]["size"], len(nonce))
            and all(versions[0][field] is False for field in ("uploading", "aborted", "deleteMarker")),
            "Garage admin and data plane probe identity differs")


def prior_attempts(profile, workspace, digest):
    incomplete = []
    for root in sorted(workspace.glob("attempt-*")):
        uuid_text(root.name.removeprefix("attempt-"))
        with Directory(root) as directory:
            sync_local(directory.fd)
            if directory.exists("cutover.fsync.json") and directory.exists("cutover.json"):
                result, marker_sha = directory.json("cutover.json")
                synced, _ = directory.json("cutover.fsync.json", 1024)
                identity = tuple(result.get(key) for key in ("format", "action", "attempt", "profile_sha256"))
                if (exact(identity, ("checklist-move-run-v1", "cutover", root.name, digest))
                        and exact(synced, {"marker_sha256": marker_sha})):
                    require(profile["action"] == "cutover", "workspace holds a completed cutover")
                    receipt, _ = directory.json("verification.json")
                    require(exact(receipt["target_graph_sha256"], result["target_graph_sha256"]),
                            "completed cutover verification differs")
                    verify_completed_objects(result["destination"], receipt)
                    return result, incomplete
            require(not directory.exists("retained-import.json"),
                    "an admitted import is retained for explicit verification recovery")
        incomplete.append(root)
    return None, incomplete


def check_workspace(profile_sha, workspace):
    with Directory(workspace) as root:
        if root.exists("move-profile.json"):
            prior, _ = root.json("move-profile.json")
            require(exact(prior, {"profile": profile_sha}), "workspace needs its original move profile")
            return True
        require(not any(workspace.glob("attempt-*")), "move workspace has unidentified attempts")
        return False


def publish_cutover(root, result):
    write_json(root / "cutover.json", result)
    write_json(root / "cutover.fsync.json", {"marker_sha256": sha(canonical(result) + b"\n")})


def revoke_markers(root, *names):
    with Directory(root) as directory:
        for name in names:
            if directory.exists(name):
                os.unlink(name, dir_fd=directory.fd)
        sync_local(directory.fd)


def preflight_source(config):
    name = config.get("database", "checklist.sqlite")
    with Directory(config["root"]) as root:
        check_sidecars(root, name)
        with root.regular(name) as stream, read_legacy_file(stream, captured=False) as db:
            scan_source(db).finish()
        check_sidecars(root, name)


def operate(profile, profile_sha, action):
    start = stamp()
    workspace = Path(profile["scratch"])
    preserved = Path(profile["preserved"]["root"])
    require_workspace_root(workspace)
    require_disjoint_trees(workspace, preserved)
    if action == "cutover":
        require(Path(profile["preserved"].get("source_root", preserved)) == preserved,
                "cutover must use the original preserved root")
    profile = profile | {"action": action}
    with workspace_lock(workspace) as lock:
        pinned = check_workspace(profile_sha, workspace)
        completed, incomplete = prior_attempts(profile, workspace, profile_sha)
        if completed is not None:
            return completed | {"elapsed_ns": None, "stop_to_durable_ns": None, "already_completed": True}
        root = workspace / ("attempt-" + str(uuid4()))
        attempt = Move(profile, profile_sha, root, lock)
        attempt.source_check()
        preflight_source(profile["preserved"])
        if not pinned:
            write_json(workspace / "move-profile.json", {"profile": profile_sha})
        root.mkdir(mode=0o700)
        with Directory(workspace) as parent:
            sync_local(parent.fd)
        stale = [Move(profile, profile_sha, path, lock) for path in incomplete]
        kept = False
        try:
            result = attempt.run(stale)
            result["elapsed_before_publication_ns"] = elapsed(start, stamp())
            if action == "cutover":
                prior = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGINT, signal.SIGTERM})
                try:
                    publish_cutover(root, result)
                    kept = True
                    revoke_markers(root, "retained-import.json")
                finally:
                    signal.pthread_sigmask(signal.SIG_SETMASK, prior)
        except PreserveVerification:
            kept = True
            raise
        finally:
            # The hook is idempotent for the exact attempt, even if local deletion was interrupted.
            if not kept:
                attempt.discard(destination=attempt.provision_started)
        if action == "rehearse":
            write_json(workspace / "rehearsal.json", result)
        end = stamp()
        return result | {"elapsed_ns": elapsed(start, end),
                         "stop_to_durable_ns": elapsed(result["offline_since"], end) if action == "cutover" else None}
