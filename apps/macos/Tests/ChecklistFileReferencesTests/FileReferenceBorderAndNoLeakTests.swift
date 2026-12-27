@testable import ChecklistFileReferences
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistOwner
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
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
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/projects/p/requests/request-1" else { return false }
            var row = requestRow(form: 7, withReview: false)
            row["file_requests"] = [["id": "support", "kind": "file", "prompt": "Key file", "required": true]]
            OwnerFixture.respond(reply, data: ["request": row])
            return true
        }
        let suite = "org.checklist.test.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        try await fixture.withSession { _ in
            let bridge = NeedsYouBridge(
                fixture.client, visit: NeedsYouVisit(window: nil, defaults: defaults),
                links: .init(ticket: { _ in }, project: { _ in }, sheet: { _ in })
            )
            let req = NeedsYouRequest(project: .init("p"), id: .init("request-1"))
            bridge.keep([req.project])
            try await bridge.select(req, at: .init(revision: "11", form: "7"))
            let ref = SavedLocalReference(
                attachmentID: "att-web-99", revision: 2, workspaceRevision: 3,
                file: ProofFileMetadata(localRef: localRef, kind: .file, name: "deploy.pub", size: 1024, sha256: digest)
            )
            let desk = try XCTUnwrap(bridge.session?.desk)
            desk.draft.files["support".opaqueID] = [AnswerFile(reference: ref)]
            let webJSON = bridge.draft
            XCTAssertTrue(webJSON.contains("deploy.pub"))
            XCTAssertTrue(webJSON.contains("1024"))
            for forbidden in ["/Users/", "/workspaces/", localRef, "att-web-99", "reference_refs", "root_ref", "machine_id"] {
                XCTAssertFalse(webJSON.contains(forbidden), "Web draft must never expose \(forbidden)")
            }
        }
    }
}
