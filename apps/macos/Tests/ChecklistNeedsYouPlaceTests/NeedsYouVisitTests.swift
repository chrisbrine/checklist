import ChecklistPreferences
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistEvidence
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
import ChecklistTestFixtures
@testable import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistWorkspaceWindow

@MainActor
final class NeedsYouVisitTests: XCTestCase {
    private let ask = RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID)

    private func defaults() throws -> UserDefaults {
        let name = "org.checklist.test." + UUID().uuidString, defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: name) }
        return defaults
    }

    func testOldPageChoicesCannotChangeWindowNavigationOrRecovery() throws {
        let defaults = try defaults(), other = UUID()
        defaults.set(false, forKey: "workspace.page.needs-you.primary.shared")
        defaults.set(true, forKey: "workspace.page.needs-you.\(other.uuidString).shared")
        let first = NeedsYouVisit(window: nil, defaults: defaults)
        let second = NeedsYouVisit(window: other, defaults: defaults)
        XCTAssertNil(defaults.object(forKey: "workspace.page.needs-you.primary.shared"))
        XCTAssertNil(defaults.object(forKey: "workspace.page.needs-you.\(other.uuidString).shared"))
        first.show(ask)
        let expected = first.takeCall()?.json
        first.preference.fallback(.terminated)
        XCTAssertNotNil(first.preference.reason)
        XCTAssertNil(second.preference.reason)
        XCTAssertNil(second.takeCall())
        first.preference.retry()
        first.retry()
        XCTAssertNil(first.preference.reason)
        XCTAssertEqual(first.takeCall()?.json, expected)
        XCTAssertNil(first.takeCall())
    }

    func testARevokedProjectCannotReopenFromAnAlertOrASearchOnRetry() throws {
        let visit = NeedsYouVisit(window: nil, defaults: try defaults())
        visit.show(ask)
        visit.keep([PageID("other")])
        visit.retry()
        XCTAssertNil(visit.open)
        XCTAssertNil(visit.takeCall())
        visit.list(project: "p", query: "café")
        visit.keep([PageID("other")])
        visit.retry()
        XCTAssertNil(visit.takeCall())
    }

    func testAKeyApprovalStaysInTheAppAndDoesNotOpenARequest() throws {
        let visit = NeedsYouVisit(window: nil, defaults: try defaults())
        let approval = try XCTUnwrap(OwnerInboxTarget(project: "p", kind: "approval", id: "key"))
        visit.followInbox(approval)
        XCTAssertEqual(visit.approval, approval)
        XCTAssertNil(visit.takeWish())
        XCTAssertNil(visit.takeCall())
        visit.follow(ask)
        XCTAssertNil(visit.approval)
        XCTAssertEqual(visit.takeWish(), .link(ask))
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
        XCTAssertEqual(visit.takeCall()?.json, #"{"project_id":"p","request_id":"request-1"}"#)
        XCTAssertNil(visit.takeCall())
        visit.lead(to: .tickets)
        XCTAssertEqual(visit.takeCall()?.json, #"{"segment":"tickets"}"#)
        XCTAssertNil(visit.open, "The rule found that request closed")
    }

    func testOverviewListSupersedesAnAlertAndKeepsExactProjectAndSearchDuringRecovery() throws {
        let visit = NeedsYouVisit(window: nil, defaults: try defaults())
        let exact = RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID, review: nil)
        visit.show(exact)
        visit.arrive()
        visit.list(project: "p", query: "café")
        XCTAssertNil(visit.open)
        XCTAssertNil(visit.takeWish())
        visit.retry()
        XCTAssertEqual(visit.takeCall()?.json, #"{"opens":false,"project_id":"p","query":"café","segment":"requests"}"#)
        XCTAssertNil(visit.takeCall())
        visit.list(project: "other", query: nil)
        XCTAssertEqual(visit.takeCall()?.json, #"{"opens":false,"project_id":"other","query":"","segment":"requests"}"#)
        visit.list(project: nil, query: "café")
        XCTAssertEqual(visit.takeCall()?.json, #"{"opens":false,"query":"café","segment":"requests"}"#)
        visit.show(exact)
        XCTAssertEqual(visit.takeCall()?.json, #"{"project_id":"p","request_id":"request-1"}"#)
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

    private func bridge(_ fixture: OwnerFixture, _ visit: NeedsYouVisit) -> NeedsYouBridge {
        NeedsYouBridge(fixture.client, visit: visit, links: .init(ticket: { _ in }, project: { _ in }, sheet: { _ in }))
    }

    private let shown = NeedsYouRequest(project: PageID("p"), id: PageID("request-1")), versions = NeedsYouVersions(revision: "11", form: "7")

    func testTheBridgeHandsAnEditToTheDeskAndTellsTheDraftOfAllSources() async throws {
        let fixture = try service(), visit = NeedsYouVisit(window: nil, defaults: try defaults())
        try await fixture.withSession { _ in
            let bridge = bridge(fixture, visit), page = UUID()
            XCTAssertEqual(bridge.draft, "{}")
            try await bridge.select(shown, at: versions)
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
            try await bridge.select(shown, at: versions)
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
                try await bridge.select(shown, at: versions)
                XCTAssertEqual(visit.notice, notice, review)
            }
        }
    }
}
