@testable import ChecklistTestFixtures
import ChecklistTransport
@testable import ChecklistWorkspaceMediaIntake
import CryptoKit
import XCTest

private struct IntakeTransfer: Sendable {
    let file: URL
    let bytes: Data
    let model = IntakeFixture()
    let upload = UUID().uuidString.lowercased()
    let object = UUID().uuidString.lowercased()
    var path: String { "/checklist-managed/staging/\(upload)/\(file.lastPathComponent)" }

    func serve(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/projects/p/uploads":
            let headers = ["x-checklist-grant": UUID().uuidString.lowercased(), "content-length": String(bytes.count),
                           "x-amz-checksum-sha256": Data(SHA256.hash(data: bytes)).base64EncodedString()]
            let transfer: [String: Any] = ["url": service.origin.description + path + "?grant=fixture",
                                          "expires_at": ISO8601DateFormatter().string(from: Date().addingTimeInterval(60)),
                                          "headers": headers]
            OwnerFixture.accept(request, using: service, reply, data: [
                "upload_id": upload, "object_id": object, "object_version": 1, "size": bytes.count,
                "sha256": bytes.ownerDigest, "transfer": transfer
            ])
        case path:
            let valid = request.method == "PUT" && request.body == bytes && request.headers["authorization"] == nil
            reply.send(valid ? 200 : 403, headers: ["Cache-Control": "no-store"])
        case "/v1/projects/p/uploads/\(upload)/commit":
            OwnerFixture.accept(request, using: service, reply, data: [
                "object_id": object, "object_version": 1, "sha256": bytes.ownerDigest, "state": "published"
            ])
        default: return model.serve(request, reply, service)
        }
        return true
    }
}

@MainActor
final class IntakeUploadTests: XCTestCase {
    func testFinderTransfersVerifiedBytesBeforePreviewAndRetiresReceipts() async throws {
        let file = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("ChecklistOwnerActionsTests/Fixtures/mixed-draft-publication.json")
        let transfer = try IntakeTransfer(file: file, bytes: Data(contentsOf: file))
        let fixture = try OwnerFixture(route: transfer.serve)
        try await fixture.withSession { _ in
            let desk = IntakeDesk(client: fixture.client, project: "p", authorized: { true },
                                  changed: {}, destination: .intake(round: "round"))
            desk.dialogs.review = { _, _ in true }
            desk.dialogs.picker = { [file] }
            _ = try await desk.read()
            let choices = try XCTUnwrap(desk.current?.controls?.display.choices["source"])
            let files = try XCTUnwrap(choices.first { $0.label == "Finder files" })
            _ = try await desk.draft("select_source", values: ["ref": files.ref])
            _ = try await desk.propose("choose_files")
            fixture.device.permit(3)
            let result = try await desk.propose("preview")
            XCTAssertEqual(fixture.requests(transfer.path).count, 1)
            let preview = try XCTUnwrap(fixture.requests("/v1/commands/media_intake_preview").first)
            XCTAssertEqual(preview.fields["sources"] as? [[String: String]], [["object_id": transfer.object]])
            XCTAssertFalse(result.json.contains(transfer.object))
            XCTAssertFalse(result.json.contains(transfer.upload))
            XCTAssertTrue(result.json.contains("recorded"))
            let ids = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(ids.isEmpty)
        }
    }
}
