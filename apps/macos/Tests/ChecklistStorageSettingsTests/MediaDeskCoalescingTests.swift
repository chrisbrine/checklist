import ChecklistTestFixtures
import AVFoundation
import Foundation
import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistPreferences
@testable import ChecklistStyle
@testable import ChecklistTransport

@MainActor
final class MediaDeskCoalescingTests: XCTestCase {
    func testDebouncedMediaDeskCoalescesKeystrokesSurfacesErrorsAndClearsOnClientClose() async throws {
        let spy = CountingMediaDeskPort()
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        let desk = MediaRoundDesk(spy, clientID: ObjectIdentifier(fixture.client), saveDebounce: .milliseconds(35))
        let state = desk.state(try MediaDeskWorld.entry("a"))
        try await desk.load(state)
        for index in 1...30 { desk.typeOwn("edit-\(index)", in: state) }
        await desk.flushSaves()
        XCTAssertLessThanOrEqual(spy.saveCount, 2, "30 rapid edits must coalesce into <=2 debounced writes")
        XCTAssertEqual(spy.lastRow?["note"].string, "edit-30")
        XCTAssertNil(state.unsaved)

        spy.failSaves = true
        desk.typeOwn("will-fail", in: state)
        await desk.flushSaves()
        XCTAssertNotNil(state.unsaved)
        XCTAssertGreaterThan(MediaRoundDesk.unsavedDeskCount, 0)
        MediaRoundDesk.closeClient(fixture.client)
        XCTAssertEqual(MediaRoundDesk.unsavedDeskCount, 0)
        await fixture.client.close()
    }

    func testAlertProjectionFetchesOnlyAffectedCategoryAndReusesETag() async throws {
        let tag = "\"1-\(String(repeating: "a", count: 64))\""
        let workspaceCalls = Record<String?>()
        let ticketCalls = Record<String?>()
        let fixture = try OwnerFixture { request, reply, _ in
            let headers = ["ETag": tag, "Cache-Control": "private, no-cache"]
            if request.path == "/v1/workspace" {
                workspaceCalls.add(request.headers["if-none-match"])
                if request.headers["if-none-match"] == tag { reply.send(304, headers: headers) }
                else { reply.json(["data": ["owner_inbox": ["version": 1, "status": "open", "actionable_count": 0, "has_more": false, "rows": []]]], headers: headers) }
                return true
            }
            if request.path == "/v1/tickets" {
                ticketCalls.add(request.headers["if-none-match"])
                if request.headers["if-none-match"] == tag { reply.send(304, headers: headers) }
                else { reply.json(["data": ["tickets_page": ["tasks": []]]], headers: headers) }
                return true
            }
            return false
        }
        try await fixture.withSession { _ in
            let storage = StorageClient(fixture.client, namespace: UUID())
            _ = try await AlertProjection.fetch(storage, categories: .requests)
            XCTAssertEqual(workspaceCalls.values, [nil])
            XCTAssertTrue(ticketCalls.values.isEmpty, "Request-only category fetch must skip /v1/tickets")
            _ = try await AlertProjection.fetch(storage, categories: .requests)
            XCTAssertEqual(workspaceCalls.values, [nil, tag], "Stable alert namespace must send If-None-Match")

            let inbox = OwnerInboxModel()
            try await inbox.read(using: fixture.client)
            XCTAssertEqual(inbox.count, 0)
            let unrelated = [ResourceInvalidation(id: "e1", projectID: "p", entityID: "t1", entityKind: "task", kind: "updated", revision: 1, occurredAt: nil, delivery: nil)]
            let gen = ReconciliationGeneration(limit: .seconds(5))
            XCTAssertFalse(try inbox.beginReconciliation(bootstrap: false, changes: unrelated, generation: gen))
            let relevant = [ResourceInvalidation(id: "e2", projectID: "p", entityID: "r1", entityKind: "human_request", kind: "created", revision: 1, occurredAt: nil, delivery: nil)]
            XCTAssertTrue(try inbox.beginReconciliation(bootstrap: false, changes: relevant, generation: gen))
        }
    }

    func testMediaPlaybackBudgetForbidsExternalReferencesAndMediaPiecesCachesLinearly() throws {
        let asset = MediaPlaybackBudget.restrictedAsset(url: URL(fileURLWithPath: "/tmp/sample.mov"))
        XCTAssertEqual(asset.referenceRestrictions, .forbidAll)

        let world = MediaDeskWorld()
        let review = try world.review("a")
        let state = MediaCardState(try MediaDeskWorld.entry("a"))
        state.show(review)
        let first = state.pieces(for: review)
        let second = state.pieces(for: review)
        XCTAssertEqual(first.names, second.names)
        XCTAssertEqual(state.choices(for: review).map(\.id), review.choices.map(\.id))
    }

