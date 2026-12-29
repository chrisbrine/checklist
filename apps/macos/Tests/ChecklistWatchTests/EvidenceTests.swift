import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistConnection
@testable import ChecklistDetailFeatures
@testable import ChecklistEvidence
@testable import ChecklistFileReferences
@testable import ChecklistNeedsYou
@testable import ChecklistPreferences
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistTrustedControls
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
@testable import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class EvidenceTests: XCTestCase {
    func testExactAttachmentFilesAndLeaseRelease() async throws {
        let scenario = EvidenceScenario()
        let fixture = try WatchFixture(extra: scenario.route)
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let reader = EvidenceReader(client: fixture.client)
        let target = try XCTUnwrap(EvidenceTarget(.object(scenario.metadata), ticket: .init("p", "ticket")))

        fixture.device.permit(2)
        let preview = try await reader.read(target, as: .preview)
        defer { preview.discard() }
        XCTAssertEqual(preview.version, 6)
        XCTAssertEqual(preview.sha256, scenario.preview.sha256)
        XCTAssertTrue(preview.released)
        XCTAssertEqual(try Data(contentsOf: preview.url), scenario.preview)
        XCTAssertEqual(scenario.transfers.values, ["preview"])
        XCTAssertEqual(scenario.releases.values.count, 1)

        fixture.device.permit(2)
        let original = try await reader.read(target, as: .original)
        defer { original.discard() }
        XCTAssertEqual(original.version, 3)
        XCTAssertEqual(original.sha256, scenario.original.sha256)
        XCTAssertTrue(original.released)
        XCTAssertEqual(try Data(contentsOf: original.url), scenario.original)
        XCTAssertEqual(scenario.transfers.values, ["preview", "original"])
        XCTAssertEqual(scenario.releases.values.count, 2)
        XCTAssertEqual(scenario.validCommands.values, [true, true, true, true])
    }

    func testStaleRefusedAndUnsupportedEvidenceNeverFetchesBytes() async throws {
        let scenario = EvidenceScenario()
        let fixture = try WatchFixture(extra: scenario.route)
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        let reader = EvidenceReader(client: fixture.client)
        let target = try XCTUnwrap(EvidenceTarget(.object(scenario.metadata), ticket: .init("p", "ticket")))
        let retained = try XCTUnwrap(EvidenceTarget(.object([
            "attachment_id": .string("attach"), "attachment_revision": .integer(2),
            "sha256": .string(Data("old".utf8).sha256),
        ]), ticket: .init("p", "ticket"), reference: true))
        await assertIssue(.changed) { try await reader.read(retained, as: .original) }
        XCTAssertTrue(scenario.validCommands.values.isEmpty)

        scenario.mode = .fallback
        fixture.device.permit(2)
        await assertIssue(.unsupported) { try await reader.read(target, as: .preview) }
        XCTAssertEqual(scenario.releases.values.count, 1)

        scenario.mode = .wrongTicket
        fixture.device.permit(2)
        await assertIssue(.denied) { try await reader.read(target, as: .original) }
        XCTAssertEqual(scenario.releases.values.count, 2)

        scenario.mode = .expired
        fixture.device.permit(2)
        await assertIssue(.expired) { try await reader.read(target, as: .original) }
        XCTAssertEqual(scenario.releases.values.count, 3)
        XCTAssertTrue(scenario.transfers.values.isEmpty)

        scenario.mode = .changedBytes
        fixture.device.permit(2)
        await assertIssue(.changed) { try await reader.read(target, as: .original) }
        XCTAssertEqual(scenario.releases.values.count, 4)
        XCTAssertEqual(scenario.transfers.values, ["original"])

        scenario.mode = .missing
        fixture.device.permit()
        await assertIssue(.missing) { try await reader.read(target, as: .original) }
        XCTAssertEqual(scenario.releases.values.count, 4)

        scenario.mode = .refused
        fixture.device.permit()
        await assertIssue(.denied) { try await reader.read(target, as: .original) }
        XCTAssertEqual(scenario.releases.values.count, 4)
        XCTAssertEqual(scenario.transfers.values, ["original"])
        XCTAssertEqual(scenario.validCommands.values.count, 10)
        XCTAssertTrue(scenario.validCommands.values.allSatisfy { $0 })
    }

    private func assertIssue(_ issue: WatchIssue, operation: () async throws -> EvidenceFile) async {
        do {
            let file = try await operation()
            file.discard()
            XCTFail("Expected (issue)")
        } catch { XCTAssertEqual(WatchIssue(error), issue) }
    }
}

