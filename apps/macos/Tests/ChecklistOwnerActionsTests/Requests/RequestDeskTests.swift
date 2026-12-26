import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
@testable import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class RequestDeskTests: XCTestCase {
    private let target = RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID)

    private func fixture() throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/projects/p/requests/request-1" else { return false }
            OwnerFixture.respond(reply, data: ["request": requestRow(withReview: false)])
            return true
        }
    }

    func testSharedAndNativeViewsUseOneWriterAndRetainBothTexts() async throws {
        let fixture = try fixture()
        try await fixture.withSession { _ in
            let desk = RequestDesk.of(fixture.client, target)
            try await desk.open()
            let form = try XCTUnwrap(desk.request)
            let native = RequestDesk.of(fixture.client, RequestTarget(form.entry))
            XCTAssertTrue(native === desk)
            let a = UUID(), b = UUID()
            for index in 1...8 {
                let edit = desk.edit("notes", .string("key \(index)"), from: .init(view: a, sequence: index), seen: 0)
                XCTAssertTrue(edit.accepted)
                XCTAssertFalse(edit.conflict)
                XCTAssertEqual(edit.version, index)
            }
            XCTAssertFalse(native.edit("notes", .string("late"), from: .init(view: a, sequence: 2), seen: 0).accepted)
            for index in 1...3 {
                let edit = native.edit("notes", .string("other \(index)"), from: .init(view: b, sequence: index), seen: 0)
                XCTAssertTrue(edit.conflict)
            }
            XCTAssertEqual(desk.draft.text["notes".opaqueID], "key 8")
            XCTAssertEqual(desk.projection.fields["notes".opaqueID]?.second, "other 3")
            XCTAssertThrowsError(try desk.plan(.snooze))
            try await desk.flush()
            let saved = try await fixture.client.draft(for: form.draftScope)
            let restored = try JSONDecoder().decode(RequestDraft.self, from: XCTUnwrap(saved))
            XCTAssertEqual(restored, desk.draft)
            XCTAssertEqual(desk.state, .saved)
            desk.resolve("notes", seen: 11, useSecond: true)
            XCTAssertEqual(desk.draft.text["notes".opaqueID], "other 3")
            XCTAssertFalse(desk.projection.conflict)
            try await desk.flush()
        }
    }

    func testReadByIDIncludesClosedAndSnoozedAndRejectsAnotherProject() async throws {
        let fixture = try fixture()
        try await fixture.withSession { _ in
            let request = try await target.read(fixture.client)
            XCTAssertEqual(request.entry.id.id, "request-1")
            var row = request.record.fields
            row["owner_snoozed"] = .boolean(true)
            XCTAssertEqual(try target.entry(.object(row)).status, .snoozed)
            for closed in ["answered", "canceled"] {
                row["state"] = .string(closed)
                XCTAssertEqual(try target.entry(.object(row)).status, .answered)
            }
            XCTAssertTrue(fixture.requests("/v1/workspace").isEmpty)
            let link = try XCTUnwrap(OwnerInboxTarget(project: "p", request: "request-1", review: "was"))
            XCTAssertEqual(link.requestTarget?.review, "was".opaqueID)
            XCTAssertNil(OwnerInboxTarget(project: "p", kind: "review", id: "was")?.requestTarget)
        }
    }

    func testFullStoreRefusesFirstNewDraftWithoutLosingAnEdit() async throws {
        let fixture = try fixture()
        try await fixture.withSession { _ in
            for n in 0..<32 {
                try await fixture.client.saveDraft(Data([1]), target: DraftScope(projectID: "p", form: "form-\(n)"))
            }
            let desk = RequestDesk.of(fixture.client, target)
            try await desk.open()
            let edit = desk.edit("notes", .string("stays"), from: .init(view: UUID(), sequence: 1), seen: 0)
            XCTAssertEqual(edit.state, .unsaved)
            XCTAssertTrue(desk.problem?.contains("Not saved") == true)
            XCTAssertEqual(desk.draft.text["notes".opaqueID], "stays")
            try await fixture.client.updateDraft(.init(projectID: "p", form: "form-1")) { _ in nil }
            try await desk.flush()
            XCTAssertEqual(desk.state, .saved)
            XCTAssertNil(desk.problem)
        }
    }

    func testDraftClockRejectsInterveningWriterEvenAfterReturningToFirstView() {
        let a = DraftSource(view: UUID(), sequence: 1)
        let b = DraftSource(view: UUID(), sequence: 1)
        var clock = DraftClock()
        clock.tick(a)
        clock.tick(a)
        XCTAssertTrue(clock.permits(a, 0))
        XCTAssertFalse(clock.permits(b, 0))
        XCTAssertTrue(clock.permits(b, 2))
        clock.tick(b)
        clock.tick(a)
        XCTAssertFalse(clock.permits(a, 2))
        XCTAssertTrue(clock.permits(a, 3))
        XCTAssertFalse(clock.permits(a, 5))
    }
}
