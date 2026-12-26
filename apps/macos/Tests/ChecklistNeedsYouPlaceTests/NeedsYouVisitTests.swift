import ChecklistPreferences
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistApp
@testable import ChecklistEvidence
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class NeedsYouVisitTests: XCTestCase {
    private let ask = RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID)

    private func defaults() throws -> UserDefaults {
        let name = "org.checklist.test." + UUID().uuidString, defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: name) }
        return defaults
    }

    private func entry(_ id: String, _ kind: String = "request", blocking: Bool = false, request: String? = nil) throws -> InboxEntry {
        var row = fixtureEntry(kind, id)
        row["blocking"] = blocking
        row["request_id"] = request
        return try InboxEntry(wire(row))
    }

    func testEachRowOfTheRuleForTheCount() throws {
        let one = try entry("one"), two = try entry("two"), blocks = try entry("blocks", blocking: true)
        let review = try entry("review", "review", blocking: true, request: "asked"), key = try entry("key", "approval")
        func target(_ id: String, _ review: String? = nil) -> RequestTarget { .init(project: "p".opaqueID, request: id.opaqueID, review: review.opaqueID) }
        let rule = NeedsYouArrival.of
        XCTAssertEqual(rule(target("two"), [one, two], 2, 3), .request(target("two")), "still open in this window")
        XCTAssertEqual(rule(nil, [one], 1, 3), .request(target("one")), "exactly one")
        XCTAssertEqual(rule(nil, [review], 1, 0), .request(target("asked", "review")), "a review opens its request")
        XCTAssertEqual(rule(nil, [one, blocks, two], 3, 0), .row(target("blocks")), "the first that blocks work")
        XCTAssertEqual(rule(nil, [one, two], 2, 9), .row(target("one")), "else the first")
        XCTAssertEqual(rule(nil, [key, two], 2, 0), .row(target("two")), "a key approval has no request")
        XCTAssertEqual(rule(nil, [one], 60, 0), .row(target("one")), "one visible row of many")
        XCTAssertEqual(rule(nil, [], 0, 2), .tickets)
        XCTAssertEqual(rule(nil, [], 0, 0), .nothing)
        XCTAssertEqual(rule(nil, [], 4, 2), .nothing, "open requests that this window may not read are not the same as none")
    }

    func testNativeIsTheDefaultAndEachWindowKeepsItsOwnSwitch() throws {
        let defaults = try defaults(), visit = NeedsYouVisit(window: nil, defaults: defaults)
        XCTAssertFalse(visit.preference.shared)
        visit.preference.shared = true
        XCTAssertTrue(NeedsYouVisit(window: nil, defaults: defaults).preference.shared)
        XCTAssertFalse(NeedsYouVisit(window: UUID(), defaults: defaults).preference.shared)
        XCTAssertFalse(PagePreference(window: nil, defaults: defaults).shared, "Media review has a switch of its own")
        visit.preference.fallback(.terminated)
        XCTAssertFalse(visit.preference.shared)
        XCTAssertTrue(visit.preference.reason?.contains("stopped responding") == true)
    }

    /// The sidebar, ⌘2 and the Dock menu all end in `arrive`, and an alert in `follow`.
    func testAWindowKeepsWhatItWasAskedForUntilThePageTakesIt() throws {
        let state = WorkspaceWindowState(windowID: nil, preferences: try defaults()), visit = state.needsYou
        XCTAssertNil(visit.takeWish())
        state.openInbox(OwnerInboxTarget(project: "p", request: "request-1", review: "review-1"))
        XCTAssertEqual(state.destination, .needsYou)
        let exact = RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID, review: "review-1".opaqueID)
        XCTAssertEqual(visit.takeWish(), .link(exact))
        XCTAssertNil(visit.takeWish(), "A wish is taken once")
        state.openInbox(project: "p", kind: "review", id: "review-1")
        XCTAssertEqual(visit.takeWish(), .link(nil), "An alert of an older release has no request")
        visit.arrive()
        XCTAssertEqual(visit.takeWish(), .count)
        visit.show(exact)
        XCTAssertEqual(visit.takeCall()?.call?.json, #"{"project_id":"p","request_id":"request-1"}"#)
        XCTAssertNil(visit.takeCall())
        visit.lead(to: .tickets)
        XCTAssertEqual(visit.takeCall()?.call?.json, #"{"segment":"tickets"}"#)
        XCTAssertEqual(visit.open, exact, "Your tickets do not forget the request")
    }

    func testDockMenuNamesTheCountOfTheBadge() throws {
        var count = 0, opened = 0
        let dock = NeedsYouDock(count: { count }) { opened += 1 }
        XCTAssertEqual(dock.menu.items.map(\.title), ["Needs You"])
        XCTAssertFalse(dock.openWaiting(), "With nothing waiting the Dock icon opens a window as before")
        for (value, title) in [(3, "Needs You (3)"), (120, "Needs You (99+)")] {
            count = value
            XCTAssertEqual(dock.menu.items.map(\.title), [title])
        }
        let item = try XCTUnwrap(dock.menu.items.first)
        XCTAssertTrue(NSApplication.shared.sendAction(try XCTUnwrap(item.action), to: item.target, from: item))
        XCTAssertTrue(dock.openWaiting())
        XCTAssertEqual(opened, 2)
    }

    // MARK: with the scripted service

    private func service(_ state: String = "pending", open rows: Int = 0) throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects/p/requests/request-1":
                var row = requestRow(withReview: false)
                row["state"] = state
                OwnerFixture.respond(reply, data: ["request": row])
            case "/v1/workspace":
                let list = (0..<rows).map { fixtureEntry("request", "open-\($0)") }
                OwnerFixture.respond(reply, data: ["owner_inbox": ["version": 1, "status": "open", "actionable_count": rows, "has_more": false, "rows": list]])
            case "/v1/tickets":
                OwnerFixture.respond(reply, data: ["schema_version": 1, "tickets_page": ["human_task_count": 2, "next_cursor": NSNull(), "has_more": false,
                    "tasks": [["project_id": "p", "id": "t", "key": "PX-1", "title": "Mine"]]]])
            default: return false
            }
            return true
        }
    }

    func testARequestThatWasOpenHereComesBackOnlyWhileItIsOpen() async throws {
        for (state, wanted) in [("pending", NeedsYouArrival.request(ask)), ("answered", .tickets), ("canceled", .tickets)] {
            let fixture = try service(state), visit = NeedsYouVisit(window: nil, defaults: try defaults())
            try await fixture.withSession { _ in
                visit.open = ask
                let arrival = await visit.arrival(fixture.client, visible: ["p".opaqueID])
                XCTAssertEqual(arrival, wanted, state)
            }
        }
    }

    private func bridge(_ fixture: OwnerFixture, _ visit: NeedsYouVisit) -> NeedsYouBridge {
        NeedsYouBridge(fixture.client, visit: visit, links: .init(ticket: { _ in }, project: { _ in }, sheet: { _ in }))
    }

    private let shown = NeedsYouRequest(project: PageID("p"), id: PageID("request-1"))

    func testTheBridgeHandsAnEditToTheDeskAndTellsTheDraftOfAllSources() async throws {
        let fixture = try service(), visit = NeedsYouVisit(window: nil, defaults: try defaults())
        try await fixture.withSession { _ in
            let bridge = bridge(fixture, visit), page = UUID()
            XCTAssertEqual(bridge.draft, "{}")
            try await bridge.select(shown)
            let desk = try XCTUnwrap(bridge.session?.desk)
            XCTAssertEqual(bridge.presentation, desk.presentation)
            XCTAssertEqual(visit.open, ask)
            for number in 1...3 {
                let told = bridge.edit("notes", .text("key \(number)"), from: .init(view: page, sequence: number), seen: 0)
                XCTAssertEqual(told?.version, number)
            }
            XCTAssertNil(bridge.edit("notes", .text("late"), from: .init(view: page, sequence: 2), seen: 0))
            XCTAssertNotNil(bridge.edit("choice", .options(["two"]), from: .init(view: page, sequence: 4), seen: 0))
            XCTAssertTrue(desk.edit("notes", .string("strip"), from: .init(view: UUID(), sequence: 1), seen: 0).conflict)
            let draft = try JSONDecoder().decode(WatchValue.self, from: Data(bridge.draft.utf8))
            XCTAssertEqual(draft["presentation"].string, desk.presentation)
            XCTAssertEqual(draft["fields"]["notes"]["value"].string, "key 3")
            XCTAssertEqual(draft["fields"]["notes"]["second"].string, "strip")
            XCTAssertEqual(draft["fields"]["choice"]["value"]["selections"].array, [.string("two")])
            let version = try XCTUnwrap(Int(draft["fields"]["notes"]["version"].string ?? ""))
            XCTAssertNotNil(bridge.edit("notes", .text("strip"), from: .init(view: page, sequence: 5), seen: version), "one of the two texts settles it")
            XCTAssertFalse(desk.projection.conflict)
            XCTAssertEqual(desk.projection.fields["notes".opaqueID]?.value.string, "strip")
            bridge.deselect()
            XCTAssertNil(bridge.presentation)
        }
    }

    func testTheFinderPanelOpensOnlyForAListThatDidNotChange() async throws {
        let fixture = try service(), visit = NeedsYouVisit(window: nil, defaults: try defaults())
        try await fixture.withSession { _ in
            let bridge = bridge(fixture, visit), page = UUID()
            try await bridge.select(shown)
            var asked = 0
            bridge.pick = { _ in asked += 1; return nil }
            try bridge.file(.choose(nil), field: "support", from: .init(view: page, sequence: 1), seen: 0)
            let end = ContinuousClock.now + .seconds(2)
            while asked == 0, ContinuousClock.now < end { try await Task.sleep(for: .milliseconds(10)) }
            XCTAssertEqual(asked, 1)
            XCTAssertThrowsError(try bridge.file(.choose(nil), field: "support", from: .init(view: page, sequence: 1), seen: 0), "an old number")
            XCTAssertThrowsError(try bridge.file(.choose(nil), field: "support", from: .init(view: page, sequence: 2), seen: 7), "a list that nobody saw")
            XCTAssertThrowsError(try bridge.file(.remove(0), field: "support", from: .init(view: page, sequence: 3), seen: 0), "no such file")
            XCTAssertThrowsError(try bridge.file(.choose(nil), field: "notes", from: .init(view: page, sequence: 4), seen: 0), "no file question")
            XCTAssertEqual(asked, 1)
            XCTAssertNil(visit.notice)
        }
    }

    func testAnAlertOfAnotherReviewSaysSo() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects/p/requests/request-1": OwnerFixture.respond(reply, data: ["request": requestRow()])
            case "/v1/projects/p/review-requests/review-1/context": OwnerFixture.respond(reply, data: reviewContext())
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            for (review, notice) in [("review-1", nil), ("review-0", "This request changed since the alert.")] as [(String, String?)] {
                let visit = NeedsYouVisit(window: nil, defaults: try defaults()), bridge = bridge(fixture, visit)
                visit.show(RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID, review: review.opaqueID))
                try await bridge.select(shown)
                XCTAssertEqual(visit.notice, notice, review)
            }
        }
    }
}
