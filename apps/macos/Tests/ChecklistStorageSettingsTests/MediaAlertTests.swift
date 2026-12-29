import ChecklistTestFixtures
import XCTest
@testable import ChecklistPreferences
@testable import ChecklistTransport

/// CL-814, CL-817: a server without the media list must not stop request and ticket alerts.
@MainActor
final class MediaAlertTests: XCTestCase {
    func testEveryListAddsItsAlerts() async throws {
        let signals = try await assigned([:])
        XCTAssertEqual(Set(signals.map(\.id)), ["request:ask", "ticket:t", "media:take"])
        XCTAssertEqual(signals.first { $0.id == "media:take" }?.target, .ownerInbox(project: "p", kind: "media", id: "take"))
    }

    func testRequestAndTicketAlertsSurviveARefusedMediaList() async throws {
        for status in [400, 404, 501] {
            let signals = try await assigned([.media: status])
            XCTAssertEqual(Set(signals.map(\.id)), ["request:ask", "ticket:t"], "HTTP \(status)")
        }
    }

    /// A gateway can answer 400 or 404 for its own reasons. That says nothing about the list.
    func testOnlyTheServersOwnRefusalMeansThatItHasNoMediaList() async throws {
        for (status, code) in [(400, nil), (400, "BAD_REQUEST"), (404, "ROUTE_LOST")] as [(Int, String?)] {
            do {
                _ = try await assigned([.media: status], code: code)
                XCTFail("HTTP \(status) \(code ?? "without a code") must fail the whole read")
            } catch ClientError.refused(status, code) {}
        }
    }

    func testFailuresOfTheOtherListsAndLostMediaReadsAreNotHidden() async throws {
        for failure in [[List.requests: 400], [.tickets: 400], [.requests: 503], [.media: 503], [.media: 409]] {
            do {
                _ = try await assigned(failure)
                XCTFail("\(failure) must fail the whole read")
            } catch ClientError.refused(let status, _) { XCTAssertEqual(status, failure.values.first) }
        }
    }

    func testARefusedListWithdrawsShownMediaAlertsUnlessTheRequestListHasThem() async throws {
        let before = try await assigned([:])
        let refused = try await assigned([.media: 400])
        let older = try await assigned([.media: 400], takesInRequests: true)
        let media = try XCTUnwrap(before.first { $0.id == "media:take" })
        XCTAssertEqual(plan(before, then: refused, shown: media).remove, [.init(media)])
        let kept = plan(before, then: older, shown: media)
        XCTAssertTrue(kept.remove.isEmpty)
        XCTAssertTrue(kept.send.isEmpty, "An alert that stays must not be sent again")
    }

    private func plan(_ before: [DesktopAlertSignal], then after: [DesktopAlertSignal],
                      shown: DesktopAlertSignal) -> DesktopAlertPlanner.Plan {
        let preferences = DesktopAlertPreferences(defaults: EphemeralPreferences())
        preferences.enabled = true
        var planner = DesktopAlertPlanner()
        _ = planner.update(before, preferences: preferences, installation: "one", authorized: true)
        planner.didSend(shown)
        return planner.update(after, preferences: preferences, installation: "one", authorized: true)
    }

    private enum List: Hashable { case requests, tickets, media }

    private func assigned(_ failures: [List: Int], takesInRequests: Bool = false) async throws -> [DesktopAlertSignal] {
        try await assigned(failures, code: failures.values.first == 404 ? "NOT_FOUND" : "INVALID_INPUT", takesInRequests: takesInRequests)
    }

    private func assigned(_ failures: [List: Int], code: String?, takesInRequests: Bool = false) async throws -> [DesktopAlertSignal] {
        let fixture = try OwnerFixture { request, reply, _ in
            let list: List
            switch request.path {
            case "/v1/tickets": list = .tickets
            case "/v1/workspace": list = request.query?.contains("owner_inbox_kind=media") == true ? .media : .requests
            default: return false
            }
            if let status = failures[list] { reply.json(status, ["error": code.map { ["code": $0] } ?? [:]]) }
            else { OwnerFixture.respond(reply, data: Self.page(list, takesInRequests: takesInRequests)) }
            return true
        }
        var signals: [DesktopAlertSignal] = []
        try await fixture.withSession { _ in signals = try await AlertProjection.assigned(StorageClient(fixture.client)) }
        return signals
    }

    nonisolated private static func page(_ list: List, takesInRequests: Bool) -> [String: Any] {
        let take = ["id": "take", "kind": "media", "project_id": "p", "status": "open"]
        let ask = ["id": "ask", "kind": "request", "project_id": "p", "status": "open"]
        return switch list {
        case .tickets: ["tickets_page": ["tasks": [["id": "t", "project_id": "p", "status_category": "active"]]]]
        case .media: ["owner_inbox": ["rows": [take]]]
        case .requests: ["owner_inbox": ["rows": takesInRequests ? [ask, take] : [ask]]]
        }
    }
}
