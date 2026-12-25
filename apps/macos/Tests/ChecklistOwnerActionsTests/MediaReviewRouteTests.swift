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
    func testMediaReviewLandsOnTheRoundThatWaitsForTheOwner() throws {
        let one = [try MediaRow(wire(["id": "a"]))]
        let two = one + [try MediaRow(wire(["id": "b"]))]
        let open = MediaRoundLanding(opening: true, state: .open, rows: one, more: false)
        XCTAssertNil(open.state)
        XCTAssertEqual(open.round, "a")
        XCTAssertEqual(MediaRoundLanding(opening: true, state: .open, rows: [], more: false).state, .draft)
        XCTAssertNil(MediaRoundLanding(opening: false, state: .open, rows: [], more: false).state)
        XCTAssertNil(MediaRoundLanding(opening: true, state: .open, rows: two, more: false).round)
        XCTAssertNil(MediaRoundLanding(opening: true, state: .open, rows: one, more: true).round)
    }

    func testMediaAlertOpensMediaReviewInsteadOfNeedsYou() throws {
        let preferences = try XCTUnwrap(UserDefaults(suiteName: "media-route-\(UUID().uuidString)"))
        let state = WorkspaceWindowState(windowID: nil, preferences: preferences)
        state.destination = .needsYou
        state.openInbox(project: "p", kind: "media", id: "take")
        XCTAssertEqual(state.destination, .tickets)
        XCTAssertTrue(state.reviewsMedia)
        XCTAssertNil(state.inboxLink)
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
            XCTAssertNil(empty.next(after: "video-round"))
            XCTAssertEqual(["retired-round", "video-round", "story-round", "decided-round"].map { waiting.next(after: $0) },
                           ["video-take", "draft-take", "old-take", "old-take"])
            XCTAssertNil(MediaWaiting(takes: Array(waiting.takes.prefix(1))).next(after: "retired-round"), "The only review has no next one")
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
        try await assertProjectOpens("video-take", round: "video", link: nil)
        try await assertProjectOpens("draft-take", round: "story", link: MediaReviewLink(take: "draft-take"))
    }

    private func assertProjectOpens(_ take: String, round: String, link: MediaReviewLink?) async throws {
        let network = MediaTakeNetwork()
        try await network.session { api in
            let configuration = try await Self.configuration(api)
            let tabs = ProjectWorkspaceTabs(selected: .tickets, mediaSelected: true, allowsMedia: true,
                                            waiting: configuration.waiting, chooseTab: { _ in }, chooseMedia: {})
            let media = MediaWorkspace(project: "p", client: api.client, configuration: configuration, openTicket: { _ in })
            let view = HostedView(VStack { tabs; media }.environment(\.mediaReviewLink, link))
            defer { view.close() }
            try await view.wait("the \(round) round") { view.shows("\(round) scene") }
            try await view.wait("the waiting item") { network.items.contains { $0.contains("item_id=\(take)") } }
            XCTAssertEqual(view.value(of: "Media review"), "3 reviews wait for your decision")
            XCTAssertTrue(view.isEnabled("3 reviews wait for your decision"))
        }
        XCTAssertFalse(network.rounds.isEmpty)
        XCTAssertTrue(network.rounds.allSatisfy { $0.contains("type_id=\(round)") }, "\(network.rounds)")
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

    func testAFilterThatHidesTheTakeIsSetAsideAndStaysSaved() async throws {
        var saved = MediaListOptions()
        saved.disposition = "accepted"
        saved.suggestions = .has
        saved.hasNote = true
        saved.sort = "Title"
        let network = MediaTakeNetwork()
        try await visit(network, saved: saved) { view in
            try await view.wait("the hidden take") { network.items.contains { $0.contains("item_id=video-take") } }
            XCTAssertTrue(view.shows(Self.filterNotice))
            XCTAssertEqual(stored, saved)
            try await view.press("Directions")
            try await view.wait("another saved list option") { stored?.columns == ["direction"] }
            saved.columns = ["direction"]
            XCTAssertTrue(view.shows(Self.filterNotice))
            view.close()
            XCTAssertEqual(stored, saved, "After leaving")
        }
        try await visit(network, saved: saved) { view in
            try await view.press("Use saved filter")
            try await view.wait("the saved filter") { !view.shows(Self.filterNotice) && network.lastFilter["has_note"].bool == true }
            XCTAssertEqual(stored, saved)
        }
        XCTAssertTrue(network.counts.isEmpty, "A complete list needs no other read")
    }

    func testAFilterThatShowsTheTakeStays() async throws {
        var saved = MediaListOptions()
        saved.disposition = "pending"
        let network = MediaTakeNetwork([.longList])
        try await visit(network, saved: saved) { view in
            try await view.press("Load more items")
            try await view.wait("the take on the second page") { network.items.contains { $0.contains("item_id=video-take") } }
            XCTAssertFalse(view.shows(Self.filterNotice))
            XCTAssertEqual(network.lastFilter["dispositions"], .array([.string("pending")]))
        }
        XCTAssertEqual(network.counts.count, 1)
    }

    func testTheWaitingCardIsSelectedUntilTheOwnerChoosesAnother() async throws {
        let network = MediaTakeNetwork([.longList, .cards])
        try await visit(network, saved: nil) { view in
            try await view.wait("the first page") { view.isEnabled("Load more items") }
            XCTAssertFalse(view.isEnabled("Keep selected…"))
            try await view.press("Load more items")
            try await view.wait("the marked take") { view.isEnabled("Keep selected…") && view.shows("Selected") }
            XCTAssertTrue(view.isSelected("video-take"))
            try await view.press("other")
            try await view.wait("the owner's card") { view.isSelected("other") }
            try await view.press("Refresh round")
            try await view.press("Load more items")
            try await view.wait("the late take") { view.isEnabled("video-take") }
            XCTAssertTrue(view.isSelected("other") && !view.isSelected("video-take"))
        }
    }

    func testALatePageKeepsTheItemThatTheOwnerChoseInTheList() async throws {
        let network = MediaTakeNetwork([.longList])
        try await visit(network, saved: nil) { view in
            try await view.press("Cards")
            try await view.press("other, Pending")
            try await view.wait("the owner's item") { network.items.contains { $0.contains("item_id=other") } }
            try await view.press("Load more items")
            try await view.wait("the late take") { view.isEnabled("video-take, Pending") }
            XCTAssertFalse(network.items.contains { $0.contains("item_id=video-take") })
        }
    }

    private static let optionsKey = "media-list:p:video"
    static let filterNotice =
        "Your saved filter hides the waiting take, so the list shows every item for now. The filter stays saved."

    /// Opens Media review on the waiting video take with these saved list options.
    private func visit(_ network: MediaTakeNetwork, saved: MediaListOptions?,
                       _ test: (HostedView) async throws -> Void) async throws {
        UserDefaults.standard.set(try saved.map(JSONEncoder().encode), forKey: Self.optionsKey)
        defer { UserDefaults.standard.removeObject(forKey: Self.optionsKey) }
        try await network.session { api in
            let configuration = try await Self.configuration(api)
            let view = HostedView(MediaWorkspace(project: "p", client: api.client, configuration: configuration) { _ in })
            defer { view.close() }
            try await test(view)
        }
    }

    private var stored: MediaListOptions? {
        UserDefaults.standard.data(forKey: Self.optionsKey).flatMap { try? JSONDecoder().decode(MediaListOptions.self, from: $0) }
    }

    private static func configuration(_ api: MediaClient) async throws -> ProjectMediaConfiguration {
        try await .read(project: api.project, client: api.client, namespace: "media-route-test", countingTakes: true)
    }

    private static func path(_ location: MediaTakeLocation?) -> String? {
        location.map { [$0.type, $0.state.rawValue, $0.round.id, $0.item].joined(separator: "/") }
    }
}
