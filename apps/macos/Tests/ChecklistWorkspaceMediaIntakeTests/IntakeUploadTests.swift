import ChecklistMedia
@testable import ChecklistTestFixtures
import ChecklistTransport
@testable import ChecklistWorkspaceMediaIntake
import CryptoKit
import XCTest

let intakeFixtureFile = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
    .appendingPathComponent("ChecklistOwnerActionsTests/Fixtures/mixed-draft-publication.json")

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
    private func prepare(_ client: ChecklistClient, files: [URL]) async throws -> IntakeDesk {
        let desk = IntakeDesk(client: client, project: "p", authorized: { true },
                              changed: {}, destination: .intake(round: "round"))
        desk.dialogs.review = { _, _ in true }
        desk.dialogs.picker = { files }
        _ = try await desk.read()
        let choices = try XCTUnwrap(desk.current?.controls?.display.choices["source"])
        let choice = try XCTUnwrap(choices.first { $0.label == "Finder files" })
        _ = try await desk.draft("select_source", values: ["ref": choice.ref])
        _ = try await desk.propose("choose_files")
        return desk
    }

    func testFinderTransfersVerifiedBytesBeforePreviewAndRetiresReceipts() async throws {
        let file = intakeFixtureFile
        let transfer = try IntakeTransfer(file: file, bytes: Data(contentsOf: file))
        let fixture = try OwnerFixture(route: transfer.serve)
        try await fixture.withSession { _ in
            let desk = try await prepare(fixture.client, files: [file])
            fixture.device.permit(3)
            let result = try await desk.propose("preview")
            XCTAssertEqual(fixture.requests(transfer.path).count, 1)
            let preview = try XCTUnwrap(fixture.requests("/v1/commands/media_intake_preview").first)
            XCTAssertEqual(preview.fields["sources"] as? [[String: String]], [["object_id": transfer.object]])
            XCTAssertFalse(result.json.contains(transfer.object))
            XCTAssertFalse(result.json.contains(transfer.upload))
            XCTAssertTrue(result.json.contains("recorded"))
            let ids = try await fixture.client.pendingCommandIDs(includeSettledFeatures: true)
            XCTAssertTrue(ids.isEmpty)
        }
    }

    func testSameSizeReplacementDuringApprovalCannotBecomeTheUpload() async throws {
        let scratch = try IntakeScratch()
        defer { scratch.retire() }
        let file = scratch.folder.appendingPathComponent("take.txt")
        try Data("A".utf8).write(to: file)
        let fixture = try OwnerFixture(route: IntakeFixture().serve)
        try await fixture.withSession { _ in
            let desk = try await prepare(fixture.client, files: [file])
            let original = try FileManager.default.attributesOfItem(atPath: file.path)
            let modified = try XCTUnwrap(original[.modificationDate] as? Date)
            desk.dialogs.review = { _, _ in
                do {
                    try Data("B".utf8).write(to: file)
                    try FileManager.default.setAttributes([.modificationDate: modified], ofItemAtPath: file.path)
                } catch { XCTFail("Could not switch the synthetic input") }
                return true
            }
            let result = try await desk.propose("preview")
            XCTAssertTrue(result.json.contains("Choose the files again"))
            XCTAssertTrue(desk.current?.state.files.isEmpty == true)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/projects/p/uploads").isEmpty)
        }
    }

    func testSaveAfterReservationCannotReplaceApprovedBytesOnTheWire() async throws {
        let scratch = try IntakeScratch()
        defer { scratch.retire() }
        let original = scratch.folder.appendingPathComponent("take.txt")
        let approved = Data("take A".utf8)
        let replacement = Data("take B".utf8)
        try approved.write(to: original)
        let transfer = IntakeTransfer(file: original, bytes: approved)
        let fixture = try OwnerFixture { request, reply, service in
            if request.path == "/v1/projects/p/uploads" {
                // The native preview has verified the bytes. Save the same
                // length of new content just before the PUT opens a stream.
                do { try replacement.write(to: original) }
                catch { XCTFail("Could not edit the synthetic input") }
            }
            return transfer.serve(request, reply, service)
        }
        try await fixture.withSession { _ in
            let desk = try await prepare(fixture.client, files: [original])
            fixture.device.permit(3)
            let result = try await desk.propose("preview")
            XCTAssertEqual(try Data(contentsOf: original), replacement)
            XCTAssertEqual(fixture.requests(transfer.path).map(\.body), [approved])
            XCTAssertTrue(result.json.contains("recorded"))
        }
    }

    func testVerifiedSnapshotIsPrivateAndReopensWithOnlyApprovedBytes() async throws {
        let scratch = try IntakeScratch()
        defer { scratch.retire() }
        let original = scratch.folder.appendingPathComponent("take.txt")
        let bytes = Data("Approved".utf8)
        try bytes.write(to: original)
        let selected = try await IntakeFile.inspect(original)
        let snapshot = try await selected.snapshot()
        let folder = snapshot.url.deletingLastPathComponent()
        defer {
            snapshot.discard()
            XCTAssertFalse(FileManager.default.fileExists(atPath: folder.path))
            XCTAssertTrue(FileManager.default.fileExists(atPath: original.path))
        }
        let attributes = try FileManager.default.attributesOfItem(atPath: snapshot.url.path)
        XCTAssertEqual((attributes[.posixPermissions] as? NSNumber)?.intValue, 0o400)
        XCTAssertEqual(snapshot.url.lastPathComponent, original.lastPathComponent)
        XCTAssertNotEqual(snapshot.url, original)
        XCTAssertEqual(try Data(contentsOf: snapshot.url).ownerDigest, selected.digest)
        try Data("Replaced".utf8).write(to: original)
        let stream = try XCTUnwrap(InputStream(url: snapshot.url))
        stream.open()
        defer { stream.close() }
        var buffer = [UInt8](repeating: 0, count: bytes.count)
        XCTAssertEqual(stream.read(&buffer, maxLength: bytes.count), bytes.count)
        XCTAssertEqual(Data(buffer), bytes)
    }

    func testSnapshotOpenRefusesLinksAndExistingDestinations() async throws {
        let scratch = try IntakeScratch()
        defer { scratch.retire() }
        let original = scratch.folder.appendingPathComponent("original")
        let link = scratch.folder.appendingPathComponent("link")
        let copy = scratch.folder.appendingPathComponent("copy")
        let bytes = Data("Approved".utf8)
        try bytes.write(to: original)
        let version = try IntakeFile.Version(original)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: original)
        XCTAssertThrowsError(try MediaIntakeUpload.openSnapshot(link, to: copy, inode: version.file, size: version.size))
        XCTAssertFalse(FileManager.default.fileExists(atPath: copy.path))
        XCTAssertThrowsError(try MediaIntakeUpload.openSnapshot(original, to: link, inode: version.file, size: version.size))
        try bytes.write(to: copy)
        XCTAssertThrowsError(try MediaIntakeUpload.openSnapshot(original, to: copy, inode: version.file, size: version.size))
        XCTAssertEqual(try Data(contentsOf: copy), bytes)
        XCTAssertEqual(try Data(contentsOf: original), bytes)
    }

    func testInterruptedSecondUploadReconcilesExactFeaturesAfterClosureAndRestart() async throws {
        let scratch = try IntakeScratch()
        defer { scratch.retire() }
        let pair = try IntakePair(folder: scratch.folder)
        let fixture = try OwnerFixture(route: pair.serve)
        try await fixture.withSession { _ in
            let desk = try await prepare(fixture.client, files: [pair.first.file, pair.second.file])
            fixture.device.permit(4)
            let task = Task { try await desk.propose("preview") }
            let deadline = ContinuousClock.now + .seconds(10)
            while pair.held.values.isEmpty && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(15))
            }
            desk.end()
            let reply = try XCTUnwrap(pair.held.values.first)
            reply.send(200, headers: ["Cache-Control": "no-store"])
            do { _ = try await task.value; XCTFail("The visit ended") } catch {}
            let receipts = try await pair.receipts(fixture.client)
            XCTAssertEqual(receipts.count, 3)
            XCTAssertTrue(receipts.keys.contains { $0.form == "intake-commit:" + pair.first.upload })
            await fixture.client.close()
            pair.closed.add(true)
            let client = try await fixture.reopen()
            let reopened = IntakeDesk(client: client, project: "p", authorized: { true }, changed: {})
            let waiting = try await reopened.read()
            XCTAssertTrue(waiting.json.contains("Interrupted file upload"))
            XCTAssertFalse(waiting.json.contains("retry_original"))
            let restored = try await pair.receipts(client)
            XCTAssertEqual(restored, receipts)
            _ = try await reopened.propose("check_receipt")
            for target in receipts.keys {
                let saved = try await client.featureCommand(for: target)
                XCTAssertNil(saved)
            }
            XCTAssertTrue(fixture.requests("/v1/commands/media_intake_preview").isEmpty)
            XCTAssertEqual(fixture.requests("/v1/projects/p/uploads").count, 2)
            await client.close()
        }
    }
}

