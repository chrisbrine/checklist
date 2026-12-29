import ChecklistTestFixtures
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTransport
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
@MainActor
final class WatchBackupEventsTests: XCTestCase {
    func testRedactedBackupEventRefreshesStorageWithoutReloadingTickets() async throws {
        let fixture = try WatchFixture { request, reply, _ in
            guard request.path == "/v1/tickets" else { return false }
            reply.json(WatchFixture.page(tasks: [WatchFixture.record("t", "p", "active")]))
            return true
        }
        defer { fixture.server.close() }
        let watcher = WatchModel()
        let watch = try await fixture.start(watcher)
        defer { watch.cancel() }
        let stream = try XCTUnwrap(fixture.streams.values.first)
        let firstStorage = watcher.storageInvalidationID
        let firstTickets = watcher.invalidationID
        let reads = fixture.server.requests.filter { $0.path == "/v1/tickets" }.count
        stream.write(ActivityFrame.change("storage-event", cursor: "new-storage", project: nil,
                                          entity: nil, kind: "backup_attention_changed"))
        try await waitForWatch { watcher.storageInvalidationID != firstStorage }
        XCTAssertEqual(watcher.invalidationID, firstTickets)
        XCTAssertEqual(fixture.server.requests.filter { $0.path == "/v1/tickets" }.count, reads)
        XCTAssertEqual(fixture.streams.values.count, 1)
    }
}
