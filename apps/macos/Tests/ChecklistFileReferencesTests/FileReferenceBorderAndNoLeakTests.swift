@testable import ChecklistFileReferences
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistOwner
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
import os
import XCTest

@MainActor
final class FileReferenceBorderAndNoLeakTests: XCTestCase {
    private let digest = String(repeating: "d", count: 64)
    private let localRef = "00000000-0000-4000-8000-000000000033"

    func testChecklistFileReferencesImportsZeroWebOrSharedPageModules() throws {
        let root = URL(filePath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Sources/ChecklistFileReferences")
        let files = try FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "swift" }
        XCTAssertFalse(files.isEmpty)
        let forbidden: Set<String> = ["WebKit", "ChecklistSharedWeb", "ChecklistSharedNeedsYou"]
        for file in files {
            let text = try String(contentsOf: file, encoding: .utf8)
            for mod in forbidden {
                XCTAssertFalse(text.contains("import \(mod)"), "\(file.lastPathComponent) must not import \(mod)")
            }
        }
    }

    func testSavedReferenceCarriesZeroHostPathIntoDraftStatementVerificationOrWebDraft() throws {
        let ref = SavedLocalReference(
            attachmentID: "att-99", revision: 2, workspaceRevision: 3,
            file: ProofFileMetadata(localRef: localRef, kind: .file, name: "deploy.pub", size: 1024, sha256: digest)
        )
        let file = AnswerFile(reference: ref)
        var draft = RequestDraft()
        draft.files["support".opaqueID] = [file]

        let encodedDraft = String(decoding: try JSONEncoder().encode(draft), as: UTF8.self)
        XCTAssertFalse(encodedDraft.contains("/Users/"))
        XCTAssertFalse(encodedDraft.contains("/workspaces/"))

        var row = requestRow(withReview: false)
        row["file_requests"] = [["id": "support", "kind": "file", "prompt": "Key file", "required": true]]
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        let form = try OwnerRequest(entry: entry, request: wire(row), review: .null)
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        draft.text["notes".opaqueID] = "Checked"
        draft.selections["check".opaqueID] = ["passed".opaqueID]

        let action = try form.action(.answer, draft: draft, inspected: [], client: fixture.client)
        let plan = AnswerPlan(version: UUID(), response: .answer, action: action, draft: draft)
        let statement = try AnswerStatement(plan, for: form)
        XCTAssertTrue(statement.lines.contains("Key file deploy.pub · 1 KB · stays on this Mac"))

        let verification = form.verification(draft)
        XCTAssertTrue(verification.contains("deploy.pub"))
        XCTAssertTrue(verification.contains(digest))
        XCTAssertFalse(verification.contains("/Users/"))
        XCTAssertFalse(verification.contains(localRef))
    }

    func testBridgeDraftPayloadExposesOnlyNameAndSizeToWebPage() async throws {
        try await withBridge(fileKind: "file", fieldID: "support", prompt: "Key file") { bridge in
            let ref = SavedLocalReference(
                attachmentID: "att-web-99", revision: 2, workspaceRevision: 3,
                file: ProofFileMetadata(localRef: localRef, kind: .file, name: "deploy.pub", size: 1024, sha256: digest)
            )
            let desk = try XCTUnwrap(bridge.session?.desk)
            desk.draft.files["support".opaqueID] = [AnswerFile(reference: ref)]
            let webJSON = bridge.draft
            XCTAssertTrue(webJSON.contains("deploy.pub"))
            XCTAssertTrue(webJSON.contains("1024"))
            XCTAssertTrue(webJSON.contains("\"local\":true"))
            XCTAssertTrue(webJSON.contains("\"kind\":\"file\""))
            for forbidden in ["/Users/", "/workspaces/", localRef, "att-web-99", "reference_refs", "root_ref", "machine_id"] {
                XCTAssertFalse(webJSON.contains(forbidden), "Web draft must never expose \(forbidden)")
            }
        }
    }

    func testBridgeChoosesFolderAndRelinksViaNeedsYouFileAction() async throws {
        try await withBridge(fileKind: "directory", fieldID: "folder", prompt: "Sprites folder") { bridge in
            let sig = Data(repeating: 6, count: 64).base64EncodedString()
                .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
            bridge.fileProofSigner = BridgeStubSigner(localRef: localRef, digest: digest, sig: sig)
            bridge.pickChoice = { policy, _ in
                XCTAssertTrue(policy.choosesDirectoriesOnly)
                return FileChoiceResult(url: URL(fileURLWithPath: "/Users/owner/CANARY_DIR/sprites"), mode: .localReference, kind: .directory)
            }
            bridge.pickRelink = { name, kind, _ in
                XCTAssertEqual(name, "sprites")
                XCTAssertEqual(kind, .directory)
                return URL(fileURLWithPath: "/Users/owner/CANARY_DIR/sprites-v2")
            }
            let view = UUID()
            try bridge.file(.choose(nil), field: "folder", from: .init(view: view, sequence: 1), seen: 0)
            let desk = try XCTUnwrap(bridge.session?.desk)
            try await waitUntil { desk.draft.files["folder".opaqueID]?.first?.reference?.revision == 1 }
            XCTAssertTrue(bridge.draft.contains("\"kind\":\"directory\""))
            XCTAssertFalse(bridge.draft.contains("CANARY_DIR"))
            try bridge.file(.relink(0), field: "folder", from: .init(view: view, sequence: 2), seen: 1)
            try await waitUntil { desk.draft.files["folder".opaqueID]?.first?.reference?.revision == 2 }
            XCTAssertEqual(desk.draft.files["folder".opaqueID]?.first?.name, "sprites-v2")
            XCTAssertFalse(bridge.draft.contains("CANARY_DIR"))
        }
    }

