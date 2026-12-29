import ChecklistTestFixtures
@testable import ChecklistNeedsYou
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

final class OwnerApprovalHostTests: XCTestCase {
    private static let route = "/v1/auth/machines/enrollments"
    private static let hostID = "00000000-0000-4000-8000-000000000041"
    private static let approvalID = "00000000-0000-4000-8000-000000000042"

    func testOptedInLocalComputerIsIncludedInExactSignedMachineEnrollment() async throws {
        let host = try MachineHost(computer: Self.hostID, name: "Fixture Mac", platform: "macos")
        let fixture = try Self.signedEnrollmentFixture(host)
        try await fixture.withSession { scope in
            let entry = try InboxEntry(wire(fixtureEntry("approval", "host-approval")))
            let approval = try await OwnerApproval.read(fixture.client, entry: entry)
            XCTAssertTrue(approval.canEnrollThisMac)
            let ordinary = try approval.approvalMachine(purpose: "machine_enroll", useRequestedCapabilities: false)
            XCTAssertNil(ordinary.fields["host"])
            fixture.device.permit()
            let (result, handoff) = try await approval.send(using: fixture.client, scope: scope, localHost: host)
            guard case .committed = result else { return XCTFail("Expected an enrollment receipt") }
            XCTAssertEqual(handoff?.approvalID, Self.approvalID)
            XCTAssertEqual(fixture.requests(Self.route).count, 1)
        }
    }

    func testProjectedExternalHostIsExactAndCannotBeReplacedWithLocalMetadata() throws {
        let entry = try InboxEntry(wire(fixtureEntry("approval", "host-approval")))
        let fields = ["computer_id": Self.hostID, "name": "Fixture Linux", "platform": "linux"]
        let remote = try OwnerApproval(entry: entry, record: wire(Self.record(host: fields)))
        let local = try MachineHost(computer: Self.hostID, name: "Fixture Mac", platform: "macos")
        XCTAssertFalse(remote.canEnrollThisMac)
        let approved = try remote.approvalMachine(purpose: "machine_enroll", useRequestedCapabilities: false)
        XCTAssertEqual(approved["host"].fields, fields.mapValues(WatchValue.string))
        XCTAssertThrowsError(try remote.approvalMachine(purpose: "machine_enroll", useRequestedCapabilities: false, localHost: local))
        let unset = try OwnerApproval(entry: entry, record: wire(Self.record()))
        XCTAssertThrowsError(try unset.approvalMachine(purpose: "machine_key_rotation", useRequestedCapabilities: false, localHost: local))
    }

    private static func signedEnrollmentFixture(_ host: MachineHost) throws -> OwnerFixture {
        let code = ScriptedService.randomSecret()
        return try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/workspace":
                var row = fixtureEntry("approval", "host-approval")
                row["approval"] = record()
                OwnerFixture.respond(reply, data: ["owner_inbox": ["rows": [row]]])
            case route:
                let machine = request.fields["machine"] as? [String: Any]
                let wireHost = try? wire(machine?["host"] as? [String: Any] ?? [:])
                guard wireHost?.fields == host.fields, service.verifiesCommand(request),
                      let id = request.headers["checklist-command-id"] else { return false }
                reply.json(["command_id": id, "command_outcome": "succeeded", "data": ["approval_id": approvalID, "code": code]],
                           headers: ["Cache-Control": "no-store"])
            default: return false
            }
            return true
        }
    }

    private static func record(host: [String: String]? = nil) -> [String: Any] {
        let grant: [String: Any] = ["id": "workspace", "project_id": "p", "root_ref": "root", "binding_scope": "codex_cli",
                                   "root_fingerprint": fixtureDigest, "permission": "write", "capabilities": ["full"]]
        var machine: [String: Any] = ["providers": ["codex"], "workspaces": [grant]]
        if let host { machine["host"] = host }
        return ["id": "host-approval", "project_id": "p", "purpose": "machine_enroll", "machine": machine,
                "target": ["issuer_id": "machine", "purpose": "machine_attestation", "fingerprint": fixtureDigest]]
    }
}
