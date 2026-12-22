import SwiftUI
import XCTest
@testable import ChecklistApp
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-811, CL-814: pending takes live in Media review, which opens the type and round of a waiting take.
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
            XCTAssertEqual(waiting.summary, "3 takes wait for your decision")
            let empty = try await MediaWaiting.read(MediaClient(client: api.client, project: "empty"))
            XCTAssertEqual(empty.summary, "No take waits for your decision")
        }
        XCTAssertEqual(network.queries.count, 4)
        XCTAssertTrue(network.queries.allSatisfy { $0.contains("owner_inbox_kind=media") && $0.contains("owner_inbox_status=open") })
        XCTAssertFalse(network.queries.contains { $0.contains("project_id") }, "The server refuses a project with this list")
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
            XCTAssertEqual(view.value(of: "Media review"), "3 takes wait for your decision")
            XCTAssertTrue(view.isEnabled("3 takes wait for your decision"))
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
        let network = MediaTakeNetwork(refuses: true)
        try await network.session { api in
            let configuration = try await Self.configuration(api)
            XCTAssertTrue(configuration.isEnabled)
            XCTAssertNil(configuration.waiting)
            XCTAssertEqual(configuration.waitingIssue,
                           "Checklist could not read which takes wait for you. Request refused · INVALID_INPUT")
        }
    }

    func testASavedFilterCannotHideTheOpenedTake() {
        var options = MediaListOptions()
        options.disposition = "accepted"
        options.suggestions = .has
        options.hasNote = true
        options.group = "direction"
        options.showEveryItem()
        XCTAssertEqual(options.filter, .object([:]))
        XCTAssertEqual(options.group, "direction")
    }

    private static func configuration(_ api: MediaClient) async throws -> ProjectMediaConfiguration {
        try await .read(project: api.project, client: api.client, namespace: "media-route-test", countingTakes: true)
    }

    private static func path(_ location: MediaTakeLocation?) -> String? {
        location.map { [$0.type, $0.state.rawValue, $0.round.id, $0.item].joined(separator: "/") }
    }
}

/// Four types in project p. The waiting takes are in an open video round, a story draft and a retired type's round.
private final class MediaTakeNetwork: @unchecked Sendable {
    private let refuses: Bool
    private let seen = Record<[String]>()
    var queries: [String] { sent("/v1/workspace") }
    var rounds: [String] { sent("/v1/queries/media_round_page") }
    var items: [String] { sent("/v1/queries/media_item_get") }

    init(refuses: Bool = false) { self.refuses = refuses }

    @MainActor func session(_ test: (MediaClient) async throws -> Void) async throws {
        let fixture = try OwnerFixture { [self] request, reply, _ in respond(request, reply) }
        try await fixture.withSession { _ in try await test(MediaClient(client: fixture.client, project: "p")) }
    }

    private func sent(_ path: String) -> [String] { seen.values.filter { $0[0] == path }.map { $0[1] } }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let query = request.query ?? ""
        seen.add([request.path, query])
        let type = ["retired", "video", "story"].first { query.contains("round_id=\($0)-round") || query.contains("type_id=\($0)") } ?? "image"
        switch request.path {
        case "/v1/workspace":
            if refuses { reply.json(400, ["error": ["code": "INVALID_INPUT"]]) }
            else { OwnerFixture.respond(reply, data: ["owner_inbox": Self.page(second: query.contains("cursor=second"))]) }
        case "/v1/queries/media_navigation":
            OwnerFixture.respond(reply, data: ["types": ["image", "video", "story", "retired"].map { id in
                ["id": id, "title": id, "project_id": "p", "state": id == "retired" ? "retired" : "active", "enabled": id != "retired"]
            }])
        case "/v1/queries/media_round_header":
            OwnerFixture.respond(reply, data: Self.round(type))
        case "/v1/queries/media_round_page":
            OwnerFixture.respond(reply, data: ["rows": [Self.round(type)], "offset": 0, "has_more": false])
        case "/v1/queries/media_item_page":
            let item = type == "story" ? "draft-take" : "video-take"
            OwnerFixture.respond(reply, data: ["round_id": "\(type)-round", "has_more": false, "rows": ["other", item].map {
                ["id": $0, "title": $0, "target_id": "draft-\($0)", "disposition": "pending"]
            }])
        default: return false
        }
        return true
    }

    private static func round(_ type: String) -> [String: Any] {
        ["id": "\(type)-round", "project_id": "p", "type_id": type, "title": "\(type) scene",
         "state": type == "story" ? "draft" : "open"]
    }

    private static func page(second: Bool) -> [String: Any] {
        let rows = second ? [take("video-take", round: "video-round"), take("draft-take", round: "story-round", state: "draft")]
            : [take("other", round: "other-round", project: "q"), take("old-take", round: "retired-round")]
        return ["version": 1, "status": "open", "actionable_count": 4, "has_more": !second,
                "next_cursor": second ? NSNull() : "second", "rows": rows]
    }

    private static func take(_ id: String, round: String, project: String = "p", state: String = "open") -> [String: Any] {
        mediaEntry(id, state: state).merging(["round_id": round, "project_id": project]) { _, value in value }
    }
}
