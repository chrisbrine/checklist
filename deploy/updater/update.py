"""One channel poll, guarded activation and crash recovery. Run from a trusted tree."""
import argparse
import json
import os
import platform
import sys
import uuid
from contextlib import ExitStack
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from channel_client import Unchanged, manifest, pull, require
from host import Host
from stage_release import digest, selection, snapshot, unpack
from storage import Busy, Layout, lease, read_state, save


def cleanup(layout, state):
    for item in state.get("retire", []):
        path = Path(item)
        require(path != layout.previous(), "cannot retire active release")
        layout.retire(path)
    if "retire" in state:
        del state["retire"]
        save(layout.state, state)


def finish(layout, state, success):
    tx = state.pop("pending")
    retire = [tx["work"]]
    if success:
        state["floors"][tx["stream"]] = tx["floor"]
        state["active"] = tx["stream"]
        state["active_digest"] = tx["digest"]
        retire.append(tx["previous"] if not layout.flat else tx["candidate"])
    else:
        retire.append(tx["candidate"])
    state["retire"] = retire
    save(layout.state, state)


def decide(layout, state, success):
    # Both a new release and a restored release may receive writes as soon
    # as resume starts. Recovery past this durable decision is forward-only.
    state["pending"]["success"] = success
    phase(layout, state, "resume_pending")


def resume(layout, host, state):
    tx = state["pending"]
    host.gate("resume", tx)
    finish(layout, state, tx["success"])


def recover(layout, host, state):
    tx = state["pending"]
    previous = Path(tx["previous"])
    if tx["phase"] == "switch":
        host.control("stop", tx)
        layout.restore(previous, Path(tx["work"]))
    if tx["phase"] in ("qualify", "switch"):
        host.gate("rollback", tx)
    if tx["phase"] == "switch":
        host.control("start", tx)
        host.health(previous, tx, rollback=True)
    decide(layout, state, False)
    resume(layout, host, state)


def phase(layout, state, name):
    state["pending"]["phase"] = name
    save(layout.state, state)


def activate(layout, host, state, tx):
    candidate = Path(tx["candidate"])
    inventory = snapshot(candidate, layout.target)
    host.prepare(tx)
    state["pending"] = tx
    phase(layout, state, "fence")
    try:
        host.gate("fence", tx)
        host.idle()
        phase(layout, state, "qualify")
        host.qualify(tx)
        require(snapshot(candidate, layout.target) == inventory, "staged contents changed")
        require(digest(Path(tx["manifest"])).hex() == tx["digest"], "changed manifest")
        manifest.validate(json.loads(Path(tx["manifest"]).read_bytes()), tx["stream"],
                          state["floors"][tx["stream"]]["sequence"])
        phase(layout, state, "switch")
        host.control("stop", tx)
        layout.swap(Path(tx["previous"]), candidate, Path(tx["work"]))
        host.control("start", tx)
        active = layout.previous()
        require(snapshot(active, layout.target) == inventory, "installed contents changed")
        host.health(active, tx)
        decide(layout, state, True)
    except BaseException:
        persisted = read_state(layout.root, layout.target)
        if persisted["pending"]["phase"] != "resume_pending":
            recover(layout, host, persisted)
        raise
    resume(layout, host, state)


def install(config, layout, host, state, feeds):
    stream = config["stream"]
    token = uuid.uuid4().hex
    work = layout.root / (".work-" + token)
    candidate = layout.root / ("release-" + token)
    work.mkdir(mode=0o700)
    try:
        floor = dict(state["floors"][stream])
        if state.get("active") == stream:
            floor["active_digest"] = state.get("active_digest")
        doc, folder = pull(stream, Path(config["pins"]), floor,
                           selection(layout.target), work, feeds)
        unpack(folder, layout.target).rename(candidate)
        candidate.chmod(0o755)
        payload = folder / manifest.channel(stream)
        tx = dict(digest=digest(payload).hex(), previous=str(layout.previous()), work=str(work), candidate=str(candidate),
                  manifest=str(payload), stream=stream,
                  floor=dict(sequence=doc["sequence"], version=doc["version"]))
        with lease(layout.root / ".sessions.lock"):
            activate(layout, host, state, tx)
        return dict(status="updated", provider=folder.name, stream=stream, **tx["floor"])
    finally:
        persisted = read_state(layout.root, layout.target)
        if "pending" not in persisted:
            cleanup(layout, persisted)
            if candidate != layout.previous():
                layout.retire(candidate)
            layout.retire(work)


PENNYFORD_LOCK = Path("/run/checklist-relay.lock")


def poll(config, feeds=None):
    manifest.channel(config["stream"])
    layout = Layout(config)
    host = Host(config)
    try:
        with ExitStack() as stack:
            stack.enter_context(lease(layout.root / ".update.lock"))
            if host.pennyford:
                stack.enter_context(lease(PENNYFORD_LOCK))
            state = read_state(layout.root, layout.target)
            if "pending" in state:
                with lease(layout.root / ".sessions.lock"):
                    if state["pending"]["phase"] == "resume_pending":
                        tx = state["pending"]
                        resume(layout, host, state)
                        cleanup(layout, state)
                        return dict(status="updated" if tx["success"] else "restored", stream=tx["stream"])
                    host.gate("fence", state["pending"])
                    host.idle()
                    recover(layout, host, state)
            cleanup(layout, state)
            return install(config, layout, host, state, feeds)
    except Unchanged:
        return dict(status="unchanged", stream=config["stream"])
    except Busy as error:
        return dict(status="deferred", reason=str(error))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=Path)
    args = parser.parse_args()
    config = json.loads(args.config.read_bytes())
    target = config["target"]
    platforms = {"linux": (manifest.STATIC, manifest.LINUX), "win32": (manifest.WINDOWS,),
                 "darwin": (manifest.DARWIN,)}
    require(target in platforms[sys.platform], "wrong operating system")
    require(target == manifest.DARWIN or platform.machine().lower() in ("amd64", "x86_64"),
            "wrong architecture")
    require(not config.get("pennyford") or target == manifest.STATIC, "wrong broker target")
    if os.name != "nt":
        os.umask(0o022)
    print(json.dumps(poll(config)))


if __name__ == "__main__":
    try:
        main()
    except Exception as failure:
        print(json.dumps(dict(status="failed", reason=type(failure).__name__)), file=sys.stderr)
        sys.exit(1)
