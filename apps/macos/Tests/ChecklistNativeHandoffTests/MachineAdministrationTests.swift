import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistNativeHandoff
@testable import ChecklistTransport

final class MachineAdministrationTests: XCTestCase {
    func testExactCLIArgumentsBindEachSignedPermitAndWireBody() throws {
        for example in Self.examples {
            let (invocation, permit, bytes) = try Self.prepare(example)
            guard case .administration(let pinned) = try invocation.intent(bytes, permit: permit) else {
                return XCTFail("Expected a machine maintenance intent")
            }
            let intent = try pinned.target.intent()
            let parts = try intent.parts()
            XCTAssertEqual(intent.route?.joined(separator: "/"), example.path)
            XCTAssertEqual(try JSONDecoder().decode(WatchValue.self, from: parts.normalized), .object(pinned.target.arguments))
            XCTAssertEqual(try JSONDecoder().decode(WatchValue.self, from: parts.wire), .object(example.body))
            XCTAssertNil(intent.target.projectID)
            let other = OwnerIntent(method: intent.method, target: intent.target, arguments: intent.arguments,
                                    route: ["v1", "auth", "wrong", "fixture", "rename"])
            XCTAssertThrowsError(try other.parts())
        }
    }

    func testCLIRefusesMismatchedPermitArgumentsUnknownGrantsAndImpreciseHost() throws {
        let example = try XCTUnwrap(Self.examples.first)
        let (_, permit, bytes) = try Self.prepare(example)
        let proof = [permit.digest, permit.issuer, permit.epoch]
        let changed = try MachineApprovalCommand.Invocation(["--associate-host", "other", Self.host, "Fixture", "linux"] + proof)
        XCTAssertThrowsError(try changed.intent(bytes, permit: permit))
        XCTAssertThrowsError(try MachineApprovalCommand.Invocation(["--associate-host", "fixture", "not-a-uuid", "Fixture", "linux"] + proof))
        XCTAssertThrowsError(try MachineApprovalCommand.Invocation(["--replace-grants", "fixture", "full", "work_claim"] + proof))
        XCTAssertThrowsError(try MachineApprovalCommand.Invocation(["--replace-grants", "fixture", "work_claim", "work_claim"] + proof))
        XCTAssertThrowsError(try MachineApprovalCommand.Invocation(["--replace-grants", "fixture", "unknown_right"] + proof))
        XCTAssertThrowsError(try MachineApprovalCommand.Invocation(["--rename-computer", Self.host, "Bad\nname"] + proof))
    }

    func testAssociateRenameAndGrantsSendExactOwnerProof() async throws {
        for example in Self.examples { try await exerciseSigned(example) }
    }

    func testProjectScopeIsExplicitInPermitAndReceipt() throws {
        let example = try XCTUnwrap(Self.examples.first { $0.body["all_projects"] == .boolean(true) })
        let (invocation, permit, bytes) = try Self.prepare(example)
        guard case .administration(let pinned) = try invocation.intent(bytes, permit: permit) else { return XCTFail() }
        var receipt = example.receipt
        receipt["all_projects"] = nil
        XCTAssertThrowsError(try pinned.target.requireReceipt(.object(receipt)))
        receipt["all_projects"] = .boolean(false)
        XCTAssertThrowsError(try pinned.target.requireReceipt(.object(receipt)))
        let proof = [permit.digest, permit.issuer, permit.epoch]
        let reduced = try MachineApprovalCommand.Invocation(["--replace-grants", "fixture", "task_list", "work_claim"] + proof)
        XCTAssertThrowsError(try reduced.intent(bytes, permit: permit))
        XCTAssertThrowsError(try MachineApprovalCommand.Invocation(["--replace-grants", "fixture", "--all-projects"] + proof))
    }

    private func exerciseSigned(_ example: Example) async throws {
        let (invocation, permit, bytes) = try Self.prepare(example)
        guard case .administration(let pinned) = try invocation.intent(bytes, permit: permit) else { return XCTFail("Expected an intent") }
        let route = "/" + example.path
        let fixture = try OwnerFixture { request, reply, service in
            guard request.path == route, let id = request.headers["checklist-command-id"] else { return false }
            let body = try? JSONDecoder().decode(WatchValue.self, from: request.body)
            let signed = try? Self.dictionary(example.signed)
            guard let signed, body == .object(example.body), service.verifiesCommand(request, normalizedArguments: signed),
                  let data = try? Self.dictionary(example.receipt) else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            reply.json(OwnerFixture.receipt(id, data: data))
            return true
        }
        try await fixture.withSession { _ in
            fixture.device.permit()
            let receipt = try await fixture.client.sendOwnerCommand(pinned.target.intent()) { }
            let result = try OwnerResult(receipt)
            guard case .committed(_, let data) = result else { return XCTFail("Expected a committed result") }
            try pinned.target.requireReceipt(data)
            XCTAssertEqual(fixture.requests(route).count, 1)
        }
    }

