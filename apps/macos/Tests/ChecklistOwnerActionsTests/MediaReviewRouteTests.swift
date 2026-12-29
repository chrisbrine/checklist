@testable import ChecklistTestFixtures
import ChecklistTestViews
import SwiftUI
import XCTest
@testable import ChecklistApp
@testable import ChecklistMedia
@testable import ChecklistOwner
import ChecklistStyle
@testable import ChecklistTransport

/// CL-811, CL-814, CL-817: pending takes live in Media review, which opens the type and round of a waiting take.
@MainActor
final class MediaReviewRouteTests: XCTestCase {
    func testMediaAlertOpensMediaReviewInsteadOfNeedsYou() throws {
        let preferences = try XCTUnwrap(UserDefaults(suiteName: "media-route-\(UUID().uuidString)"))
        let state = WorkspaceWindowState(windowID: nil, preferences: preferences)
        state.destination = .needsYou
        state.openInbox(project: "p", kind: "media", id: "take")
        XCTAssertEqual(state.destination, .tickets)
        XCTAssertTrue(state.reviewsMedia)
        XCTAssertEqual(state.mediaLink?.take, "take")
        let first = state.mediaLink
        state.openInbox(project: "p", kind: "media", id: "take")
        XCTAssertNotEqual(state.mediaLink, first, "A second click on the same alert must open the take again")
        state.openInbox(project: "p", kind: "request", id: "ask")
        XCTAssertEqual(state.destination, .needsYou)
        XCTAssertFalse(state.reviewsMedia)
        XCTAssertNil(state.mediaLink)
    }

    func testWaitingTakesArePagedAndLimitedToTheProject() async throws {
        let network = MediaTakeNetwork()
        try await network.session { api in
            let waiting = try await MediaWaiting.read(api)
            XCTAssertEqual(waiting.takes.map(\.id.id), ["old-take", "video-take", "draft-take"])
            XCTAssertEqual(waiting.tab.count, 3)
            XCTAssertEqual(waiting.summary, "3 reviews wait for your decision")
            let empty = try await MediaWaiting.read(MediaClient(client: api.client, project: "empty"))
            XCTAssertEqual(empty.summary, "No review waits for your decision")
        }
        XCTAssertEqual(network.queries.count, 4)
        XCTAssertTrue(network.queries.allSatisfy { $0.contains("owner_inbox_kind=media") && $0.contains("owner_inbox_status=open") })
        XCTAssertFalse(network.queries.contains { $0.contains("project_id") }, "The server refuses a project with this list")
        let changing = MediaTakeNetwork([.changesBetweenPages])
        try await changing.session { let waiting = try await MediaWaiting.read($0); XCTAssertEqual(waiting.takes.count, 3) }
        XCTAssertEqual(changing.queries.count, 4, "The list changed between its two pages, so both are read again")
    }

    func testMediaReviewOpensTheTypeAndRoundOfAWaitingTake() async throws {
        let network = MediaTakeNetwork()
        try await network.session { api in
            let search = MediaTakeSearch(api: api, configuration: try await Self.configuration(api))
            // "image" is the first type. Its round holds nothing, and the first take's own type is turned off.
            XCTAssertEqual(search.configuration.enabledTypes.map(\.id), ["image", "video", "story"])
            let landed = try await search.find(nil)
            XCTAssertNil(landed.notice)
            XCTAssertEqual(Self.path(landed.location), "video/open/video-round/video-take")
            let alert = try await search.find("draft-take")
            XCTAssertNil(alert.notice)
            XCTAssertEqual(Self.path(alert.location), "story/draft/story-round/draft-take")
            let settled = try await search.find("decided-take")
            XCTAssertEqual(settled.notice, "The take from this alert no longer waits for your decision.")
            XCTAssertEqual(Self.path(settled.location), "video/open/video-round/video-take")
            let retired = try await search.find("old-take")
            XCTAssertEqual(retired.notice, "The take from this alert belongs to a review type that is turned off.")
            XCTAssertEqual(Self.path(retired.location), "video/open/video-round/video-take")
        }
    }

    func testTheProjectShowsTheCountAndOpensTheWaitingItem() async throws {
        let network = MediaTakeNetwork()
        try await network.session { api in
            let configuration = try await Self.configuration(api)
            let tabs = ProjectWorkspaceTabs(selected: .tickets, mediaSelected: true, allowsMedia: true,
                                            waiting: configuration.waiting, chooseTab: { _ in }, chooseMedia: {})
            let view = HostedView(tabs)
            defer { view.close() }
            try await view.wait("the tab count") { view.value(of: "Media review") == "3 reviews wait for your decision" }
            let alert = try await configuration.destination(for: .init(take: "draft-take"), project: api.project, client: api.client)
            XCTAssertEqual(alert.link?.round, "story-round")
            XCTAssertEqual(alert.link?.take, "draft-take")
            XCTAssertNil(alert.notice)
        }
    }

    func testAnAlertCanBeNewerThanTheListThatTheProjectRead() async throws {
        let network = MediaTakeNetwork()
        try await network.session { api in
            let search = MediaTakeSearch(api: api, configuration: .init(types: try await Self.configuration(api).types))
            let withoutList = try await search.find(nil)
            XCTAssertNil(withoutList.location)
            let alert = try await search.find("draft-take")
            XCTAssertEqual(Self.path(alert.location), "story/draft/story-round/draft-take")
        }
    }

    func testARefusedListKeepsMediaReviewAndNamesTheMissingCount() async throws {
        let network = MediaTakeNetwork([.refusesList])
        try await network.session { api in
            let configuration = try await Self.configuration(api)
            XCTAssertTrue(configuration.isEnabled)
            XCTAssertNil(configuration.waiting)
            XCTAssertEqual(configuration.waitingIssue,
                           "Checklist could not read which takes wait for you. Request refused · INVALID_INPUT")
        }
    }

    func testAMissingRoundIsNotATypeThatIsTurnedOff() async throws {
        try await MediaTakeNetwork([.losesVideoRound]).session { api in
            let search = MediaTakeSearch(api: api, configuration: try await Self.configuration(api))
            let alert = try await search.find("video-take")
            XCTAssertEqual(alert.notice, "The round of the take from this alert is not available.")
            XCTAssertEqual(Self.path(alert.location), "story/draft/story-round/draft-take")
            let takes = try XCTUnwrap(search.configuration.waiting?.takes.filter { $0.id.id == "video-take" })
            let (location, obstacle) = try await MediaTakeLocation.first(of: takes, types: search.configuration.enabledTypes, api: api)
            XCTAssertNil(location)
            XCTAssertEqual(obstacle?.notice(alert: false), "The round of the waiting take is not available.")
        }
    }

    private static func configuration(_ api: MediaClient) async throws -> ProjectMediaConfiguration {
        try await .read(project: api.project, client: api.client, namespace: "media-route-test", countingTakes: true)
    }

    private static func path(_ location: MediaTakeLocation?) -> String? {
        location.map { [$0.type, $0.state.rawValue, $0.round.id, $0.item].joined(separator: "/") }
    }
}
