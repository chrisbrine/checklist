@testable import ChecklistFileReferences
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
import os
import XCTest

@MainActor
final class AnswerLocalReferenceTests: XCTestCase {
    private let key = "support".opaqueID
    private let digestA = String(repeating: "a", count: 64)
    private let digestB = String(repeating: "b", count: 64)
    private let digestC = String(repeating: "c", count: 64)
    private let rootRef = "00000000-0000-4000-8000-000000000041"
    private let localRef = "00000000-0000-4000-8000-000000000042"
    private let sig = Data(repeating: 9, count: 64).base64EncodedString()
        .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")

    private struct LocalStubSigner: FileProofSigning {
        let respond: @Sendable (FileProofSignInput) throws -> SignedMachineProof
        func signReference(_ input: FileProofSignInput) async throws -> SignedMachineProof {
            try input.validate()
            return try respond(input)
        }
    }

    private func makeRef(
        id: String = "att-1", rev: Int64 = 1, kind: LocalReferenceKind = .file, name: String = "deploy.pub", digest: String? = nil
    ) -> SavedLocalReference {
        SavedLocalReference(
            attachmentID: id, revision: rev, workspaceRevision: 3,
            file: ProofFileMetadata(localRef: localRef, kind: kind, name: name, size: 2048, sha256: digest ?? digestA)
        )
    }

    private func makeForm(kind: String = "file", multiple: Bool = true, formRev: Int = 7) throws -> OwnerRequest {
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        var row = requestRow(form: formRev, withReview: false)
        row["file_requests"] = [["id": "support", "kind": kind, "prompt": "Key material", "multiple": multiple, "required": true]]
        return try OwnerRequest(entry: entry, request: wire(row), review: .null)
    }

    func testMutualExclusivityRefusesMixedCopyAndReferenceInActionAndStatement() throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let form = try makeForm(kind: "file", multiple: true)
        let copy = AnswerFile(objectID: "obj-1", objectVersion: 1, sha256: digestA, name: "copy.png", size: 512)
        let ref = AnswerFile(reference: makeRef(id: "att-1", rev: 1, kind: .file, name: "secret.key", digest: digestB))

        var mixed = RequestDraft(text: ["notes".opaqueID: "ok"], selections: ["check".opaqueID: ["passed".opaqueID]])
        mixed.files[key] = [copy, ref]
        XCTAssertThrowsError(try form.action(.answer, draft: mixed, inspected: [], client: fixture.client)) { error in
            XCTAssertEqual(error as? FileReferenceError, .mixedFileKinds)
        }

