@testable import ChecklistCapture
@testable import ChecklistFileReferences
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
import os
import XCTest

@MainActor
final class CaptureReferenceTests: XCTestCase {
    func testPickCancelRemoveAndCopyStaySeparate() async throws {
        let route = ReferenceRoute()
        let fixture = try OwnerFixture(route: route.respond)
        try await fixture.withSession { _ in
            let editor = await route.editor(fixture.client)
            await editor.chooseReference { nil }
            XCTAssertEqual(editor.draft.attachmentCount, 0)
            route.mode.withLock { $0 = .unbound }
            await editor.chooseReference { XCTFail("No folder is bound"); return nil }
            XCTAssertEqual(editor.issue, FileReferenceError.workspaceNotBound.userMessage)
            route.mode.withLock { $0 = .normal }
            let file = try route.file()
            defer { route.clean() }
            await editor.chooseReference { file }
            let link = try XCTUnwrap(editor.draft.references?.first)
            XCTAssertFalse(editor.canChangeProject)
            XCTAssertNil(editor.draft.files)
            await editor.addFiles([.file(file)])
            XCTAssertEqual(editor.draft.attachmentCount, 2)
            let copy = try XCTUnwrap(editor.draft.files?.first)
            await editor.removeReference(link)
            XCTAssertEqual(editor.draft.files, [copy])
            await editor.removeQueuedFiles()
            XCTAssertTrue(editor.canChangeProject)
            XCTAssertEqual(try Data(contentsOf: file), route.bytes)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testChangedFileWorkspaceAndProjectFailBeforeCreation() async throws {
        let route = ReferenceRoute()
        let fixture = try OwnerFixture(route: route.respond)
        try await fixture.withSession { _ in
            let editor = await route.editor(fixture.client)
            let file = try route.file()
            defer { route.clean() }
            await editor.chooseReference { file }
            for mode in [ReferenceRoute.Mode.rebound, .projectChanged, .grantChanged, .normal] {
                route.mode.withLock { $0 = mode }
                if mode == .normal { try Data("replacement".utf8).write(to: file, options: .atomic) }
                let ticket = await editor.submit()
                XCTAssertNil(ticket)
                XCTAssertEqual(editor.draft.attachmentCount, 1)
                XCTAssertTrue(editor.canEdit)
            }
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    private func withLink(
        _ test: @MainActor (ReferenceRoute, OwnerFixture, CaptureEditor, URL) async throws -> Void
    ) async throws {
        let route = ReferenceRoute()
        let fixture = try OwnerFixture(route: route.respond)
        try await fixture.withSession { _ in
            fixture.device.permit(4)
            let editor = await route.editor(fixture.client)
            let file = try route.file()
            defer { route.clean() }
            await editor.chooseReference { file }
            try await test(route, fixture, editor, file)
        }
    }

    func testChangedTicketAndWrongProofNeverUploadOrRelink() async throws {
        try await withLink { route, fixture, editor, _ in
            route.mode.withLock { $0 = .ticketChanged }
            let changed = await editor.submit()
            XCTAssertNil(changed)
            XCTAssertEqual(editor.draft.created?.revision, 4)
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            route.mode.withLock { $0 = .wrongProof }
            let mismatch = await editor.submit()
            XCTAssertNil(mismatch)
            XCTAssertEqual(editor.issue, FileReferenceError.fileChanged.userMessage)
            XCTAssertTrue(fixture.requests(route.path).isEmpty)
            XCTAssertTrue(fixture.requests("/v1/projects/p/uploads").isEmpty)
            await editor.removeReference(try XCTUnwrap(editor.draft.references?.first))
            let finished = await editor.submit()
            XCTAssertEqual(finished, WatchID("p", "new"))
            XCTAssertEqual(fixture.requests("/v1/commands/task_create").count, 1)
        }
    }

    func testExpiredProofRetiresOnlyAfterVerifiedAbsenceAndWaitsForPress() async throws {
        try await withLink { route, fixture, editor, _ in
            let link = try XCTUnwrap(editor.draft.references?.first)
            route.mode.withLock { $0 = .ambiguous }
            let lost = await editor.submit()
            XCTAssertNil(lost)
            route.elapsed.withLock { $0 = 120 }
            let unresolved = await editor.submit()
            XCTAssertNil(unresolved)
            let saved = try await fixture.client.featureCommand(for: link.feature)
            XCTAssertEqual(try XCTUnwrap(saved).id, route.commands.values.first)
            route.mode.withLock { $0 = .absent }
            let absent = await editor.submit()
            XCTAssertNil(absent)
            let retired = try await fixture.client.featureCommand(for: link.feature)
            XCTAssertNil(retired)
            XCTAssertEqual(editor.draft.references, [link])
            try route.checkRequests(fixture)
            route.mode.withLock { $0 = .accept }
            let completed = await editor.submit()
            XCTAssertEqual(completed, WatchID("p", "new"))
            XCTAssertEqual(Set(route.commands.values).count, 2)
            XCTAssertEqual(fixture.requests("/v1/commands/task_create").count, 1)
        }
    }

    func testHeldPressAndLostReceiptRecoverOneLinkAfterRestart() async throws {
        try await withLink { route, fixture, editor, file in
            let link = try XCTUnwrap(editor.draft.references?.first)
            let first = Task { await editor.submit() }
            let deadline = ContinuousClock.now + .seconds(5)
            while route.held.values.isEmpty && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(10))
            }
            let reply = try XCTUnwrap(route.held.values.first, editor.issue ?? "No save")
            let duplicate = await editor.submit()
            XCTAssertNil(duplicate)
            reply.send(503)
            let lost = await first.value
            XCTAssertNil(lost)
            await editor.removeReference(link)
            XCTAssertEqual(editor.draft.references, [link])
            let original = try await fixture.client.featureCommand(for: link.feature)
            XCTAssertEqual(try XCTUnwrap(original).id, route.commands.values.first)
            try Data("changed after commit".utf8).write(to: file)
            await fixture.client.close()
            let client = try await fixture.reopen()
            let stream = try await fixture.startStream(client)
            defer { stream.cancel() }
            route.elapsed.withLock { $0 = 120 }
            let restored = await route.editor(client)
            XCTAssertEqual(restored.draft, editor.draft)
            route.mode.withLock { $0 = .wrongReceipt }
            let wrong = await restored.submit()
            XCTAssertNil(wrong)
            XCTAssertEqual(restored.draft.references, [link])
            route.mode.withLock { $0 = .normal }
            let ticket = await restored.submit()
            XCTAssertEqual(ticket, WatchID("p", "new"))
            XCTAssertEqual(restored.draft.attachmentCount, 0)
            let remaining = try await client.pendingCommandIDs(includeSettledFeatures: true)
            XCTAssertTrue(remaining.isEmpty)
            await client.close()
            try route.checkRequests(fixture)
        }
    }
}

private final class ReferenceRoute: FileProofSigning, Sendable {
    enum Mode { case normal, unbound, rebound, grantChanged, projectChanged, ticketChanged, wrongProof, wrongReceipt, ambiguous, absent, accept }
    let elapsed = OSAllocatedUnfairLock(initialState: 0.0)
    func now() -> Date { Date().addingTimeInterval(elapsed.withLock { $0 }) }
    let mode = OSAllocatedUnfairLock(initialState: Mode.normal)
    let held = Record<LoopbackHTTPS.Reply>()
    let commands = Record<String>()
    let path = "/v1/commands/attachment_reference_save"
    let bytes = Data("synthetic capture input".utf8)
    let root = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
    let rootRef = UUID().uuidString.lowercased()
    let localRef = UUID().uuidString.lowercased()

    func file() throws -> URL {
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        let file = root.appending(path: "notes.txt")
        try bytes.write(to: file)
        return file
    }

    func clean() { try? FileManager.default.trashItem(at: root, resultingItemURL: nil) }

    @MainActor func editor(_ client: ChecklistClient) async -> CaptureEditor {
        let staging = CaptureStaging(directory: root.appending(path: "copies", directoryHint: .isDirectory))
        let editor = CaptureEditor(client: client, draftID: nil, staging: staging, signer: self, now: now)
        await editor.restore(initialProject: "p", initialEpic: "epic")
        if editor.draft.title.isEmpty { editor.draft.title = "New link" }
        return editor
    }

    func signReference(_ input: FileProofSignInput) async throws -> SignedMachineProof {
        guard input.target.taskID == "new", input.target.expectedTicketRevision == 4,
              input.target.projectID == "p", input.binding.revision == 3,
              input.target.url.lastPathComponent == "notes.txt" else { throw ClientError.stale }
        let digest = mode.withLock { $0 } == .wrongProof ? Data().ownerDigest : bytes.ownerDigest
        let file = ProofFileMetadata(localRef: localRef, kind: .file, name: "notes.txt",
                                     size: Int64(bytes.count), sha256: digest)
        let signature = Data(repeating: 0, count: 64).base64EncodedString().replacingOccurrences(of: "=", with: "")
        return SignedMachineProof(file: file, machineProof: .init(machine: input.binding.machine,
            expiresAt: Int64(now().timeIntervalSince1970) + 45, signature: signature))
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        let current = mode.withLock { $0 }
        switch (request.method, request.path) {
        case ("GET", "/v1/projects/p/settings"):
            OwnerFixture.respond(reply, data: settings(current))
        case ("GET", "/v1/projects/p/epics"):
            OwnerFixture.respond(reply, data: ["groups": [["id": "epic", "project_id": "p", "archived": false]]])
        case ("POST", "/v1/commands/task_create"):
            OwnerFixture.accept(request, using: service, reply, data: [
                "project_id": "p", "id": "new", "epic_id": "epic", "revision": 4,
            ])
        case ("GET", "/v1/projects/p/tickets/new"):
            OwnerFixture.respond(reply, data: ["project_id": "p", "id": "new", "revision": current == .ticketChanged ? 5 : 4])
        case ("POST", path):
            guard service.verifiesCommand(request, projectIDInBody: true) else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            commands.add(request.headers["checklist-command-id"] ?? "")
            receive(reply, current)
        case ("GET", "/v1/commands/" + (commands.values.first ?? "none")):
            if current == .ambiguous { reply.json(404, [:]) }
            else if current == .absent {
                reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
            } else { reply.json(OwnerFixture.receipt(commands.values.first ?? "", data: result(current))) }
        default: return false
        }
        return true
    }

    private func receive(_ reply: LoopbackHTTPS.Reply, _ current: Mode) {
        switch current {
        case .ambiguous: reply.send(503)
        case .accept: reply.json(OwnerFixture.receipt(commands.values.last ?? "", data: result(current)))
        default: held.add(reply)
        }
    }

    private func settings(_ current: Mode) -> [String: Any] {
        var settings: [String: Any] = ["id": "p", "revision": current == .projectChanged ? 8 : 7]
        if current != .unbound {
            settings["workspace_binding"] = [
                "revision": current == .rebound ? 4 : 3, "label": "Workspace", "machine_id": "machine",
                "machine_generation": 1, "machine_grant_generation": current == .grantChanged ? 2 : 1,
                "root_ref": rootRef, "root_fingerprint": bytes.ownerDigest,
            ] as [String: Any]
        }
        return settings
    }

    private func result(_ current: Mode) -> [String: Any] {
        ["id": "linked", "project_id": "p", "task_id": current == .wrongReceipt ? "other" : "new",
         "revision": 1, "mode": "external_reference", "name": "notes.txt", "size": bytes.count,
         "sha256": bytes.ownerDigest, "kind": "file", "workspace_revision": 3, "machine_id": "machine",
         "root_ref": rootRef, "local_ref": localRef]
    }

    func checkRequests(_ fixture: OwnerFixture) throws {
        XCTAssertEqual(fixture.requests("/v1/commands/task_create").count, 1)
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 2)
        XCTAssertEqual(fixture.requests(path).count, 1)
        XCTAssertTrue(fixture.requests("/v1/projects/p/uploads").isEmpty)
        let request = try XCTUnwrap(fixture.requests(path).first)
        XCTAssertEqual(request.fields["task_id"] as? String, "new")
        XCTAssertEqual(request.fields["expected_ticket_revision"] as? Int, 4)
        XCTAssertEqual(request.fields["workspace_revision"] as? Int, 3)
        for path in [path, "/v1/commands/task_create"] {
            let body = try XCTUnwrap(fixture.requests(path).first).body
            XCTAssertFalse(String(decoding: body, as: UTF8.self).contains(root.lastPathComponent))
        }
    }
}
