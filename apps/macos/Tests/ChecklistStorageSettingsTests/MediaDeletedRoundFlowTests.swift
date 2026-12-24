import SwiftUI
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-856 rework regressions: passive deleted-round refresh & Closer look survival (f-1),
/// concurrent retirement races without false invalidRequest sentences (f-2), and foreign 410 isolation (f-4).
final class MediaDeletedRoundFlowTests: MediaPageCase {
    private let deleted = "The round was deleted. The server does not have your last decision."
    private let expired = "The server received your last decision, but its receipt has expired."
    private let waiting = "It is not certain yet whether the server has this decision. Until it is, no other one can be sent."
    private let invalidSentence = "Complete the selected action and check its requirements."

    /// Passive Refresh round on a deleted round retires the pending decision, shows the true sentence after loadRound()
    /// settles on "Round unavailable", and preserves it on subsequent refreshes.
    func testPassiveRefreshRoundRetainsDeletedRoundSentenceAcrossRefreshes() async throws {
        try await assertPassiveRefresh(loss: .request, expire: false, expected: deleted)
        try await assertPassiveRefresh(loss: .reply, expire: true, expected: expired)
    }

    private func assertPassiveRefresh(loss: MediaPageNetwork.Loss, expire: Bool, expected: String) async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(loss)
        try await network.open { views, fixture in
            let workspace = views[0]
            fixture.device.permit(6)
            try await workspace.wait("ready") { workspace.isEnabled(self.accept(0)) }
            try await workspace.press(accept(0))
            try await workspace.wait("pending") { workspace.shows("Decision pending") && workspace.shows(waiting) }

            network.loss.add(nil); network.isDeleted.add(true); network.isExpired.add(expire)
            try await workspace.press("Refresh round")
            try await workspace.wait("settled unavailable") { workspace.shows("Round unavailable") && workspace.shows(expected) }
            XCTAssertFalse(workspace.shows("Decision pending") || workspace.shows(waiting) || workspace.shows("Request refused · NOT_FOUND"))

            // A repeat missing-round reconcile (e.g. a later refresh after the journal is empty) retains the true sentence.
            let repeatNotice = await OwnerResult.reconcileMissingRound(project: "p", roundID: "round", using: fixture.client)
            XCTAssertEqual(repeatNotice, expected)
            XCTAssertTrue(workspace.shows(expected) && workspace.shows("Round unavailable"))
            let left = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(left.isEmpty)
        }
    }

    /// Passive refresh on a deleted round while Closer look is open ends the sheet's pending decision cleanly
    /// without flashing "Request refused · NOT_FOUND" or silently collapsing the sheet.
    func testCloserLookShowsDeletedRoundSentenceOnPassiveRefreshWithoutNotFoundFlash() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        network.loss.add(.request)
        try await network.open { views, fixture in
            let workspace = views[0]
            fixture.device.permit(6)
            try await workspace.press("Closer look…")
            let sheet = try await workspace.openedSheet()
            defer { sheet.close() }
            try await sheet.press("Inspect original")
            try await sheet.pick("Approve", from: "Choose…")
            try await sheet.press("Sign decision for Item 0")
            try await sheet.wait("sheet pending") { sheet.shows("Decision pending") && sheet.shows(waiting) }

            network.loss.add(nil); network.isDeleted.add(true)
            try await workspace.press("Refresh round")
            try await workspace.wait("workspace unavailable") { workspace.shows("Round unavailable") && workspace.shows(deleted) }
            try await sheet.wait("sheet ended") { sheet.shows(deleted) && !sheet.shows("Decision pending") }
            XCTAssertFalse(sheet.shows("Request refused · NOT_FOUND") || sheet.shows(waiting) || sheet.shows("Sign decision for Item 0"))
            XCTAssertFalse(workspace.shows("Request refused · NOT_FOUND"))
        }
    }

    /// Concurrent retirement by background reconciliation must never surface ClientError.invalidRequest's false
    /// sentence on an in-flight desk refresh, and a subsequent foreign 410 must never overwrite .roundDeleted.
    func testConcurrentRetirementKeepsTrueSentenceAndIgnoresForeign410() async throws {
        let network = try await MediaPageNetwork([alone, alone])
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(4)
            network.loss.add(.request)
            let entry = try MediaDeskWorld.entry("item-0")
            let desk = MediaRoundDesk.of(fixture.client, .init("p", "round"))
            let state = desk.state(entry)
            desk.open(state, isCard: false)
            defer { desk.close(state, isCard: false) }
            try await desk.refresh(state)
            let review = try XCTUnwrap(state.review)
            let choice = MediaDecisionConfirmation(disposition: "needs_look", note: "Keep note.", winner: nil)
            await desk.decide(choice, on: review, Set(review.evidence), in: state)
            guard case .unknown(let sent) = state.decision else { return XCTFail("Expected pending decision") }

            // Background reconciliation retires the command first while the desk still holds .unknown(sent).
            network.loss.add(nil); network.isDeleted.add(true)
            let notice = await OwnerResult.reconcileMissingRound(project: "p", roundID: "round", using: fixture.client)
            XCTAssertEqual(notice, deleted)
            XCTAssertEqual(MediaDecisionIssue.ended(for: sent.id), .roundDeleted)

            // A late retry or recovery hitting an already-retired command (including a racing foreign 410) keeps .roundDeleted.
            let scope = MediaFeature.decision.scope(for: entry)
            do {
                _ = try await OwnerResult.retryDecision(sent.id, feature: scope, using: fixture.client) {
                    throw ClientError.refused(status: 410, code: "COMMAND_RESULT_EXPIRED")
                }
                XCTFail("Expected MediaDecisionIssue.roundDeleted")
            } catch let issue as MediaDecisionIssue {
                XCTAssertEqual(issue, .roundDeleted, "Foreign 410 must not overwrite .roundDeleted")
            }
            XCTAssertEqual(MediaDecisionIssue.ended(for: sent.id), .roundDeleted)

            // A direct late MediaRoundDesk recovery after retirement shows the true deleted sentence, never invalidRequest.
            let lateDesk = MediaRoundDesk(ConcurrentRetiredPort(sent: sent))
            let lateState = lateDesk.state(entry)
            lateState.decision = .unknown(sent)
            try await lateDesk.refresh(lateState)
            XCTAssertEqual(lateState.decision, .none)
            XCTAssertEqual(lateState.issue, deleted)
            XCTAssertNotEqual(lateState.issue, invalidSentence)
            XCTAssertNil(lateState.review)
        }
    }
}