    func testAdministrativeReceiptsRefuseChangedTargetOrCapabilities() throws {
        let target = try MachineAdministration.grants(issuer: "fixture", capabilities: ["full"])
        let receipt: [String: WatchValue] = ["issuer_id": .string("fixture"), "capabilities": .array([.string("full")]),
            "changed": .boolean(false), "project_count": .integer(1), "workspace_count": .integer(2), "session_count": .integer(0)]
        XCTAssertNoThrow(try target.requireReceipt(.object(receipt)))
        let wrong = receipt.merging(["issuer_id": .string("other")]) { _, new in new }
        XCTAssertThrowsError(try target.requireReceipt(.object(wrong)))
        let reduced = receipt.merging(["capabilities": .array([.string("work_claim")])]) { _, new in new }
        XCTAssertThrowsError(try target.requireReceipt(.object(reduced)))
    }

    private struct Example: Sendable {
        let prefix: [String]
        let path: String
        let body: [String: WatchValue]
        let signed: [String: WatchValue]

        var receipt: [String: WatchValue] {
            var data = signed
            data["changed"] = .boolean(true)
            if let name = signed["name"] {
                data["host"] = .object(["computer_id": .string(MachineAdministrationTests.host), "name": name,
                                        "platform": .string("linux")])
                data["previous_name"] = .string("Fixture")
            } else if signed["host"] != nil { data["previous_computer_id"] = .null }
            else {
                data["project_count"] = .integer(1)
                data["workspace_count"] = .integer(2)
                data["session_count"] = .integer(1)
            }
            return data
        }
    }

    private static let host = "00000000-0000-4000-8000-000000000021"
    private static let owner = "00000000-0000-4000-8000-000000000007"

    private static var examples: [Example] {
        let hostBody: WatchValue = .object(["computer_id": .string(host), "name": .string("Fixture"), "platform": .string("linux")])
        let grants: WatchValue = .array([.string("task_list"), .string("work_claim")])
        return [
            .init(prefix: ["--associate-host", "fixture", host, "Fixture", "linux"], path: "v1/auth/issuers/fixture/host",
                  body: ["host": hostBody], signed: ["issuer_id": .string("fixture"), "host": hostBody]),
            .init(prefix: ["--rename-computer", host, "New Name"], path: "v1/auth/computers/\(host)/rename",
                  body: ["name": .string("New Name")], signed: ["computer_id": .string(host), "name": .string("New Name")]),
            .init(prefix: ["--replace-grants", "fixture", "work_claim", "task_list"], path: "v1/auth/issuers/fixture/grants",
                  body: ["capabilities": grants], signed: ["issuer_id": .string("fixture"), "capabilities": grants]),
            scopedGrant(grants, enabled: true),
            scopedGrant(grants, enabled: false),
        ]
    }

    private static func scopedGrant(_ grants: WatchValue, enabled: Bool) -> Example {
        let flag = enabled ? "--all-projects" : "--bound-projects"
        let body: [String: WatchValue] = ["capabilities": grants, "all_projects": .boolean(enabled)]
        return .init(prefix: ["--replace-grants", "fixture", flag, "work_claim", "task_list"],
                     path: "v1/auth/issuers/fixture/grants", body: body,
                     signed: body.merging(["issuer_id": .string("fixture")]) { _, new in new })
    }

    private static func prepare(_ example: Example) throws -> (MachineApprovalCommand.Invocation, MachineApprovalPermit, Data) {
        var envelope = MachineApprovalWire.form()
        envelope["body"] = try dictionary(example.signed)
        let bytes = try MachineApprovalWire.encode(envelope)
        let invocation = try MachineApprovalCommand.Invocation(example.prefix + [bytes.sha256, owner, "1"])
        let row = ["id": owner, "intent_sha256": bytes.sha256, "owner_issuer": owner, "authority_epoch": "1"]
        let plist = [invocation.use.rawValue: [row]]
        XCTAssertThrowsError(try MachineApprovalPermit.find(in: plist, digest: bytes.sha256, issuer: owner, epoch: "1"))
        let permit = try MachineApprovalPermit.find(in: plist, digest: bytes.sha256, issuer: owner, epoch: "1", use: invocation.use)
        return (invocation, permit, bytes)
    }

    private static func dictionary(_ fields: [String: WatchValue]) throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(fields)) as? [String: Any])
    }
}