        var refOnly = mixed
        refOnly.files[key] = [ref]
        let action = try form.action(.answer, draft: refOnly, inspected: [], client: fixture.client)
        let plan = AnswerPlan(version: UUID(), response: .answer, action: action, draft: refOnly)
        let statement = try AnswerStatement(plan, for: form)
        let fileEntry = try XCTUnwrap(statement.arguments["files"].array.first)
        XCTAssertEqual(fileEntry["object_refs"], .null)
        XCTAssertEqual(fileEntry["reference_refs"].array.count, 1)
        XCTAssertTrue(statement.lines.contains("Key material secret.key · 2 KB · stays on this Mac"))
    }

    func testDuplicateLocalReferenceNamesDisambiguateWithoutPaths() throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let form = try makeForm(kind: "file", multiple: true)
        let r1 = AnswerFile(reference: makeRef(id: "att-1", rev: 1, name: "config.yml", digest: digestA))
        let r2 = AnswerFile(reference: makeRef(id: "att-2", rev: 1, name: "config.yml", digest: digestB))
        let draft = RequestDraft(
            text: ["notes".opaqueID: "ok"], selections: ["check".opaqueID: ["passed".opaqueID]], files: [key: [r1, r2]]
        )
        let action = try form.action(.answer, draft: draft, inspected: [], client: fixture.client)
        let statement = try AnswerStatement(.init(version: UUID(), response: .answer, action: action, draft: draft), for: form)
        XCTAssertTrue(statement.lines.contains("Key material config.yml · 2 KB · stays on this Mac · Earlier reference · aaaaaaaa"))
        XCTAssertTrue(statement.lines.contains("Key material config.yml · 2 KB · stays on this Mac · Earlier reference · bbbbbbbb"))
    }

    func testFolderQuestionAcceptsLocalDirectoryReferenceAndRefusesCopy() throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let form = try makeForm(kind: "directory", multiple: false)
        let copy = AnswerFile(objectID: "obj-1", objectVersion: 1, sha256: digestA, name: "a.bin", size: 100)
        let dirRef = AnswerFile(reference: makeRef(id: "dir-1", rev: 1, kind: .directory, name: "sprites", digest: digestC))

        let badDraft = RequestDraft(
            text: ["notes".opaqueID: "ok"], selections: ["check".opaqueID: ["passed".opaqueID]], files: [key: [copy]]
        )
        XCTAssertThrowsError(try form.action(.answer, draft: badDraft, inspected: [], client: fixture.client)) { error in
            XCTAssertEqual(error as? FileReferenceError, .directoryRequiresLocalReference)
        }

        let goodDraft = RequestDraft(
            text: ["notes".opaqueID: "ok"], selections: ["check".opaqueID: ["passed".opaqueID]], files: [key: [dirRef]]
        )
        let action = try form.action(.answer, draft: goodDraft, inspected: [], client: fixture.client)
        let statement = try AnswerStatement(.init(version: UUID(), response: .answer, action: action, draft: goodDraft), for: form)
        XCTAssertTrue(statement.lines.contains("Key material sprites · 2 KB · stays on this Mac"))
    }

    func testSettleFileAndReceiveBlockMixingModes() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let form = try makeForm(kind: "file", multiple: true)
            let desk = RequestDesk.of(fixture.client, RequestTarget(form.entry))
            try await desk.install(form, for: scope)
            let writer = NativeDraftSource()
            let copy = AnswerFile(objectID: "obj-1", objectVersion: 1, sha256: digestA, name: "a.png", size: 20)
            let ref = AnswerFile(reference: makeRef(id: "att-1", rev: 1, name: "b.key", digest: digestB))

            let note1 = try desk.beginFiles("support", from: writer.next(), filesSeen: 0)
            desk.draft.receive(.uploaded(copy), note1, beside: false)
            let note2 = try desk.beginFiles("support", from: writer.next(), filesSeen: 1)
            desk.draft.receive(.uploaded(ref), note2, beside: false)
            XCTAssertEqual(desk.draft.files[key], [copy])
            XCTAssertEqual(desk.draft.history.beside[key], [ref])
            XCTAssertThrowsError(try desk.settleFile(0, in: "support", from: writer.next(), filesSeen: 2, use: true)) { err in
                XCTAssertEqual(err as? FileReferenceError, .mixedFileKinds)
            }
            try await desk.flush()
        }
    }

    func testDeskAttachAndRelinkLocalReferenceEndToEnd() async throws {
        try await withDeskLoopback(kind: "file", multiple: true) { desk, writer, seenBodies, _ in
            let signer = makeStubSigner()
            let policy = try XCTUnwrap(desk.fileChoicePolicy(for: "support"))
            XCTAssertTrue(policy.canSendCopy && policy.canKeepOnMac)

            let note = try desk.beginFiles("support", from: writer.next(), filesSeen: 0)
            let chosen = FileChoiceResult(
                url: URL(fileURLWithPath: "/Users/owner/CANARY_DESK_PATH/deploy.pub"), mode: .localReference, kind: .file
            )
            let added = try await desk.attach(chosen, note, signer: signer)
            XCTAssertEqual(added, .added)
            XCTAssertEqual(desk.draft.files[key]?.first?.reference?.revision, 1)
            XCTAssertEqual(desk.projection.fields[key]?.files.first?.isReference, true)
            XCTAssertEqual(desk.fileChoicePolicy(for: "support")?.canSendCopy, false)

            let relinked = try await desk.relink(
                .init(fileIndex: 0, field: "support", targetURL: URL(fileURLWithPath: "/Users/owner/CANARY_DESK_PATH/moved.pub"),
                      source: writer.next(), filesSeen: 1),
                signer: signer
            )
            XCTAssertEqual(relinked.revision, 2)
            XCTAssertEqual(desk.draft.files[key]?.first?.reference?.revision, 2)
            XCTAssertEqual(desk.draft.files[key]?.first?.sha256, digestB)
            for wireBody in seenBodies.withLock({ $0 }) {
                XCTAssertFalse(wireBody.contains("CANARY_DESK_PATH"))
                XCTAssertFalse(wireBody.contains("/Users/owner"))
            }
        }
    }

    func testFormChangePreservesLocalReferenceChoiceAndNeverUploadsCopy() async throws {
        try await assertFormChangeKeepsLocalReference(kind: "file", multiple: true, entryKind: .file, name: "private.key")
        try await assertFormChangeKeepsLocalReference(kind: "directory", multiple: false, entryKind: .directory, name: "assets")
    }

    private func assertFormChangeKeepsLocalReference(
        kind: String, multiple: Bool, entryKind: LocalReferenceKind, name: String
    ) async throws {
        try await withDeskLoopback(kind: kind, multiple: multiple) { desk, writer, seenBodies, formBox in
            let signerCalls = OSAllocatedUnfairLock<Int>(initialState: 0)
            let signer = LocalStubSigner { [localRef, digestA, sig] input in
                signerCalls.withLock { $0 += 1 }
                let meta = ProofFileMetadata(
                    localRef: localRef, kind: input.target.kind, name: name, size: 512, sha256: digestA
                )
                return SignedMachineProof(
                    file: meta,
                    machineProof: .init(machine: input.binding.machine, expiresAt: Int64(Date().timeIntervalSince1970) + 45, signature: sig)
                )
            }
            let panel = try desk.beginFiles("support", from: writer.next(), filesSeen: 0)
            let scope = try XCTUnwrap(desk.installation)
            formBox.withLock { $0.form = 8 }
            let newer = try makeForm(kind: kind, multiple: multiple, formRev: 8)
            try await desk.install(newer, for: scope)
            let choice = FileChoiceResult(url: URL(fileURLWithPath: "/Users/owner/\(name)"), mode: .localReference, kind: entryKind)
            let outcome = try await desk.attach(choice, panel, signer: signer)
            XCTAssertEqual(outcome, .earlierForm)
            XCTAssertEqual(desk.earlierPanels[panel.id]?.choice.mode, .localReference)
            try await desk.accept(newer)
            try await desk.useEarlier(panel.id, desk.version)
            XCTAssertEqual(signerCalls.withLock { $0 }, 1)
            XCTAssertEqual(desk.draft.files[key]?.first?.reference?.kind, entryKind)
            XCTAssertNil(desk.earlierPanels[panel.id])
            for wireBody in seenBodies.withLock({ $0 }) {
                XCTAssertFalse(wireBody.contains("object_refs"))
                XCTAssertFalse(wireBody.contains("/Users/owner"))
            }
        }
    }

    private func withDeskLoopback(
        kind: String, multiple: Bool,
        body: (RequestDesk, NativeDraftSource, OSAllocatedUnfairLock<[String]>, OSAllocatedUnfairLock<DeskFormSpec>) async throws -> Void
    ) async throws {
        let (server, client, stream, seenBodies, formBox) = try await openDeskLoopback(kind: kind, multiple: multiple)
        defer { stream.cancel(); Task { await client.close() }; server.close() }
        let desk = RequestDesk.of(client, RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID))
        try await desk.open()
        try await body(desk, NativeDraftSource(), seenBodies, formBox)
    }

    func testAcceptNewFormDoesNotCarryStaleFormRevisionLocalReferences() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let form7 = try makeForm(kind: "file", multiple: true, formRev: 7)
            let form8 = try makeForm(kind: "file", multiple: true, formRev: 8)
            let desk = RequestDesk.of(fixture.client, RequestTarget(form7.entry))
            try await desk.install(form7, for: scope)
            let copy = AnswerFile(objectID: "obj-1", objectVersion: 1, sha256: digestA, name: "copy.png", size: 20)
            let ref = AnswerFile(reference: makeRef(id: "att-1", rev: 1, name: "local.key", digest: digestB))
            desk.draft.files[key] = [ref]
            desk.draft.history.beside[key] = [copy]
            desk.edited()
            try await desk.install(form8, for: scope)
            try await desk.accept(form8)
            XCTAssertNil(desk.draft.files[key])
            XCTAssertEqual(desk.draft.history.beside[key], [copy])
            try await desk.flush()
        }
    }

    func testEitherQuestionAllowsRegularFileReferenceAndRefusesDirectory() throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let form = try makeForm(kind: "either", multiple: false)
        let fileRef = AnswerFile(reference: makeRef(id: "att-1", rev: 1, kind: .file, name: "spec.txt", digest: digestA))
        let dirRef = AnswerFile(reference: makeRef(id: "dir-1", rev: 1, kind: .directory, name: "sprites", digest: digestC))

        let validDraft = RequestDraft(
            text: ["notes".opaqueID: "ok"], selections: ["check".opaqueID: ["passed".opaqueID]], files: [key: [fileRef]]
        )
        XCTAssertNoThrow(try form.action(.answer, draft: validDraft, inspected: [], client: fixture.client))

        let invalidDraft = RequestDraft(
            text: ["notes".opaqueID: "ok"], selections: ["check".opaqueID: ["passed".opaqueID]], files: [key: [dirRef]]
        )
        XCTAssertThrowsError(try form.action(.answer, draft: invalidDraft, inspected: [], client: fixture.client)) { error in
            XCTAssertEqual(error as? FileReferenceError, .unsupportedKind)
        }
    }
}