private struct IntakePair: Sendable {
    let first: IntakeTransfer
    let second: IntakeTransfer
    let held = Record<LoopbackHTTPS.Reply>()
    let closed = Record<Bool>()

    init(folder: URL) throws {
        first = try IntakeTransfer(file: intakeFixtureFile, bytes: Data(contentsOf: intakeFixtureFile))
        let file = folder.appendingPathComponent("other.txt")
        let bytes = Data("second synthetic upload".utf8)
        try bytes.write(to: file)
        second = IntakeTransfer(file: file, bytes: bytes)
    }

    func serve(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        if request.path == second.path { held.add(reply); return true }
        if request.fields["name"] as? String == second.file.lastPathComponent { return second.serve(request, reply, service) }
        if !closed.values.isEmpty && request.path == "/v1/queries/media_round_page" {
            OwnerFixture.respond(reply, data: ["rows": [], "offset": 0, "has_more": false])
            return true
        }
        if !closed.values.isEmpty && request.path == "/v1/queries/media_round_header" {
            var header = first.model.round
            header["state"] = "closed"
            OwnerFixture.respond(reply, data: header)
            return true
        }
        return first.serve(request, reply, service)
    }

    func receipts(_ client: ChecklistClient) async throws -> [DraftScope: String] {
        var result: [DraftScope: String] = [:]
        for id in try await client.pendingCommandIDs(includeSettledFeatures: true) {
            guard let entry = try await client.pendingFeature(for: id) else { continue }
            let stored = try await client.featureCommand(for: entry.scope)
            XCTAssertEqual(stored?.id, id)
            result[entry.scope] = id
        }
        return result
    }
}

private struct IntakeScratch {
    let folder: URL

    init() throws {
        let base = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
        folder = base.deletingLastPathComponent().appendingPathComponent(".build/intake-input-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
    }

    func retire() {
        let manager = FileManager.default
        let target = manager.homeDirectoryForCurrentUser.appendingPathComponent(".Trash/" + folder.lastPathComponent)
        XCTAssertNoThrow(try manager.moveItem(at: folder, to: target))
        XCTAssertTrue(manager.fileExists(atPath: target.path))
        XCTAssertFalse(manager.fileExists(atPath: folder.path))
    }
}
