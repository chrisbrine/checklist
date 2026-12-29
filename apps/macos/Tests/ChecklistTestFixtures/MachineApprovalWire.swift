import Foundation
@testable import ChecklistTransport

package enum MachineApprovalWire {
    package static func form(installation: OwnerInstallation? = nil, capabilities: [String] = ["full"]) -> [String: Any] {
        ["origin": installation?.origin.description ?? "https://checklist.example.test:8443",
         "installation": ["server_id": installation?.serverID ?? "00000000-0000-4000-8000-000000000001",
                          "incarnation": installation?.incarnation ?? "00000000-0000-4000-8000-000000000002"],
         "body": ["purpose": "machine_enroll",
                  "target": ["issuer_id": "fleet-codex-fixture", "purpose": "machine_attestation",
                             "fingerprint": String(repeating: "a", count: 64)],
                  "machine": ["providers": ["codex"], "workspaces": [["id": "fixture-workspace",
                    "project_id": "fixture-project", "root_ref": "fixture-root",
                    "root_fingerprint": String(repeating: "b", count: 64), "binding_scope": "codex_cli",
                    "permission": "write", "capabilities": capabilities]]]]]
    }

    package static func encode(_ object: [String: Any]) throws -> Data {
        try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes])
    }
}