extension AnswerLocalReferenceTests {
    private func makeStubSigner() -> LocalStubSigner {
        LocalStubSigner { [localRef, digestA, digestB, sig] input in
            let isRelink = input.context.relink != nil
            let meta = ProofFileMetadata(
                localRef: localRef, kind: input.target.kind, name: isRelink ? "moved.pub" : "deploy.pub",
                size: 2048, sha256: isRelink ? digestB : digestA
            )
            let exp = Int64(Date().timeIntervalSince1970) + 45
            return SignedMachineProof(file: meta, machineProof: .init(machine: input.binding.machine, expiresAt: exp, signature: sig))
        }
    }

    private struct DeskFormSpec: Sendable {
        var form: Int
        var kind: String
        var multiple: Bool
    }

    private func openDeskLoopback(kind: String = "file", multiple: Bool = true) async throws -> (
        LoopbackHTTPS, ChecklistClient, Task<Void, any Error>, OSAllocatedUnfairLock<[String]>, OSAllocatedUnfairLock<DeskFormSpec>
    ) {
        let server = try LoopbackHTTPS()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let client = server.client(storage: MemoryVault(), device: device)
        let seenBodies = OSAllocatedUnfairLock<[String]>(initialState: [])
        let revBox = OSAllocatedUnfairLock<Int64>(initialState: 1)
        let formBox = OSAllocatedUnfairLock<DeskFormSpec>(initialState: .init(form: 7, kind: kind, multiple: multiple))
        registerDeskRoutes(server: server, service: service, bodies: seenBodies, revBox: revBox, formBox: formBox)
        _ = try await client.probe()
        device.permit(10)
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        let statuses = Record<StreamStatus>()
        let stream = Task { try await client.watch(apply: { _, _, _ in }, status: { _ = statuses.add($0) }) }
        let limit = ContinuousClock.now + .seconds(5)
        while !statuses.values.contains(.current) && ContinuousClock.now < limit {
            try await Task.sleep(for: .milliseconds(15))
        }
        return (server, client, stream, seenBodies, formBox)
    }

