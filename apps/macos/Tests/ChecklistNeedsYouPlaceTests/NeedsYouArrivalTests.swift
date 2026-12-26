import XCTest
@testable import ChecklistEvidence
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistOwner
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

/// Open requests on several pages. The native route goes by project and ID, the shared one starts with the newest.
private final class LongList: @unchecked Sendable {
    let count: Int
    let blocks: Set<Int>
    let state: String
    /// So many next pages answer that the list changed.
    let resets: Int
    let isBroken: Bool
    let asked = Record<String>()

    init(_ count: Int, blocks: Set<Int> = [], state: String = "pending", resets: Int = 0, isBroken: Bool = false) {
        (self.count, self.blocks, self.state, self.resets, self.isBroken) = (count, blocks, state, resets, isBroken)
    }

    static func id(_ number: Int) -> String { String(format: "request-%03d", number) }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        if ["/v1/workspace", "/v1/owner/web/v1/workspace"].contains(request.path) {
            list(request, reply, isShared: request.path != "/v1/workspace")
            return true
        }
        if request.path.hasPrefix("/v1/projects/p/requests/") {
            OwnerFixture.respond(reply, data: ["request": requestRow(withReview: false).merging(["id": request.path.split(separator: "/").last.map(String.init) ?? "", "state": state]) { $1 }])
            return true
        }
        guard request.path == "/v1/tickets" else { return false }
        OwnerFixture.respond(reply, data: ["schema_version": 1, "tickets_page": ["human_task_count": 0, "next_cursor": NSNull(), "has_more": false, "tasks": []]])
        return true
    }

    private func list(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, isShared: Bool) {
        if isBroken { return reply.json(500, ["error": ["code": "INTERNAL"]]) }
        let items = URLComponents(string: "?" + (request.query ?? ""))?.queryItems ?? [], cursor = items.first { $0.name == "cursor" }?.value
        let start = cursor.flatMap { Int($0.dropFirst(6)) } ?? 0
        if start > 0, asked.add("next") <= resets {
            return reply.json(409, ["error": ["code": "CURSOR_RESET", "details": ["reason": "scope_or_window_changed"]]])
        }
        let order = count == 0 ? [] : isShared ? Array((1...count).reversed()) : Array(1...count)
        let rows = Array(order.dropFirst(start).prefix(50)), next: Any = start + 50 < count ? "after-\(start + 50)" : NSNull()
        OwnerFixture.respond(reply, data: isShared ? shared(rows, next) : native(rows, next))
    }

    private func native(_ rows: [Int], _ next: Any) -> [String: Any] {
        let list = rows.map { fixtureEntry("request", Self.id($0)).merging(["blocking": blocks.contains($0)]) { $1 } }
        return ["owner_inbox": ["version": 1, "status": "open", "actionable_count": count, "has_more": next is String, "next_cursor": next, "rows": list]]
    }

    private func shared(_ rows: [Int], _ next: Any) -> [String: Any] {
        ["schema_version": 1, "has_more": next is String, "next_cursor": next, "open_count": String(count),
         "rows": rows.map { ["id": Self.id($0), "project_id": "p", "kind": "request", "blocking": blocks.contains($0)] }]
    }
}

@MainActor
final class NeedsYouArrivalTests: XCTestCase {
    private func request(_ number: Int) -> NeedsYouRequest { .init(project: PageID("p"), id: PageID(LongList.id(number))) }

