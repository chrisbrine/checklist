"""Supervisor for the disposable 6A gate. Only loopback services and fixture data."""

from contextlib import ExitStack, contextmanager
import copy
import ctypes
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import threading
import time
from uuid import uuid4

from pinned_sources import Protocol, claude_observation, codex_observation, package


@contextmanager
def process(args, workspace, env, stderr=subprocess.DEVNULL, **streams):
    child = subprocess.Popen(args, cwd=workspace, env=env, stderr=stderr, **streams)
    try:
        yield child
    finally:
        if child.poll() is None:
            child.terminate()
        try:
            child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=3)


def workload(cgroup, uid, program, args):
    (cgroup / "cgroup.procs").write_text(str(os.getpid()))
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(38, 1, 0, 0, 0) != 0:  # PR_SET_NO_NEW_PRIVS
        raise OSError(ctypes.get_errno(), "enable no-new-privileges")
    os.setgroups([])
    os.setgid(uid)
    os.setuid(uid)
    os.execve(program, [program, *args], os.environ)


def command(cgroup, uid, program, *args):
    return [sys.executable, "-B", __file__, "workload", cgroup, str(uid), program, *args]


@contextmanager
def broker(shim, root, channel, bootstrap, stderr=subprocess.DEVNULL):
    parent, child = socket.socketpair()
    with parent, child, process(
        [shim, "provider-host"], root, {}, stdin=child,
        stdout=subprocess.DEVNULL, stderr=stderr, pass_fds=(channel.fileno(),),
    ) as host:
        parent.sendall(json.dumps(dict(bootstrap, channel_fd=channel.fileno())).encode() + b"\n")
        yield host


def expect_refused(shim, root, channel, bootstrap, reason):
    with broker(shim, root, channel, bootstrap, stderr=subprocess.PIPE) as refused:
        assert refused.wait(timeout=5) != 0, "broker admitted an invalid provider binding"
        lines = refused.stderr.read().splitlines()
        public_reasons = (
            b"Checklist provider binding could not be verified.",
            b"Checklist provider installation could not be verified.",
            b"Checklist provider allocation requires exactly one observed conversation.",
        )
        observed = [line.decode("ascii") for line in public_reasons if line in lines]
        assert reason in lines, f"expected {reason.decode('ascii')}; observed {observed}"


def claim_arguments(config):
    return {"project_id": config["project_id"], "task_id": config["task_id"], "expected_revision": 1}


def submit_arguments(config, claim):
    return {
        "project_id": config["project_id"], "attempt_id": claim["id"], "claim_token": claim["claim_token"],
        "acceptance_revision": 1, "evidence_manifest": {
            "kind": "decision", "decision": {"text": "Provider fixture decision"},
        },
    }


def tool_results(request):
    history = {}
    for message in request.get("messages", []):
        if isinstance(message.get("content"), list):
            for item in message["content"]:
                if item.get("type") == "tool_result":
                    history[item["tool_use_id"]] = item
    return history


def tool_result(result):
    content = result["content"]
    return json.loads(content if isinstance(content, str) else content[0]["text"])


def fixture_reply(config, names, history):
    prefix = "mcp__checklist__"
    if prefix + "work_claim" in names and "toolu_6a_claim" not in history:
        return "claim", prefix + "work_claim", claim_arguments(config)
    if "toolu_6a_submit" not in history and "toolu_6a_claim" in history:
        result = history["toolu_6a_claim"]
        if result.get("is_error") or prefix + "work_submit" not in names:
            raise RuntimeError("Claude MCP claim failed")
        receipt = tool_result(result)
        return "submit", prefix + "work_submit", submit_arguments(config, receipt.get("data", receipt))
    return None