private final class EvidenceScenario: @unchecked Sendable {
    enum Mode { case normal, fallback, wrongTicket, expired, changedBytes, missing, refused }
    let original = Data("synthetic original".utf8)
    let preview = Data("synthetic small preview".utf8)
    let grantID = UUID().uuidString.lowercased()
    let transfers = Record<String>()
    let releases = Record<String>()
    let validCommands = Record<Bool>()
    private let lock = NSLock()
    private var currentMode = Mode.normal

    var mode: Mode {
        get { lock.withLock { currentMode } }
        set { lock.withLock { currentMode = newValue } }
    }

    var metadata: [String: WatchValue] {
        ["id": .string("attach"), "project_id": .string("p"), "task_id": .string("ticket"), "revision": .integer(5),
         "name": .string("Evidence.txt"), "mode": .string("managed"), "availability": .string("available"),
         "object_version": .integer(3), "size": .integer(Int64(original.count)), "sha256": .string(original.sha256)]
    }

    func route(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(reply)
        case ("GET", "/v1/tickets"): reply.json(WatchFixture.page(tasks: []))
        case ("GET", "/v1/queries/attachment_read"):
            let args = WatchFixture.args(request)
            guard args["project_id"] == "p", args["attachment_id"] == "attach" else { return false }
            reply.json(["data": WatchFixture.dictionary(metadata)])
        case ("POST", "/v1/command-admissions"):
            reply.json(["command_id": UUID().uuidString.lowercased(), "command_admission": ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
        case ("POST", "/v1/commands/attachment_read"), ("POST", "/v1/commands/attachment_read_release"):
            return routeReadCommand(request, reply, service)
        case ("GET", "/checklist-managed/projects/p/file"):
            guard request.headers["authorization"] == nil, request.headers["x-checklist-grant"] == grantID else { return false }
            let selected = WatchFixture.args(request)["shape"] ?? ""
            transfers.add(selected)
            let data = selected == "preview" ? preview : original
            reply.send(200, bytes: mode == .changedBytes ? Data(repeating: 65, count: data.count) : data,
                       headers: ["Cache-Control": "no-store"])
        default: return false
        }
        return true
    }

    private func routeReadCommand(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService
    ) -> Bool {
        let valid = service.verifiesCommand(request, projectIDInBody: true) && request.fields["project_id"] as? String == "p"
        validCommands.add(valid)
        guard valid, let id = request.headers["checklist-command-id"] else { return false }
        if request.path.hasSuffix("_release"), let hold = request.fields["read_hold_id"] as? String {
            releases.add(hold)
            reply.json(["command_id": id, "command_outcome": "succeeded", "data": ["read_hold_id": hold]])
        } else if mode == .refused || mode == .missing {
            reply.json(mode == .refused ? 403 : 410, [
                "command_id": id, "command_outcome": "rejected",
                "error": ["code": mode == .refused ? "FORBIDDEN" : "OBJECT_UNAVAILABLE"],
            ])
        } else {
            let selected = request.fields["representation"] as? String
            let isPreview = selected == "preview" && mode != .fallback
            let data = isPreview ? preview : original
            let representation = isPreview ? "preview" : "original"
            let expiry = ISO8601DateFormatter().string(from: Date().addingTimeInterval(mode == .expired ? -5 : 30))
            var fields = WatchFixture.dictionary(metadata)
            fields["size"] = data.count
            fields["sha256"] = data.sha256
            fields["object_version"] = isPreview ? 6 : 3
            fields["offset"] = 0
            fields["length"] = data.count
            fields["eof"] = true
            fields["read_hold_id"] = UUID().uuidString.lowercased()
            if mode != .fallback { fields["representation"] = representation }
            if mode == .wrongTicket { fields["task_id"] = "unrelated" }
            fields["transfer"] = ["url": service.origin.description + "/checklist-managed/projects/p/file?shape=" + representation,
                                  "headers": ["x-checklist-grant": grantID], "expires_at": expiry]
            reply.json(["command_id": id, "command_outcome": "succeeded", "data": fields],
                       headers: ["Cache-Control": "no-store"])
        }
        return true
    }
}