    func testDesktopAlertDirtyTrackerAccumulatesAcrossCancelledFailedAndConcurrentFetches() {
        var tracker = DesktopAlertDirtyTracker()
        let reqSig = DesktopAlertSignal(id: "r1", project: "p", revision: "1", kind: .needsYou, target: .needsYou(project: "p", request: "r1", review: nil))
        let medSig = DesktopAlertSignal(id: "m1", project: "p", revision: "1", kind: .needsYou, target: .ownerInbox(project: "p", kind: "media", id: "m1"))
        let tktSig = DesktopAlertSignal(id: "t1", project: "p", revision: "1", kind: .needsYou, target: .ticket(project: "p", id: "t1"))

        // Initial full populate clears all dirty categories.
        let initial = tracker.beginFetch(for: "inst-1")
        XCTAssertEqual(initial.categories, .all)
        tracker.commit([
            DesktopAlertCategories.requests.rawValue: [reqSig],
            DesktopAlertCategories.media.rawValue: [medSig],
            DesktopAlertCategories.tickets.rawValue: [tktSig],
        ], for: initial)
        XCTAssertFalse(tracker.hasDirty)

        // Batch 1 marks .requests dirty and starts fetching, then gets cancelled/fails without committing.
        let reqEv = ResourceInvalidation(id: "e1", projectID: "p", entityID: "r1", entityKind: "human_request", kind: "created", revision: 2, occurredAt: nil, delivery: nil)
        let tktEv = ResourceInvalidation(id: "e2", projectID: "p", entityID: "t1", entityKind: "task", kind: "updated", revision: 2, occurredAt: nil, delivery: nil)
        tracker.markDirty(changes: [reqEv], isBootstrap: false)
        let cancelledSnap = tracker.beginFetch(for: "inst-1")
        XCTAssertEqual(cancelledSnap.categories, [.requests])
        // Batch 2 marks .tickets dirty; next fetch must include BOTH .requests and .tickets.
        tracker.markDirty(changes: [tktEv], isBootstrap: false)
        let combined = tracker.beginFetch(for: "inst-1")
        XCTAssertEqual(combined.categories, [.requests, .tickets])
        tracker.commit([
            DesktopAlertCategories.requests.rawValue: [reqSig],
            DesktopAlertCategories.tickets.rawValue: [tktSig],
        ], for: combined)
        XCTAssertFalse(tracker.hasDirty)
        XCTAssertEqual(tracker.signals.count, 3)

        // Cancelled bootstrap (.all) followed by a single-category event must still fetch .all.
        tracker.markDirty(changes: [], isBootstrap: true)
        _ = tracker.beginFetch(for: "inst-1")
        tracker.markDirty(changes: [tktEv], isBootstrap: false)
        XCTAssertEqual(tracker.beginFetch(for: "inst-1").categories, .all)

        // Concurrent invalidation while a fetch is in flight keeps that category dirty after commit.
        let inflight = tracker.beginFetch(for: "inst-1")
        tracker.markDirty(changes: [reqEv], isBootstrap: false)
        tracker.commit([
            DesktopAlertCategories.requests.rawValue: [reqSig],
            DesktopAlertCategories.media.rawValue: [medSig],
            DesktopAlertCategories.tickets.rawValue: [tktSig],
        ], for: inflight)
        XCTAssertEqual(tracker.dirty, [.requests])
    }
}

@MainActor
private final class CountingMediaDeskPort: MediaDeskPort {
    private let world: MediaDeskWorld = { let w = MediaDeskWorld(); w.isOpen = true; return w }()
    var saveCount = 0
    var lastRow: WatchValue?
    var failSaves = false

    func scope() async throws -> InstallationScope? { try await world.scope() }
    func header() async throws -> WatchValue { try await world.header() }
    func item(_ id: String) async throws -> WatchValue { try await world.item(id) }
    func notes() async throws -> [OpaqueID: WatchValue] { try await world.notes() }
    func save(_ row: WatchValue?, for item: OpaqueID) async throws {
        saveCount += 1
        if failSaves { throw ClientError.journalFull }
        lastRow = row
        try await world.save(row, for: item)
    }
    func sent(_ entry: InboxEntry) async throws -> MediaSentDecision? { try await world.sent(entry) }
    func receipt(_ sent: MediaSentDecision, _ entry: InboxEntry) async throws -> OwnerResult { try await world.receipt(sent, entry) }
    func send(_ choice: MediaDecisionConfirmation, _ review: MediaReview, inspected: MediaInspection?, retry: String?) async throws -> OwnerResult {
        try await world.send(choice, review, inspected: inspected, retry: retry)
    }
    func settle(_ result: OwnerResult, _ entry: InboxEntry) async throws { try await world.settle(result, entry) }
    func clear(_ flag: MediaSuggestion, _ review: MediaReview) async throws { try await world.clear(flag, review) }
}
