import ChecklistTestFixtures
import ChecklistOwner
@testable import ChecklistCapture
import ChecklistTransport
import CryptoKit
import Foundation
import XCTest
@testable import ChecklistConnection
@testable import ChecklistDetailFeatures
@testable import ChecklistEvidence
@testable import ChecklistFileReferences
@testable import ChecklistNeedsYou
@testable import ChecklistOverview
@testable import ChecklistPreferences
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
final class CaptureAttachmentTests: XCTestCase {
    func testManagedStagingCopiesBytesAndRefusesSymlinks() throws {
        let root = CaptureAttachmentFixture.root()
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: root) }
        let source = root.appending(path: "document.txt")
        let content = Data("local synthetic file".utf8)
        try content.write(to: source)
        let staging = CaptureStaging(directory: root.appending(path: "private"))
        let selected = try staging.copy(source)
        try Data("changed input".utf8).write(to: source)
        let retained = try Data(contentsOf: staging.location(selected.id))
        XCTAssertEqual(retained, content)
        let privateMode = try FileManager.default.attributesOfItem(atPath: staging.location(selected.id).path)
        XCTAssertEqual(privateMode[.posixPermissions] as? Int, 0o600)
        XCTAssertEqual(selected.bytes, Int64(content.count))
        XCTAssertEqual(selected.digest, content.ownerDigest)

        let alias = root.appending(path: "alias")
        try FileManager.default.createSymbolicLink(at: alias, withDestinationURL: source)
        XCTAssertThrowsError(try staging.copy(alias))
        XCTAssertThrowsError(try staging.copy(root))
        staging.discard(selected.id)
        XCTAssertFalse(FileManager.default.fileExists(atPath: staging.location(selected.id).path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: source.path))
    }

    @MainActor func testManagedAttachmentRecoversExactCommandWithoutAnotherTransfer() async throws {
        let witness = CaptureAttachmentFixture()
        let fixture = try WatchFixture { request, reply, service in witness.respond(request, reply, service) }
        defer { fixture.server.close() }
        let watch = try await fixture.start(WatchModel())
        defer { watch.cancel() }
        let root = CaptureAttachmentFixture.root()
        defer { try? FileManager.default.removeItem(at: root) }
        let staging = CaptureStaging(directory: root)
        let staged = try staging.copy(witness.bytes, name: CaptureAttachmentFixture.name)
        let ticket = WatchID("p", "ticket")
        let upload = CaptureAttachmentTransfer(file: staged, ticket: ticket, client: fixture.client, staging: staging)
        fixture.device.permit(2)
        let first = try await upload.send(displayedRevision: 6)
        XCTAssertEqual(first, .pending(witness.attachCommand))
        let second = try await upload.send(displayedRevision: 7)
        guard case let .committed(command, row) = second else { return XCTFail("Expected committed attachment") }
        XCTAssertEqual(command, witness.attachCommand)
        XCTAssertEqual(row["id"].string, witness.seriesID)
        try await upload.acknowledge(command)
        try await upload.acknowledge(command)
        XCTAssertEqual(witness.seen.values, ["reserve", "put", "attach", "recover"])
        XCTAssertFalse(FileManager.default.fileExists(atPath: staging.location(staged.id).path))
    }

    func testAttachmentReceiptRejectsAnotherTicketOrObjectVersion() throws {
        let witness = CaptureAttachmentFixture()
        let file = StagedTicketAttachment(id: UUID(), name: CaptureAttachmentFixture.name,
                                          bytes: Int64(witness.bytes.count), digest: witness.bytes.ownerDigest)
        let ticket = WatchID("p", "ticket")
        let reserved = try CaptureUploadedFile(witness.value(witness.upload), ticket: ticket, revision: 4, file: file)
        XCTAssertNoThrow(try reserved.checkAttachment(witness.value(witness.attachment), ticket: ticket, file: file))
        for (field, wrong) in [("task_id", WatchValue.string("another")), ("object_version", .integer(2))] {
            var changed = try witness.value(witness.attachment).fields
            changed[field] = wrong
            XCTAssertThrowsError(try reserved.checkAttachment(.object(changed), ticket: ticket, file: file))
        }
    }
}

