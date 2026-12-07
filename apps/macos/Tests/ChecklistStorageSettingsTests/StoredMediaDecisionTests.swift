import XCTest
@testable import ChecklistPreferences
@testable import ChecklistTransport

@MainActor
final class StoredMediaDecisionTests: XCTestCase {
    func testMediaDraftsPersistDistinctItemsAndExactReceiptClearsOnlyItsDraft() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let key = StoredMediaDecisions.Key(installation: scope, round: .init("p", "round"))
            let first = try wire(["target_id": "target-1", "note": "Unsent note"])
            let second = try wire(["target_id": "target-2", "winner_id": "take-b"])
            let reworked = try wire(["target_id": "target-3", "winner_id": "take-c"])
            let client = fixture.client
            let writingFirst = StoredMediaDecisions.queue(client, key: key, item: "first".opaqueID,
                                                           value: first, committed: false)
            let writingSecond = StoredMediaDecisions.queue(client, key: key, item: "second".opaqueID,
                                                            value: second, committed: false)
            let combined = try await StoredMediaDecisions.read(client, key.round)
            XCTAssertEqual(combined, ["first".opaqueID: first, "second".opaqueID: second])
            try await writingFirst.value
            try await writingSecond.value
            try await StoredMediaDecisions.queue(client, key: key, item: "second".opaqueID,
                                                  value: reworked, committed: false).value
            try await StoredMediaDecisions.queue(client, key: key, item: "second".opaqueID,
                                                  value: second, committed: true).value
            try await StoredMediaDecisions.queue(client, key: key, item: "first".opaqueID,
                                                  value: first, committed: true).value
            let reopened = try await fixture.reopen()
            let saved = try await StoredMediaDecisions.read(reopened, key.round)
            let anotherRound = try await StoredMediaDecisions.read(reopened, .init("p", "other-round"))
            let anotherProject = try await StoredMediaDecisions.read(reopened, .init("q", "round"))
            XCTAssertEqual(saved, ["second".opaqueID: reworked])
            XCTAssertTrue(anotherRound.isEmpty)
            XCTAssertTrue(anotherProject.isEmpty)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            await reopened.close()
        }
    }
}
