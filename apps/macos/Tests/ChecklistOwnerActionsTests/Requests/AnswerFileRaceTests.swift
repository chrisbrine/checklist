import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

@MainActor
final class AnswerFileRaceTests: XCTestCase {
    private let key = "support".opaqueID
    private let a = AnswerFile(objectID: "a", objectVersion: 1, sha256: fixtureDigest, name: "one", size: 20)
    private let b = AnswerFile(objectID: "b", objectVersion: 1, sha256: fixtureDigest, name: "two", size: 20)

    private func form(_ revision: Int = 7) throws -> OwnerRequest {
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        var row = requestRow(form: revision, withReview: false)
        row["file_requests"] = [["id": "support", "kind": "file", "prompt": "Drawing", "multiple": true]]
        return try OwnerRequest(entry: entry, request: wire(row), review: .null)
    }

    private func withPanel(_ work: (RequestDesk, OwnerRequest, InstallationScope, NativeDraftSource) async throws -> Void) async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let request = try form()
            let desk = RequestDesk.of(fixture.client, RequestTarget(request.entry))
            try await desk.install(request, for: scope)
            try await work(desk, request, scope, NativeDraftSource())
        }
    }

    func testPanelNotesTwoRapidAdditionsAndRemovals() async throws {
        try await withPanel { desk, request, _, writer in
            let note = try desk.beginFiles("support", from: writer.next(), filesSeen: 0)
            let next = try desk.beginFiles("support", from: writer.next(), filesSeen: 0)
            let question = try XCTUnwrap(request.fileQuestions.first)
            XCTAssertEqual(desk.draft.place(note, question), .added)
            desk.draft.receive(.uploaded(a), note, beside: false)
            XCTAssertEqual(desk.draft.place(next, question), .added)
            desk.draft.receive(.uploaded(b), next, beside: false)
            let other = NativeDraftSource()
            XCTAssertThrowsError(try desk.remove(0, in: "support", from: other.next(), filesSeen: 0))
            try desk.remove(0, in: "support", from: writer.next(), filesSeen: 0)
            try desk.remove(0, in: "support", from: writer.next(), filesSeen: 0)
            XCTAssertNil(desk.draft.files[key])
            XCTAssertThrowsError(try desk.remove(0, in: "support", from: writer.next(), filesSeen: 0))
            try await desk.flush()
        }
    }

    func testInterleavingDuringUploadAndAfterRestoringPendingReceipt() throws {
        let request = try form()
        let question = try XCTUnwrap(request.fileQuestions.first)
        let first = DraftSource(view: UUID(), sequence: 1)
        let file = FileNote(source: first, scope: request.draftScope, field: key, seen: 0, id: UUID())
        let other = FileNote(source: .init(view: UUID(), sequence: 1), scope: request.draftScope,
                             field: key, seen: 0, id: UUID())
        var draft = RequestDraft()
        draft.receive(.pending(.init(id: "receipt", questionID: "support", file: a)), file, beside: false)
        draft.receive(.uploaded(b), other, beside: false)
        var restored = try JSONDecoder().decode(RequestDraft.self, from: JSONEncoder().encode(draft))
        let pending = try XCTUnwrap(restored.pendingFiles.first?.note)
        XCTAssertEqual(pending, file)
        XCTAssertEqual(restored.place(pending, question), .beside)
        restored.receive(.uploaded(a), pending, beside: true)
        XCTAssertEqual(restored.files[key], [b])
        XCTAssertEqual(restored.history.beside[key], [a])
        XCTAssertTrue(restored.pendingFiles.isEmpty)
    }

    func testFormChangeKeepsOldFileAndOffersItAgainOnlyByExplicitChoice() async throws {
        try await withPanel { desk, request, scope, writer in
            let panel = try desk.beginFiles("support", from: writer.next(), filesSeen: 0)
            desk.draft.receive(.uploaded(a), panel, beside: false)
            desk.edited()
            let next = try form(8)
            try await desk.install(next, for: scope)
            let place = try await desk.attach(URL(fileURLWithPath: "/synthetic/drawing.png"), panel)
            XCTAssertEqual(place, .earlierForm)
            XCTAssertEqual(desk.earlierPanels[panel.id]?.choice.url.lastPathComponent, "drawing.png")
            try await desk.accept(next)
            XCTAssertNil(desk.draft.files[key])
            XCTAssertEqual(desk.draft.history.beside[key], [a])
            let projection = try XCTUnwrap(desk.projection.fields[key])
            XCTAssertEqual(projection.beside.first?.name, "one")
            XCTAssertEqual(projection.beside.first?.size, 20)
            let data = try await desk.client.draft(for: request.draftScope)
            XCTAssertEqual(try JSONDecoder().decode(RequestDraft.self, from: XCTUnwrap(data)).files[key], [a])
            desk.resolveFile(0, field: key, use: true, version: UUID())
            XCTAssertNil(desk.draft.files[key])
            try desk.settleFile(0, in: key.rawValue, from: writer.next(), filesSeen: projection.filesSeen, use: true)
            XCTAssertEqual(desk.draft.files[key], [a])
            try await desk.flush()
        }
    }

    func testReceiptClearsOnlyPinnedVersionsAndKeepsPendingUploads() throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let request = try form()
        let source = NativeDraftSource()
        var draft = RequestDraft(text: ["notes".opaqueID: "before"], files: [key: [a]], explanation: "reason")
        let action = try request.action(.partial, draft: draft, inspected: [], client: fixture.client)
        let sent = SentFields(.init(version: UUID(), response: .partial, action: action, draft: draft))
        draft.history.fields["notes".opaqueID, default: DraftClock()].tick(source.next())
        draft.text["notes".opaqueID] = "after"
        draft.pendingFiles.append(.init(id: "wait", questionID: "support", file: b))
        sent.clear(&draft)
        XCTAssertEqual(draft.text["notes".opaqueID], "after")
        XCTAssertEqual(draft.explanation, "")
        XCTAssertNil(draft.files[key])
        XCTAssertEqual(draft.pendingFiles.count, 1)
    }
}