/// Simulates a concurrent retirement where `receipt` throws `ClientError.invalidRequest` after the command left the journal.
@MainActor
private final class ConcurrentRetiredPort: MediaDeskPort {
    private var savedSent: MediaSentDecision?
    init(sent: MediaSentDecision) { savedSent = sent }
    func scope() async throws -> InstallationScope? { nil }
    func header() async throws -> WatchValue { throw ClientError.refused(status: 404, code: "NOT_FOUND") }
    func item(_ id: String) async throws -> WatchValue { throw ClientError.refused(status: 404, code: "NOT_FOUND") }
    func notes() async throws -> [OpaqueID: WatchValue] { [:] }
    func save(_ row: WatchValue?, for item: OpaqueID) async throws {}
    func sent(_ entry: InboxEntry) async throws -> MediaSentDecision? { savedSent }
    func receipt(_ sent: MediaSentDecision, _ entry: InboxEntry) async throws -> OwnerResult {
        savedSent = nil
        throw ClientError.invalidRequest
    }
    func send(_ choice: MediaDecisionConfirmation, _ review: MediaReview, inspected: MediaInspection?, retry: String?) async throws -> OwnerResult {
        throw ClientError.invalidRequest
    }
    func settle(_ result: OwnerResult, _ entry: InboxEntry) async throws {}
    func clear(_ flag: MediaSuggestion, _ review: MediaReview) async throws {}
}