    private func registerDeskRoutes(
        server: LoopbackHTTPS, service: ScriptedService,
        bodies: OSAllocatedUnfairLock<[String]>, revBox: OSAllocatedUnfairLock<Int64>,
        formBox: OSAllocatedUnfairLock<DeskFormSpec>
    ) {
        let rootRef = self.rootRef, digestA = self.digestA
        service.install(on: server) { req, reply in
            if Self.handleDeskRead(req, reply: reply, rootRef: rootRef, digestA: digestA, formBox: formBox) { return true }
            return Self.handleDeskSave(req, reply: reply, service: service,
                                       state: (rootRef, bodies, revBox))
        }
    }

    nonisolated private static func handleDeskRead(
        _ req: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, rootRef: String, digestA: String,
        formBox: OSAllocatedUnfairLock<DeskFormSpec>
    ) -> Bool {
        if req.method == "POST", req.path == "/v1/command-admissions" {
            reply.json(["command_id": UUID().uuidString.lowercased(), "command_admission": "v1." + ScriptedService.randomSecret()],
                       headers: ["Cache-Control": "no-store"])
            return true
        }
        guard req.method == "GET" else { return false }
        switch req.path {
        case "/v1/projects/p/requests/request-1":
            let spec = formBox.withLock { $0 }
            var row = requestRow(form: spec.form, withReview: false)
            row["file_requests"] = [["id": "support", "kind": spec.kind, "prompt": "Key material", "multiple": spec.multiple]]
            OwnerFixture.respond(reply, data: ["request": row])
            return true
        case "/v1/projects/p/tickets/t":
            OwnerFixture.respond(reply, data: ["task": ["id": "t", "project_id": "p", "revision": 4]])
            return true
        case "/v1/projects/p/settings":
            OwnerFixture.respond(reply, data: ["id": "p", "workspace_binding": [
                "revision": 3, "label": "Mac Workspace", "machine_id": "machine-1",
                "machine_generation": 2, "machine_grant_generation": 1, "root_ref": rootRef, "root_fingerprint": digestA,
            ]])
            return true
        default: return false
        }
    }

