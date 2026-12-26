@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistTransport

extension TransportTests {
    func testProjectIdentityAndIconCommandsUseSignedOwnerPath() async throws {
        let fixture = try ProjectCommandFixture()
        defer { fixture.server.close() }
        try await pair(fixture.client, device: fixture.device, service: fixture.service)
        let watch = try await live(fixture.client)
        defer { watch.cancel() }

        for method in ["project_edit", "project_icon_clear", "project_icon_import"] {
            let intent = try fixture.intent(method)
            fixture.device.permit()
            let receipt = try await fixture.client.sendOwnerCommand(intent, verifyTarget: {})
            let pending = try await fixture.client.pendingCommandIDs()
            if method == "project_icon_import" {
                XCTAssertFalse(receipt.terminal)
                XCTAssertEqual(receipt.outcome, "accepted")
                XCTAssertEqual(receipt.operationID, fixture.operationID)
                XCTAssertEqual(pending, [receipt.id])
                let recovered = try await fixture.client.recoverCommand(receipt.id)
                XCTAssertEqual(recovered?.id, receipt.id)
                XCTAssertEqual(recovered?.outcome, "committed")
            } else {
                XCTAssertTrue(receipt.terminal)
                XCTAssertEqual(receipt.outcome, "committed")
                XCTAssertTrue(pending.isEmpty)
            }
            let posts = fixture.server.requests.filter { $0.method == "POST" && $0.path == "/v1/commands/\(method)" }
            XCTAssertEqual(posts.count, 1)
        }
        let pending = try await fixture.client.pendingCommandIDs()
        XCTAssertTrue(pending.isEmpty)
        await fixture.client.close()
    }

    func testProjectIconClearStopsWhenTargetChangesAfterOwnerAuthorization() async throws {
        let fixture = try ProjectCommandFixture()
        defer { fixture.server.close() }
        try await pair(fixture.client, device: fixture.device, service: fixture.service)
        let watch = try await live(fixture.client)
        defer { watch.cancel() }
        let intent = try fixture.intent("project_icon_clear")
        let checks = Record<Bool>()
        let signatures = fixture.device.signaturesProduced
        fixture.device.permit()
        await assertError(.stale) {
            try await fixture.client.sendOwnerCommand(intent) {
                if checks.add(true) == 2 { throw ClientError.stale }
            }
        }
        XCTAssertEqual(checks.values.count, 2)
        XCTAssertEqual(fixture.device.signaturesProduced, signatures)
        XCTAssertFalse(fixture.server.requests.contains { $0.path == "/v1/commands/project_icon_clear" })
        let pending = try await fixture.client.pendingCommandIDs()
        XCTAssertTrue(pending.isEmpty)
        await fixture.client.close()
    }
}

private struct ProjectCommandFixture {
    private static let project = "fixture-project"
    private static let uploadID = "a434fb85-856b-428e-8620-04450038fd4d"
    let server: LoopbackHTTPS
    let device: SoftwareDevice
    let service: ScriptedService
    let client: ChecklistClient
    let operationID = "bbbd6f61-4211-41a7-af1c-1839aa3d28e0"

    init() throws {
        let server = try LoopbackHTTPS()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        self.server = server
        self.device = device
        self.service = service
        client = server.client(storage: MemoryVault(), device: device)
        let operation = operationID
        let accepted = Record<String>()
        service.install(on: server) { request, reply in
            Self.respond(request, reply: reply, service: service, operation: operation, accepted: accepted)
        }
    }

    func intent(_ method: String) throws -> OwnerIntent {
        let fields = Self.fields(for: method).merging(["project_id": Self.project]) { _, project in project }
        return OwnerIntent(method: method, target: .init(projectID: Self.project, form: method),
                           arguments: try JSONSerialization.data(withJSONObject: fields),
                           bodyFields: .init(projectID: true))
    }

    private static func fields(for method: String) -> [String: Any] {
        switch method {
        case "project_edit":
            return ["expected_revision": 7, "name": "Release Workshop", "key_prefix": "RW",
                    "icon": "hammer", "accent": "purple"]
        case "project_icon_clear":
            return ["expected_revision": 8]
        default:
            return ["expected_revision": 9, "staged_upload": uploadID]
        }
    }

    private static func respond(
        _ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService,
        operation: String, accepted: Record<String>
    ) -> Bool {
        if request.method == "POST", request.path == "/v1/command-admissions" {
            reply.json(["command_id": UUID().uuidString.lowercased(),
                        "command_admission": ScriptedService.randomSecret()], headers: ["Cache-Control": "no-store"])
            return true
        }
        if request.method == "GET", let id = accepted.values.last, request.path == "/v1/commands/\(id)" {
            reply.json(["command_id": id, "command_outcome": "committed", "data": ["id": project]])
            return true
        }
        let method = String(request.path.dropFirst("/v1/commands/".count))
        guard request.method == "POST", request.path.hasPrefix("/v1/commands/"),
              ["project_edit", "project_icon_clear", "project_icon_import"].contains(method) else { return false }
        let expected = fields(for: method).merging(["project_id": project]) { _, project in project }
        guard NSDictionary(dictionary: request.fields).isEqual(to: expected),
              service.verifiesCommand(request, projectIDInBody: true),
              let id = request.headers["checklist-command-id"] else {
            reply.json(403, ["error": ["code": "FORBIDDEN"]])
            return true
        }
        if method == "project_icon_import" {
            _ = accepted.add(id)
            reply.json(202, ["command_id": id, "command_outcome": "accepted", "operation_id": operation])
        } else {
            reply.json(["command_id": id, "command_outcome": "committed", "data": ["id": project]])
        }
        return true
    }
}