    private func visit() throws -> NeedsYouVisit {
        let name = "org.checklist.test." + UUID().uuidString, defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: name) }
        return NeedsYouVisit(window: nil, defaults: defaults)
    }

    private func arrival(_ list: LongList, shared: Bool, visible: Set<OpaqueID>? = nil, open: NeedsYouRequest? = nil) async throws -> NeedsYouArrival? {
        let fixture = try OwnerFixture { request, reply, _ in list.respond(request, reply) }, visit = try visit()
        visit.open = open?.target
        var found: NeedsYouArrival?
        try await fixture.withSession { _ in found = await visit.arrival(fixture.client, visible: visible, shared: shared) }
        return found
    }

    // MARK: - The rule

    private func rule(_ rows: [(Int, Bool)], count: Int? = nil, tickets: Int = 0, kept: Int? = nil, hidden: Set<Int> = []) async throws -> NeedsYouArrival {
        let hidden = Set(hidden.map(request)), rows = rows.map { (request: request($0.0), blocks: $0.1) }
        return try await .find(kept: kept.map(request), sees: { !hidden.contains($0) }, tickets: { tickets }) { _ in
            NeedsYouWaiting(rows, count: count ?? rows.count, next: nil)
        }
    }

    func testEachRowOfTheRuleForTheCount() async throws {
        let cases: [(String, NeedsYouArrival, NeedsYouArrival)] = [
            ("still open in this window", try await rule([(1, false), (2, false)], tickets: 3, kept: 2), .request(request(2))),
            ("exactly one", try await rule([(1, false)], tickets: 3), .request(request(1))),
            ("the first that blocks work", try await rule([(1, false), (2, true), (3, true)]), .row(request(2))),
            ("else the first", try await rule([(1, false), (2, false)], tickets: 9), .row(request(1))),
            ("one row of many", try await rule([(1, false)], count: 60), .row(request(1))),
            ("Your tickets", try await rule([], tickets: 2), .tickets),
            ("nothing needs you", try await rule([]), .list),
            ("a blocker that this window may not read", try await rule([(1, true), (2, false)], hidden: [1]), .row(request(2))),
            ("only requests that this window may not read", try await rule([(1, true)], hidden: [1]), .list),
        ]
        for (name, found, wanted) in cases { XCTAssertEqual(found, wanted, name) }
    }

    func testACursorThatComesTwiceEndsTheSearch() async throws {
        var reads = 0
        let found = try await NeedsYouArrival.find(kept: nil, sees: { _ in true }, tickets: { 0 }) { _ in
            reads += 1
            return NeedsYouWaiting([(request: self.request(1), blocks: false)], count: 60, next: "same")
        }
        XCTAssertEqual(found, .row(request(1)))
        XCTAssertEqual(reads, 2)
    }

    // MARK: - With the pages of both routes

    /// The sidebar, ⌘2 and the Dock menu all end in this read.
    func testTheFirstBlockerIsFoundOnTheSecondPageOfTheListThatIsShown() async throws {
        let late = LongList(60, blocks: [51]), early = LongList(60, blocks: [10]), both = LongList(60, blocks: [10, 51]), none = LongList(60)
        for (list, native, shared) in [(late, 51, 51), (early, 10, 10), (both, 10, 51), (none, 1, 60)] {
            let nativeRow = try await arrival(list, shared: false), sharedRow = try await arrival(list, shared: true)
            XCTAssertEqual(nativeRow, .row(request(native)))
            XCTAssertEqual(sharedRow, .row(request(shared)))
        }
        let long = try await arrival(LongList(230, blocks: [201]), shared: false)
        XCTAssertEqual(long, .row(request(201)))
    }

    func testARequestOfThisWindowComesBackOnlyWhileItIsOpenAndInScope() async throws {
        for shared in [false, true] {
            for (state, wanted) in [("pending", NeedsYouArrival.request(request(3))), ("answered", .row(request(shared ? 60 : 1))), ("canceled", .row(request(shared ? 60 : 1)))] {
                let found = try await arrival(LongList(60, state: state), shared: shared, open: request(3))
                XCTAssertEqual(found, wanted, "\(state), shared \(shared)")
            }
            let gone = try await arrival(LongList(60), shared: shared, visible: ["q".opaqueID], open: request(3))
            XCTAssertEqual(gone, .list, "The window may not read that project any more")
        }
    }

    func testAListThatChangesBetweenItsPagesIsReadOnceMore() async throws {
        let once = try await arrival(LongList(60, blocks: [51], resets: 1), shared: false)
        XCTAssertEqual(once, .row(request(51)))
        let always = try await arrival(LongList(60, blocks: [51], resets: 9), shared: false)
        XCTAssertNil(always)
    }

    func testAFailedReadIsNoEmptyInbox() async throws {
        for shared in [false, true] {
            let empty = try await arrival(LongList(0), shared: shared), broken = try await arrival(LongList(60, isBroken: true), shared: shared)
            XCTAssertEqual(empty, .list)
            XCTAssertNil(broken)
        }
        let visit = try visit(), before = request(3).target
        visit.show(before)
        _ = visit.takeCall()
        visit.lead(to: nil)
        XCTAssertEqual(visit.notice, "Checklist could not read what needs you. Try again.")
        XCTAssertEqual(visit.open, before, "The window stays as it is")
        XCTAssertNil(visit.takeCall())
        visit.lead(to: .list)
        XCTAssertNil(visit.open)
        XCTAssertEqual(visit.link?.arrival, .requests)
        XCTAssertEqual(visit.takeCall()?.call?.json, #"{"opens":false,"segment":"requests"}"#)
    }
}