    nonisolated private static func handleDeskSave(
        _ req: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService,
        state: (rootRef: String, bodies: OSAllocatedUnfairLock<[String]>, revBox: OSAllocatedUnfairLock<Int64>)
    ) -> Bool {
        guard req.method == "POST", req.path == "/v1/commands/attachment_reference_save",
              let decoded = try? JSONDecoder().decode(WatchValue.self, from: req.body) else { return false }
        state.bodies.withLock { $0.append(String(decoding: req.body, as: UTF8.self)) }
        let file = decoded["file"]
        let isRelink = decoded["attachment_id"].string != nil
        let nextRev = state.revBox.withLock { current -> Int64 in
            current = isRelink ? current + 1 : 1
            return current
        }
        let payload: [String: Any] = [
            "id": decoded["attachment_id"].string ?? "att-desk-1",
            "project_id": "p", "task_id": "t", "revision": nextRev,
            "mode": "external_reference", "workspace_revision": 3,
            "machine_id": "machine-1", "root_ref": state.rootRef,
            "name": file["name"].string ?? "", "size": file["size"].integer ?? 0,
            "sha256": file["sha256"].string ?? "", "kind": file["kind"].string ?? "file",
            "local_ref": file["local_ref"].string ?? "",
        ]
        OwnerFixture.accept(req, using: service, reply, data: payload)
        return true
    }
}