@contextmanager
def local_messages(config):
    exchanges = {}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            size = int(self.headers["Content-Length"])
            if not 0 < size < 2 * 1024 * 1024 or not self.path.startswith("/v1/messages"):
                self.send_error(400)
                return
            request = json.loads(self.rfile.read(size))
            history = tool_results(request)
            names = {tool["name"] for tool in request.get("tools", [])}
            action = fixture_reply(config, names, history)
            if action is not None:
                exchanges[action[0]] = "requested"
            elif "toolu_6a_submit" in history:
                result = history["toolu_6a_submit"]
                exchanges["submit"] = (tool_result(result).get("error", {}).get("code", "refused")
                                       if result.get("is_error") else "returned")
            usage = {"input_tokens": 1, "output_tokens": 1}
            message = {"id": "msg_6a", "type": "message", "role": "assistant",
                       "model": request["model"], "content": [], "stop_reason": None,
                       "stop_sequence": None, "usage": usage}
            if action is None:
                block = {"type": "text", "text": ""}
                delta = {"type": "text_delta", "text": "Fixture turn complete"}
            else:
                label, name, args = action
                block = {"type": "tool_use", "id": "toolu_6a_" + label, "name": name, "input": {}}
                delta = {"type": "input_json_delta", "partial_json": json.dumps(args)}
            events = [
                {"type": "message_start", "message": message},
                {"type": "content_block_start", "index": 0, "content_block": block},
                {"type": "content_block_delta", "index": 0, "delta": delta},
                {"type": "content_block_stop", "index": 0},
                {"type": "message_delta", "usage": usage, "delta": {
                    "stop_reason": "tool_use" if action else "end_turn", "stop_sequence": None,
                }},
                {"type": "message_stop"},
            ]
            body = "".join(f"event: {value['type']}\ndata: {json.dumps(value)}\n\n" for value in events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield (f"http://127.0.0.1:{server.server_port}", exchanges)
        finally:
            server.shutdown()
            thread.join(timeout=2)


def claude_control(wire, name, **fields):
    request_id = str(uuid4())
    wire.send({"type": "control_request", "request_id": request_id, "request": {"subtype": name, **fields}})
    return request_id


def claude_success(wire, request_id):
    frame = wire.wait(lambda f: f.get("response", {}).get("request_id") == request_id)
    assert frame["response"]["subtype"] == "success", "Claude refused supervisor control"
    return frame["response"].get("response", {})


def claude_worker_catalog(wire):
    for _ in range(6):
        reply = claude_success(wire, claude_control(wire, "mcp_status"))
        for server in reply.get("mcpServers", []):
            if server["name"] != "checklist" or server["status"] != "connected":
                continue
            names = {tool["name"].removeprefix("mcp__checklist__") for tool in server.get("tools", [])}
            if {"work_claim", "work_submit"} <= names:
                return
        time.sleep(0.25)
    raise RuntimeError("Claude did not report the attested worker MCP catalog")


def claude_turn(wire):
    wire.send({"type": "user", "message": {"role": "user", "content": "Run synthetic qualification"}})


def claude_start(wire, session):
    claude_success(wire, claude_control(wire, "initialize"))
    claude_turn(wire)
    capture = claude_observation(wire, session)
    frame = wire.wait(lambda frame: frame.get("type") == "result")
    assert not frame.get("is_error"), "Claude synthetic initialization turn failed"
    return capture


def codex_call(wire, request_id, conversation, name, args):
    response = codex_tool_reply(wire, request_id, conversation, name, args)
    result = response.get("result")
    if result is None or result.get("isError"):
        code = (result or {}).get("structuredContent", {}).get("error", {}).get("code", "unavailable")
        raise RuntimeError(f"Codex native {name}: {code}")
    receipt = result["structuredContent"]
    return receipt.get("data", receipt)


def codex_tool_reply(wire, request_id, conversation, name, args):
    wire.send({"id": request_id, "method": "mcpServer/tool/call", "params": {
        "threadId": conversation, "server": "checklist", "tool": name, "arguments": args,
    }})
    return wire.wait(lambda frame: frame.get("id") == request_id)


def capture_source(wire, session, config, claim):
    args = {
        "project_id": config["project_id"], "task_id": config["task_id"],
        "attempt_id": claim["id"], "ticket_revision": claim["task"]["revision"],
        "attempt_revision": claim["revision"], "additional_paths": ["AGENTS.md"],
    }
    receipt = codex_call(wire, 20, session, "work_source_capture", args)
    absolute = str(Path(config["root"]) / "workspace" / "AGENTS.md")
    for request_id, path in enumerate((absolute, "../workspace/AGENTS.md"), 21):
        refused = codex_tool_reply(wire, request_id, session, "work_source_capture",
                                   dict(args, additional_paths=[path]))
        assert refused["result"]["isError"] is True, "broker accepted an unscoped selection"
        assert refused["result"]["structuredContent"]["error"]["code"] == "SOURCE_PATH_OUTSIDE_SCOPE"
    submission = submit_arguments(config, claim)
    submission["evidence_manifest"] = {"kind": "source", "source_capture": {
        "capture_id": receipt["capture_id"], "sha256": receipt["sha256"],
    }}
    return receipt, codex_call(wire, 23, session, "work_submit", submission)


def codex_diagnostics(wire, request_id, conversation, config):
    status = codex_call(wire, request_id, conversation, "service_info", {})
    assert status["connected"] is False
    refused = codex_tool_reply(wire, request_id + 1, conversation, "work_claim", claim_arguments(config))
    assert refused["result"]["isError"] is True
    assert refused["result"]["structuredContent"]["error"]["code"] == "BROKER_REQUIRED"


def forged_registry_id(provider, profile, workspace, uid):
    conversation = str(uuid4())
    if provider == "codex":
        history = profile / "sessions" / "2026" / "12" / "02"
        history.mkdir(parents=True, exist_ok=True)
        path = history / f"rollout-2026-12-02T00-00-00-{conversation}.jsonl"
        entry = {"type": "session_meta", "payload": {"id": conversation, "cwd": str(workspace)}}
    else:
        history = profile / "projects" / str(workspace).replace("/", "-")
        history.mkdir(parents=True, exist_ok=True)
        path = history / f"{conversation}.jsonl"
        entry = {"type": "user", "sessionId": conversation, "cwd": str(workspace)}
    path.write_text(json.dumps(entry) + "\n")
    os.chown(path, uid, uid)
    return conversation


def run(config):
    assert os.geteuid() == 0 and Path("/.dockerenv").is_file(), "requires a disposable root container"
    assert Path("/proc/self/cgroup").read_text() == "0::/\n", "requires a private cgroup namespace"
    root = Path(config["root"]).resolve()
    assert root.parent == Path("/gate-run")
    scratch = root.parent.stat()
    assert scratch.st_uid == 0 and not scratch.st_mode & 0o022, "provider scratch must be root-owned and protected"
    root.chmod(0o755)
    workspace = root / "workspace"
    profile = root / "profile"
    profile.mkdir()
    # Preserve the exact provider binary as a protected root file.
    provider = config["provider"]
    binary, version = package(root, provider)
    with binary.open("rb") as image:
        executable_sha256 = hashlib.file_digest(image, "sha256").hexdigest()
    (root / "installation.json").write_text(json.dumps({
        "native_installation": config["binding"]["native_installation"],
        "provider": provider, "profile": str(profile), "executable_sha256": executable_sha256,
    }))
    shim = root / "checklist"
    shutil.copyfile(config["shim"], shim)
    shim.chmod(0o755)
    uid = 61000 if provider == "claude" else 61010
    os.chown(profile, uid, uid)
    os.chown(workspace, uid, uid)
    cgroup = Path("/sys/fs/cgroup") / root.name
    cgroup.mkdir()
    sibling_scope = cgroup.with_name(root.name + "-sibling")
    sibling_scope.mkdir()
    socket_path = root / "mcp.sock"
    env = {"HOME": str(profile), "PATH": "/usr/bin:/bin"}
    pre = {key: config[key] for key in ("origin", "ca_pem", "attestor_pkcs8", "installation",
                                          "machine_credentials", "binding")}
    session = pre["binding"]["conversation"]
    source_result = {}
    with ExitStack() as stack:
        stack.callback((cgroup / "cgroup.kill").write_text, "1")
        stack.callback((sibling_scope / "cgroup.kill").write_text, "1")
        listener = stack.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_STREAM))
        listener.bind(str(socket_path))
        # Deliberately allow the separately isolated test sibling to connect.
        socket_path.chmod(0o666)
        listener.listen(2)
        listener.settimeout(15)
        shim_args = ["provider-channel", str(socket_path), config["origin"]]
        if provider == "claude":
            upstream, exchanges = stack.enter_context(local_messages(config))
            env.update({"CLAUDE_CONFIG_DIR": str(profile), "ANTHROPIC_BASE_URL": upstream,
                        "ANTHROPIC_API_KEY": "synthetic-fixture", "DISABLE_NONESSENTIAL_TRAFFIC": "1",
                        "ENABLE_TOOL_SEARCH": "false"})
            args = ["-p", "--verbose", "--input-format", "stream-json", "--output-format", "stream-json",
                    "--session-id", session, "--setting-sources", "", "--strict-mcp-config",
                    "--no-session-persistence", "--allowedTools",
                    "mcp__checklist__work_claim,mcp__checklist__work_submit"]
        else:
            env["CODEX_HOME"] = str(profile)
            args = ["app-server", "--listen", "stdio://"]
            if "source_instructions" in config:
                subprocess.run(command(cgroup, uid, "/usr/bin/git", "init", "-q"),
                               cwd=workspace, env={"PATH": "/usr/bin:/bin"}, check=True, timeout=5)
                (workspace / ".gitignore").write_text("AGENTS.md\n")
                (workspace / "AGENTS.md").write_text(config["source_instructions"])
        child = stack.enter_context(process(command(cgroup, uid, binary, *args), workspace, env,
                                            stdin=subprocess.PIPE, stdout=subprocess.PIPE))
        wire = Protocol(child)
        capture = (claude_start(wire, session) if provider == "claude"
                   else codex_observation(wire, workspace, profile, version))
        print(f"{provider}: captured the pinned provider launch", file=sys.stderr, flush=True)
        if provider == "codex":
            session = capture["thread_id"]
            pre["binding"]["conversation"] = session
        pre.update({"capture": capture, "workload_uid": uid, "provider_pid": child.pid,
                    "executable_sha256": executable_sha256, "allocated_conversations": [session]})
        if config["shared"]:
            assert provider == "codex"
            wire.send({"id": 10, "method": "thread/start", "params": {
                "cwd": str(workspace), "ephemeral": False,
            }})
            second = wire.wait(lambda frame: frame.get("id") == 10)["result"]["thread"]
            assert second["id"] != session and second["cwd"] == str(workspace)
            # Both start replies came over this child's stdio. Its two roots
            # share the PID, UID, profile, workspace and cgroup.
            pre["allocated_conversations"].append(second["id"])
        with process(command(sibling_scope, uid + 1, shim, *shim_args), workspace, {},
                     stdin=subprocess.PIPE, stdout=subprocess.PIPE) as peer:
            decoy_channel, _ = listener.accept()
            with decoy_channel, broker(shim, root, decoy_channel, pre) as refused:
                assert refused.wait(timeout=5) != 0, "bound unrelated sibling"
            decoy = Protocol(peer)
            decoy.send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                        "params": {"protocolVersion": "2025-11-25"}})
            assert "verified conversation" in decoy.wait(lambda frame: frame.get("id") == 1)["result"]["instructions"]
        print(f"{provider}: refused the sibling channel", file=sys.stderr, flush=True)

        if provider == "claude":
            reply_id = claude_control(wire, "mcp_set_servers",
                                      servers={"checklist": {"type": "stdio", "command": str(shim), "args": shim_args}})
        else:
            settings = ("[mcp_servers.checklist]\ncommand = " + json.dumps(str(shim))
                        + "\nargs = " + json.dumps(shim_args) + "\n")
            config_file = profile / "config.toml"
            config_file.write_text(settings)
            config_file.chmod(0o644)
            wire.send({"id": 3, "method": "config/mcpServer/reload", "params": {}})
        channel, _ = listener.accept()
        stack.enter_context(channel)
        if config["shared"]:
            expect_refused(shim, root, channel, pre,
                           b"Checklist provider allocation requires exactly one observed conversation.")
            listener.close()
            channel.close()
            assert "result" in wire.wait(lambda frame: frame.get("id") == 3)
            for index, conversation in enumerate(pre["allocated_conversations"]):
                codex_diagnostics(wire, 11 + 2 * index, conversation, config)
            print(json.dumps({"shared_diagnostic_only": True}))
            return
        tampered = copy.deepcopy(pre)
        tampered["binding"]["conversation"] = forged_registry_id(provider, profile, workspace, uid)
        with broker(shim, root, channel, tampered) as refused:
            assert refused.wait(timeout=5) != 0, "signed a substituted registry identity"
        print(f"{provider}: refused the substituted registry identity", file=sys.stderr, flush=True)

        tampered = copy.deepcopy(pre)
        tampered["binding"]["native_installation"] = "alternate-fixture-label"
        expect_refused(shim, root, channel, tampered,
                       b"Checklist provider installation could not be verified.")
        print(f"{provider}: refused the alternate installation label", file=sys.stderr, flush=True)

        stack.enter_context(broker(shim, root, channel, pre))
        if provider == "claude":
            claude_success(wire, reply_id)
            claude_worker_catalog(wire)
            claude_turn(wire)
            assert not wire.wait(lambda f: f.get("type") == "result").get("is_error")
            assert "claim" in exchanges, "Claude did not see the attested worker tool catalog"
            assert exchanges.get("submit") == "returned", f"Claude native work_submit: {exchanges.get('submit', 'unavailable')}"
        else:
            assert "result" in wire.wait(lambda f: f.get("id") == 3)
            claim = codex_call(wire, 4, session, "work_claim", claim_arguments(config))
            if "source_instructions" in config:
                receipt, submitted = capture_source(wire, session, config, claim)
                source_result = {"receipt": receipt, "manifest_id": submitted["manifest_id"]}
            else:
                submitted = codex_call(wire, 5, session, "work_submit", submit_arguments(config, claim))
            assert "manifest_id" in submitted
    print(json.dumps({"conversation": session, "registry_refused": True, "sibling_refused": True,
                      "alternate_installation_refused": True, **source_result}))


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "workload":
        workload(Path(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5:])
    else:
        run(json.load(sys.stdin))
