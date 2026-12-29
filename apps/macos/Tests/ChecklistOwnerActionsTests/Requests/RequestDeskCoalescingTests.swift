import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

@MainActor
final class RequestDeskCoalescingTests: XCTestCase {
    private let target = RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID)

    func testRapidEditsCoalesceAndCloseClientClearsDirtyDesks() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/projects/p/requests/request-1" else { return false }
            OwnerFixture.respond(reply, data: ["request": requestRow(withReview: false)])
            return true
        }
        try await fixture.withSession { _ in
            let desk = RequestDesk.of(fixture.client, target)
            try await desk.open()
            let view = UUID()
            for index in 1...25 {
                _ = desk.edit("notes", .string("edit-\(index)"), from: .init(view: view, sequence: index), seen: 0)
            }
            XCTAssertEqual(desk.state, .held)
            XCTAssertTrue(RequestDesk.dirty.values.contains { $0 === desk })
            try await desk.flush()
            XCTAssertEqual(desk.state, .saved)
            let form = try XCTUnwrap(desk.request)
            let saved = try await fixture.client.draft(for: form.draftScope)
            let restored = try JSONDecoder().decode(RequestDraft.self, from: XCTUnwrap(saved))
            XCTAssertEqual(restored.text["notes".opaqueID], "edit-25")

            _ = desk.edit("notes", .string("unsaved-before-close"), from: .init(view: view, sequence: 26), seen: 0)
            XCTAssertTrue(RequestDesk.dirty.values.contains { $0 === desk })
            await fixture.client.close()
            RequestDesk.closeClient(fixture.client)
            XCTAssertFalse(RequestDesk.dirty.values.contains { $0 === desk })
        }
    }
}
