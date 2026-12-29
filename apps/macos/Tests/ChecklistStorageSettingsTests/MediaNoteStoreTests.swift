import ChecklistTestFixtures
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

/// The unsent notes of a round stand in one record of this Mac's journal.
@MainActor
final class MediaNoteStoreTests: XCTestCase {
    func testAWriteChangesOnlyItsItemAndTheNotesOutliveTheApp() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { _ in
            let round = WatchID("p", "round"), first = try wire(["note": "Unsent note"]), second = try wire(["winner_id": "take-b"])
            let reworked = try wire(["target_id": "target-3", "winner_id": "take-c"])
            // Two ports know nothing of each other, like two versions of the app.
            let port = MediaClientPort(fixture.client, round), other = MediaClientPort(fixture.client, round)
            try await port.save(first, for: "first".opaqueID)
            try await other.save(second, for: "second".opaqueID)
            let combined = try await port.notes()
            XCTAssertEqual(combined, ["first".opaqueID: first, "second".opaqueID: second])
            try await port.save(reworked, for: "second".opaqueID)
            try await other.save(nil, for: "first".opaqueID)
            let reopened = try await fixture.reopen()
            let saved = try await MediaClientPort(reopened, round).notes()
            let anotherRound = try await MediaClientPort(reopened, .init("p", "other-round")).notes()
            let anotherProject = try await MediaClientPort(reopened, .init("q", "round")).notes()
            XCTAssertEqual(saved, ["second".opaqueID: reworked])
            XCTAssertTrue(anotherRound.isEmpty && anotherProject.isEmpty)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            await reopened.close()
        }
    }
}
