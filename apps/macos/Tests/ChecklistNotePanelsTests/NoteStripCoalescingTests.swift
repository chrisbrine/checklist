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

    func testReleasingControllerMidDebounceStillFlushesUnsavedDraft() async throws {
        let fixture = try makeFixture()
        try await fixture.withSession { _ in
            var controller: NoteStripController? = NoteStripController(client: fixture.client, saveDebounce: .milliseconds(40))
            await controller?.restoreAndLoad(subject: subject)
            controller?.updateBody("typed right before close")
            controller = nil
            try await Task.sleep(for: .milliseconds(150))
            let restored = try await NoteStripDraft.read(fixture.client, subject: subject)
            XCTAssertEqual(restored?.body, "typed right before close")

            let closing = NoteStripController(client: fixture.client, saveDebounce: .seconds(10))
            await closing.restoreAndLoad(subject: subject)
            closing.updateBody("flushed by didClose")
            closing.didClose()
            await closing.flushDraftSaves()
            let afterClose = try await NoteStripDraft.read(fixture.client, subject: subject)
            XCTAssertEqual(afterClose?.body, "flushed by didClose")
        }
    }

    func testRapidSelectAcrossTicketsDoesNotLeakDraftIntoNextTicket() async throws {
        let fixture = try makeFixture()
        let second = NoteSubject.ticket(WatchID("p", "t2"))
        let third = NoteSubject.ticket(WatchID("p", "t3"))
        try await fixture.withSession { _ in
            var existingT2 = NoteStripDraft()
            existingT2.body = "Saved T2 draft"
            try await existingT2.save(fixture.client, subject: second)

            let controller = NoteStripController(client: fixture.client, saveDebounce: .milliseconds(250))
            await controller.restoreAndLoad(subject: subject)
            controller.updateBody("Draft belonging to T1")
            controller.select(TicketSelectionIntent(project: TicketID("p"), target: .ticket(TicketID("t2")), revision: TicketID("1")))
            XCTAssertEqual(controller.draft.body, "", "Selecting next ticket must immediately clear prior ticket draft")
            controller.select(TicketSelectionIntent(project: TicketID("p"), target: .ticket(TicketID("t3")), revision: TicketID("1")))
            controller.deselect()
            await controller.flushDraftSaves()

            let savedT1 = try await NoteStripDraft.read(fixture.client, subject: subject)
            let savedT2 = try await NoteStripDraft.read(fixture.client, subject: second)
            let savedT3 = try await NoteStripDraft.read(fixture.client, subject: third)
            XCTAssertEqual(savedT1?.body, "Draft belonging to T1")
            XCTAssertEqual(savedT2?.body, "Saved T2 draft", "Rapid select must not overwrite T2's vault slot")
            XCTAssertNil(savedT3, "Rapid select must not write T1's draft into T3")
        }
    }

    private func makeFixture() throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            for id in ["t1", "t2", "t3"] {
                if request.path == "/v1/projects/p/tickets/\(id)" {
                    OwnerFixture.respond(reply, data: ["task": ["id": id, "project_id": "p", "key": "CL-\(id)", "title": "Coalesce"]])
                    return true
                }
                if request.path == "/v1/projects/p/tickets/\(id)/context" {
                    OwnerFixture.respond(reply, data: ["owner_note_destination": [
                        "project_id": "p", "task_id": id, "writable": true, "token": "dest-\(id)",
                        "recipients": [["session_id": "sess-1", "authorization_generation": "1", "display": "Worker", "role": "holder"]],
                    ]])
                    return true
                }
            }
            return false
        }
    }
}
