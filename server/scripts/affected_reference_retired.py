"""Retired Cutover-10B crates, gates, and reference paths for test_affected_reference.py (CL-1022)."""

RETIRED_CRATES = frozenset({"checklist-cli-move", "checklist-move-json"})
RETIRED_GATES = frozenset({"move_export", "move_import", "move_verify", "harness"})
RETIRED_PREFIXES = (
    "crates/checklist-cli-move/",
    "crates/checklist-move-json/",
    "crates/checklist-difftest/src/invocation.rs",
    "crates/checklist-difftest/src/main.rs",
    "crates/checklist-difftest/tests/assembly/",
    "crates/checklist-difftest/tests/catalog/comparison.rs",
    "crates/checklist-difftest/tests/harness",
    "crates/checklist-difftest/tests/identity/fixtures.rs",
    "crates/checklist-difftest/tests/media_intake/Cargo.toml.in",
    "crates/checklist-difftest/tests/media_intake/object_gate.rs",
    "crates/checklist-difftest/tests/move_export",
    "crates/checklist-difftest/tests/move_import",
    "crates/checklist-difftest/tests/move_verify",
    "crates/checklist-difftest/tests/parity/projects/fixture",
    "crates/checklist-difftest/tests/scenario_support/swift_reference.rs",
    "crates/checklist-difftest/tests/scenario_support/move_",
    "crates/checklist-difftest/tests/projects/reference.rs",
    "crates/checklist-difftest/tests/triages/reference.rs",
    "crates/checklist-difftest/tests/media_authoring/reference.rs",
    "crates/checklist-difftest/tests/scenarios/s5.rs",
    "crates/checklist-difftest/fixtures/7A",
    "crates/checklist-difftest/src/move_verify/",
    "crates/checklist-object-recovery/src/backups/move_requests.rs",
    "crates/checklist-object-operations/src/backups/root/disk.rs",
    "crates/checklist-objects/",
    "crates/checklist-quality/src/legacy_swift.rs",
)
CLI_BIN = ("build", "package", "checklist-cli", "bin", "checklist")
DECOUPLED = {
    "checklist-transfer-edge", "checklist-object-operations", "checklist-object-recovery",
    "checklist-council",
    "checklist-api-identity", "checklist-api-objects", "checklist-api-backup",
    "checklist-api-catalog", "checklist-api-commands", "checklist-api-reads",
    "checklist-api-mcp", "checklist-api-integrations",
}
DECOUPLED_GATES = {
    "checklist-transfer-edge", "checklist-council",
    "checklist-api-identity", "checklist-api-objects", "checklist-api-backup",
    "checklist-api-catalog", "checklist-api-commands", "checklist-api-reads",
    "checklist-api-mcp", "checklist-api-integrations",
}
MERGED_SUCCESSORS = {
    "checklist-objects": ("checklist-transfer-edge",),
    "checklist-api-commands-work": ("checklist-api-commands",),
    "checklist-api-reads-workflow": ("checklist-api-reads",),
    "checklist-store-queues": ("checklist-store-core",),
    "checklist-store-cursors": ("checklist-store-core",),
}


def is_retired_path(path):
    return path.startswith(RETIRED_PREFIXES)


def is_retired_gate_item(item, difftest):
    if item[0] == "service":
        return item[1] in RETIRED_GATES
    return len(item) >= 5 and item[1:4] == ("package", difftest, "test") and item[4] in RETIRED_GATES


def is_retired_item(item, difftest):
    if is_retired_gate_item(item, difftest):
        return True
    return len(item) >= 4 and item[1] == "package" and item[2] in RETIRED_CRATES


def needs_cli_binary(selections, difftest):
    client_test = ("test", "package", difftest, "test", "client_protocol")
    return any(item[:2] == ("test", "workspace") or item[:5] == client_test for item in selections)


def active_selections(selections, difftest):
    drop_cli = any(is_retired_gate_item(item, difftest) for item in selections) and not needs_cli_binary(
        selections, difftest
    )
    return [
        item for item in selections
        if not is_retired_item(item, difftest) and not (drop_cli and item == CLI_BIN)
    ]
