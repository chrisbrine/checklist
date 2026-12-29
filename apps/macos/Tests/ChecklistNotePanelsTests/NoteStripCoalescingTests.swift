import ChecklistNotePanels
import ChecklistTicketIntents
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

@MainActor
final class NoteStripCoalescingTests: XCTestCase {
    private let subject = NoteSubject.ticket(WatchID("p", "t1"))

    func testRapidKeystrokesCoalesceInOrderAndFinalDraftWins() async throws {
        let fixture = try makeFixture()
        try await fixture.withSession { _ in
            let controller = NoteStripController(client: fixture.client, saveDebounce: .milliseconds(30))
            await controller.restoreAndLoad(subject: subject)
            for index in 1...40 {
                controller.updateBody("draft-\(index)")
            }
            await controller.flushDraftSaves()
            XCTAssertNil(controller.draftSaveIssue)
            let restored = try await NoteStripDraft.read(fixture.client, subject: subject)
            XCTAssertEqual(restored?.body, "draft-40")
        }
    }

    func testDraftSaveFailureSurfacesDraftSaveIssueAndClearsOnRecovery() async throws {
        let fixture = try makeFixture()
        try await fixture.withSession { _ in
            for n in 0..<32 {
                try await fixture.client.saveDraft(Data([1]), target: DraftScope(projectID: "p", form: "fill-\(n)"))
            }
            let controller = NoteStripController(client: fixture.client, saveDebounce: .zero)
            await controller.restoreAndLoad(subject: subject)
            controller.updateBody("cannot fit yet")
            await controller.flushDraftSaves()
            XCTAssertNotNil(controller.draftSaveIssue, "Draft save failure must surface in UI")

            try await fixture.client.updateDraft(DraftScope(projectID: "p", form: "fill-0")) { _ in nil }
            try await controller.persistDraft()
            XCTAssertNil(controller.draftSaveIssue)
            let saved = try await NoteStripDraft.read(fixture.client, subject: subject)
            XCTAssertEqual(saved?.body, "cannot fit yet")
        }
    }

    private func makeFixture() throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            if request.path == "/v1/projects/p/tickets/t1" {
                OwnerFixture.respond(reply, data: ["task": ["id": "t1", "project_id": "p", "key": "CL-1", "title": "Coalesce"]])
                return true
            }
            if request.path == "/v1/projects/p/tickets/t1/context" {
                OwnerFixture.respond(reply, data: ["owner_note_destination": [
                    "project_id": "p", "task_id": "t1", "writable": true, "token": "dest-1",
                    "recipients": [["session_id": "sess-1", "authorization_generation": "1", "display": "Worker", "role": "holder"]],
                ]])
                return true
            }
            return false
        }
    }
}