private struct CaptureAttachmentFixture: Sendable {
    static let name = "document.txt"
    let bytes = Data("local synthetic file".utf8)
    let reserveCommand = UUID().uuidString.lowercased()
    let attachCommand = UUID().uuidString.lowercased()
    let uploadID = UUID().uuidString.lowercased()
    let objectID = UUID().uuidString.lowercased()
    let seriesID = UUID().uuidString.lowercased()
    let grantID = UUID().uuidString.lowercased()
    let seen = Record<String>()
    private let admissions = Record<String>()

    static func root() -> URL {
        FileManager.default.temporaryDirectory.appending(path: "capture-tests-" + UUID().uuidString, directoryHint: .isDirectory)
    }

    private var path: String { "/checklist-managed/staging/\(uploadID)/\(Self.name)" }
    private var checksum: String { Data(SHA256.hash(data: bytes)).base64EncodedString() }

    var upload: [String: Any] {
        ["upload_id": uploadID, "object_id": objectID, "object_series_id": seriesID, "object_version": 1,
         "sha256": bytes.ownerDigest, "size": bytes.count, "state": "reserved",
         "expires_at": ISO8601DateFormatter().string(from: .now.addingTimeInterval(900))]
    }

    var attachment: [String: Any] {
        ["id": seriesID, "project_id": "p", "task_id": "ticket", "object_id": objectID, "object_version": 1,
         "name": Self.name, "sha256": bytes.ownerDigest, "size": bytes.count, "mode": "managed", "availability": "available"]
    }

    func value(_ fields: [String: Any]) throws -> WatchValue {
        try JSONDecoder().decode(WatchValue.self, from: JSONSerialization.data(withJSONObject: fields))
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch (request.method, request.path) {
        case ("GET", "/v1/projects"): WatchFixture.projects(reply)
        case ("GET", "/v1/tickets"): reply.json(WatchFixture.page(tasks: []))
        case ("GET", "/v1/projects/p/tickets/ticket"):
            var ticket = WatchFixture.record("ticket", "p", "queued")
            ticket["revision"] = seen.values.contains("attach") ? 7 : 6
            reply.json(["data": ticket])
        case ("POST", "/v1/command-admissions"): admission(reply)
        case ("POST", "/v1/projects/p/uploads"): reserve(request, reply, service)
        case ("PUT", path): put(request, reply)
        case ("POST", "/v1/commands/attachment_add"): attach(request, reply, service)
        case ("GET", "/v1/commands/" + attachCommand): recovered(reply)
        default: return false
        }
        return true
    }

    private func admission(_ reply: LoopbackHTTPS.Reply) {
        let command = admissions.add("issued") == 1 ? reserveCommand : attachCommand
        reply.json(["command_id": command, "command_admission": ScriptedService.randomSecret()],
                   headers: ["Cache-Control": "no-store"])
    }

    private func reserve(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        guard service.verifiesCommand(request, projectIDInBody: true),
              request.fields["task_id"] as? String == "ticket", request.fields["kind"] as? String == "attachment",
              request.fields["sha256"] as? String == bytes.ownerDigest else { reply.send(403); return }
        seen.add("reserve")
        var result = upload
        result["transfer"] = [
            "url": service.origin.description + path + "?grant=fixture",
            "expires_at": ISO8601DateFormatter().string(from: .now.addingTimeInterval(120)),
            "headers": ["content-length": String(bytes.count), "x-checklist-grant": grantID, "x-amz-checksum-sha256": checksum],
        ]
        reply.json(["command_id": reserveCommand, "command_outcome": "succeeded", "data": result])
    }

    private func put(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        guard request.body == bytes, request.headers["x-checklist-grant"] == grantID,
              request.headers["authorization"] == nil else { reply.send(403); return }
        seen.add("put")
        reply.send(200)
    }

    private func attach(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        guard service.verifiesCommand(request, projectIDInBody: true),
              request.fields["task_id"] as? String == "ticket", request.fields["staged_upload"] as? String == uploadID,
              request.fields["expected_revision"] as? Int == 6, request.fields["expected_sha256"] as? String == bytes.ownerDigest
        else { reply.send(403); return }
        seen.add("attach")
        reply.send(503)
    }

    private func recovered(_ reply: LoopbackHTTPS.Reply) {
        seen.add("recover")
        reply.json(["command_id": attachCommand, "command_outcome": "succeeded", "data": attachment])
    }
}