    private func withBridge(
        fileKind: String, fieldID: String, prompt: String,
        body: (NeedsYouBridge) async throws -> Void
    ) async throws {
        let rootRef = "00000000-0000-4000-8000-000000000051", revBox = OSAllocatedUnfairLock<Int64>(initialState: 0)
        let digest = self.digest
        let server = try LoopbackHTTPS(), device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let client = server.client(storage: MemoryVault(), device: device)
        service.install(on: server) { request, reply in
            Self.handleBridgeRoute(request, reply: reply, service: service,
                                   spec: (fieldID, fileKind, prompt, rootRef, digest), revBox: revBox)
        }
        _ = try await client.probe()
        device.permit(10)
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        let phases = Record<StreamStatus>()
        let stream = Task { try await client.watch(apply: { _, _, _ in }, status: { _ = phases.add($0) }) }
        defer { stream.cancel(); Task { await client.close() }; server.close() }
        try await waitUntil { phases.values.contains(.current) }
        let suite = "org.checklist.test.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let bridge = NeedsYouBridge(
            client, visit: NeedsYouVisit(window: nil, defaults: defaults),
            links: .init(ticket: { _ in }, project: { _ in }, sheet: { _ in })
        )
        let req = NeedsYouRequest(project: .init("p"), id: .init("request-1"))
        bridge.keep([req.project])
        try await bridge.select(req, at: .init(revision: "11", form: "7"))
        try await body(bridge)
    }

    private func waitUntil(_ condition: @escaping @MainActor () -> Bool) async throws {
        let limit = ContinuousClock.now + .seconds(5)
        while !condition() && ContinuousClock.now < limit {
            try await Task.sleep(for: .milliseconds(15))
        }
        XCTAssertTrue(condition())
    }

    nonisolated private static func handleBridgeRoute(
        _ req: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService,
        spec: (id: String, kind: String, prompt: String, rootRef: String, digest: String),
        revBox: OSAllocatedUnfairLock<Int64>
    ) -> Bool {
        if req.method == "POST", req.path == "/v1/command-admissions" {
            let token = "v1." + ScriptedService.randomSecret()
            reply.json(["command_id": UUID().uuidString.lowercased(), "command_admission": token], headers: ["Cache-Control": "no-store"])
            return true
        }
        if req.method == "GET", let payload = bridgeReadPayload(path: req.path, spec: spec) {
            OwnerFixture.respond(reply, data: payload)
            return true
        }
        guard req.method == "POST", req.path == "/v1/commands/attachment_reference_save",
              let decoded = try? JSONDecoder().decode(WatchValue.self, from: req.body) else { return false }
        let file = decoded["file"]
        var committed: [String: Any] = ["id": decoded["attachment_id"].string ?? "att-folder-1", "project_id": "p", "task_id": "t"]
        let rev: Int64 = revBox.withLock { $0 += 1; return $0 }
        committed["revision"] = rev
        committed["mode"] = "external_reference"
        committed["workspace_revision"] = 5
        committed["machine_id"] = "mac-bridge-1"
        committed["root_ref"] = spec.rootRef
        for key in ["name", "sha256", "kind", "local_ref"] { committed[key] = file[key].string ?? "" }
        committed["size"] = file["size"].integer ?? 0
        OwnerFixture.accept(req, using: service, reply, data: committed)
        return true
    }

    nonisolated private static func bridgeReadPayload(
        path: String, spec: (id: String, kind: String, prompt: String, rootRef: String, digest: String)
    ) -> [String: Any]? {
        if path == "/v1/projects/p/requests/request-1" {
            var row = requestRow(form: 7, withReview: false)
            row["file_requests"] = [["id": spec.id, "kind": spec.kind, "prompt": spec.prompt, "required": true]]
            return ["request": row]
        }
        if path == "/v1/projects/p/tickets/t" { return ["task": ["id": "t", "project_id": "p", "revision": 4]] }
        if path == "/v1/projects/p/settings" {
            let binding: [String: Any] = ["revision": 5, "label": "Bridge Folder", "machine_id": "mac-bridge-1",
                                          "machine_generation": 2, "machine_grant_generation": 1,
                                          "root_ref": spec.rootRef, "root_fingerprint": spec.digest]
            return ["id": "p", "workspace_binding": binding]
        }
        return nil
    }

    private struct BridgeStubSigner: FileProofSigning {
        let localRef: String, digest: String, sig: String
        func signReference(_ input: FileProofSignInput) async throws -> SignedMachineProof {
            try input.validate()
            let meta = ProofFileMetadata(
                localRef: localRef, kind: input.target.kind, name: input.target.url.lastPathComponent,
                size: 4096, sha256: digest
            )
            return SignedMachineProof(
                file: meta,
                machineProof: .init(machine: input.binding.machine, expiresAt: Int64(Date().timeIntervalSince1970) + 45, signature: sig)
            )
        }
    }
}
