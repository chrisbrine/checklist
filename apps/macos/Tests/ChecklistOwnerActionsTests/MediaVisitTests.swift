@testable import ChecklistTestFixtures
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-817: what one visit of a round keeps, whatever happens to its reads, and what a new visit starts from.
@MainActor
final class MediaVisitTests: XCTestCase {
    /// What the owner sees of a visit, and the filter that stays saved.
    private struct Visit: Equatable {
        static let everyItem = ["other", "approved", "video-take"]
        var setAside = false, items = everyItem, marked: String?, filter = "", saved = "accepted"
    }

    private typealias Event = (name: String, happen: (Stage, Visit) async throws -> Void)
    private nonisolated static let header = "/v1/queries/media_round_header", list = "/v1/queries/media_item_page"

    /// Each event happens in each state of a visit, and the visit stays as it was.
    func testAVisitKeepsItsFilterAndItsItem() async throws {
        let starts: [(Visit, (Stage) async throws -> Void)] = [
            (Visit(setAside: true, marked: "video-take"), { _ in }),
            (Visit(setAside: true, marked: "other"), { try await $0.view.press("other") }),
            (Visit(items: ["approved"], filter: "accepted"), { try await $0.view.press("Use saved filter") }),
            (Visit(items: ["other", "video-take"], marked: "video-take", filter: "pending", saved: "pending"),
             { try await $0.view.pick("Pending", from: "All items") }),
        ]
        for (visit, start) in starts {
            try await open(saved: "accepted") { stages in
                try await start(stages[0])
                try await stages[0].expect(visit, after: "the start")
                for event in events {
                    try await event.happen(stages[0], visit)
                    try await stages[0].expect(visit, after: event.name)
                }
            }
        }
    }

    private var events: [Event] {[
        ("a failed header read", { stage, _ in try await stage.fail(Self.header, shows: "Request refused · STORE_UNAVAILABLE") }),
        ("a missing round", { stage, _ in try await stage.fail(Self.header, missing: true, shows: "Round unavailable") }),
        ("a failed list read", { stage, _ in try await stage.fail(Self.list, shows: "Request refused · STORE_UNAVAILABLE") }),
        ("an ended header read", { stage, _ in try await stage.endRead(of: Self.header, answered: false) }),
        ("an ended list read", { stage, _ in try await stage.endRead(of: Self.list, answered: false) }),
        ("a header read that ended after its reply", { stage, _ in try await stage.endRead(of: Self.header, answered: true) }),
        ("a list read that ended after its reply", { stage, _ in try await stage.endRead(of: Self.list, answered: true) }),
        ("a stale answer", { stage, _ in
            await stage.client.fillReads(true)
            try await stage.view.press("Refresh round")
            try await stage.view.wait("the stale answer") { stage.view.shows("Information may be out of date") }
            await stage.client.fillReads(false)
            try await stage.view.press("Refresh media")
        }),
        ("Refresh", { stage, _ in try await stage.view.press("Refresh round") }),
        ("another layout and back", { stage, visit in
            let reads = stage.network.items.count
            try await stage.view.press("Item comparison")
            try await stage.view.wait("the open item") {
                visit.marked == nil ? stage.view.shows("Choose an item") : stage.network.items.count > reads
            }
            XCTAssertEqual(stage.network.items.dropFirst(reads).last, visit.marked)
            try await stage.view.press("Back to cards")
        }),
    ]}

    /// The project reads its review types and the count after each media change.
    func testAProjectReadThatEndsAfterItsReplyKeepsTheVisit() async throws {
        try await open(saved: "accepted") { stages in
            for path in ["/v1/queries/media_navigation", "/v1/workspace"] {
                let counts = stages[0].network.reads
                try await stages[0].endRead(of: path, answered: true) { stages[0].network.send(family: "media_round") }
                try await stages[0].view.wait("another count") { stages[0].network.reads > counts }
                try await stages[0].expect(Visit(setAside: true, marked: "video-take"), after: "an ended read of \(path)")
            }
        }
    }

    func testADecisionKeepsTheVisit() async throws {
        for visit in [Visit(setAside: true, marked: "video-take"), Visit(items: ["other"], filter: "pending", saved: "pending")] {
            try await open(saved: visit.saved) { stages in
                let stage = stages[0], view = stage.view
                try await stage.decide()
                try await stage.expect(visit, after: "the decision")
                try await view.press("Item comparison")
                try await view.wait("the decided item, still open") { stage.network.items.last == "video-take" }
                guard visit.setAside else { return }
                let reads = stage.network.items.count
                try await view.press("Directions")
                try await view.wait("the decided item in the changed list") { stage.network.items.count > reads && !view.shows("Choose an item") }
            }
        }
    }

    /// The Round and Review type pickers start a new visit. It has the take only while the take waits, and not after another type.
    func testANewVisitStartsFromTheSavedFilter() async throws {
        try await open(saved: "accepted") { stages in
            let stage = stages[0], view = stage.view
            try await view.press("other")
            stage.network.takes.add(2)
            stage.network.send(family: "media_round")
            try await view.wait("the new count") { view.value(of: "Media review") == "1 review waits for your decision, with 2 items" }
            try await stage.leaveAndReturn()
            try await stage.expect(Visit(setAside: true, marked: "video-take"), after: "another round and back")
            try await view.pick("Still", from: "Video")
            try await view.wait("the still round") { stage.network.lists.last?.contains("still-round") == true }
            try await view.pick("Video", from: "Still")
            try await view.pick("video scene", from: "Choose a round")
            try await stage.expect(Visit(items: ["approved"], filter: "accepted"), after: "another type and back")
        }
        try await open(saved: "pending") { stages in
            try await stages[0].decide()
            try await stages[0].leaveAndReturn()
            try await stages[0].expect(Visit(items: ["other"], filter: "pending", saved: "pending"), after: "a decision, another round and back")
        }
    }

    func testAnotherWindowDoesNotChangeAVisit() async throws {
        try await open(saved: "accepted", windows: 2) { stages in
            try await stages[1].view.press("other")
            try await stages[1].view.pick("Pending", from: "All items")
            try await stages[1].expect(Visit(items: ["other", "video-take"], marked: "other", filter: "pending", saved: "pending"),
                                       after: "its own filter and item")
            try await stages[0].view.press("Refresh round")
            try await stages[0].expect(Visit(setAside: true, marked: "video-take", saved: "pending"), after: "another window's filter and item")
        }
    }

    /// Both reads of a longer list would find that the filter hides the take. Only the first one may set it aside.
    func testMoreItemsDoNotSetTheFilterAsideAgain() async throws {
        let network = MediaLiveNetwork()
        network.long.add(true)
        network.hold("/v1/queries/media_item_counts")
        try await open(saved: "accepted", network, opens: false) { stages in
            let stage = stages[0], view = stage.view
            try await view.wait("the check of the filter") { network.heldReads == 1 }
            try await view.press("Load more items")
            try await view.wait("the second page") { view.isEnabled("a") }
            try await stage.settle()
            network.release()
            try await view.wait("the notice") { view.shows(MediaReviewRouteTests.filterNotice) }
            try await stage.settle()
            try await view.press("Use saved filter")
            try await stage.expect(Visit(items: ["approved"], filter: "accepted"), after: "Use saved filter")
        }
    }

    /// The owner can change the list before the first one is there. A picked filter is never set aside. Another option is no filter.
    func testOnlyAPickedFilterEndsTheCheck() async throws {
        let picked = Visit(items: [], filter: "needs_look", saved: "needs_look")
        try await openWithHeldList(expecting: picked) { try await $0.view.pick("Needs Look", from: "Accepted") }
        try await openWithHeldList(expecting: Visit(setAside: true, marked: "video-take")) { stage in
            try await stage.view.press("Item comparison")
            try await stage.view.press("Directions")
            try await stage.view.press("Back to cards")
        }
    }

    private func openWithHeldList(expecting visit: Visit, _ act: (Stage) async throws -> Void) async throws {
        let network = MediaLiveNetwork()
        network.hold(Self.list)
        try await open(saved: "accepted", network, opens: false) { stages in
            try await stages[0].view.wait("the first list read") { network.heldReads == 1 }
            try await act(stages[0])
            network.release()
            try await stages[0].expect(visit, after: "the change")
        }
    }

    /// Opens Media review on the waiting take, in each window.
    private func open(saved: String, windows count: Int = 1, _ network: MediaLiveNetwork = MediaLiveNetwork(), opens: Bool = true,
                      _ test: ([Stage]) async throws -> Void) async throws {
        var options = MediaListOptions()
        options.disposition = saved
        UserDefaults.standard.set(try JSONEncoder().encode(options), forKey: Stage.key)
        defer { UserDefaults.standard.removeObject(forKey: Stage.key) }
        try await network.open(windows: count) { windows in
            let stages = try windows.map { Stage(network: network, view: $0.view, client: try XCTUnwrap($0.model.client)) }
            for stage in stages { try await stage.view.press("Media review") }
            for stage in stages where opens { try await stage.view.wait("the marked take") { stage.view.isSelected("video-take") } }
            try await test(stages)
        }
    }

    @MainActor private struct Stage {
        static let key = "media-list:p:video"
        let network: MediaLiveNetwork, view: HostedView, client: ChecklistClient

        func expect(_ visit: Visit, after event: String, line: UInt = #line) async throws {
            try await settle()
            let items = (Visit.everyItem + ["a", "b"]).filter(view.isEnabled)
            let options = try UserDefaults.standard.data(forKey: Self.key).map { try JSONDecoder().decode(MediaListOptions.self, from: $0) }
            let filter = MediaTakeNetwork.filter(network.lists.last ?? "")["dispositions"].array.first?.string ?? ""
            XCTAssertEqual(Visit(setAside: view.shows(MediaReviewRouteTests.filterNotice), items: items, marked: items.first(where: view.isSelected),
                                 filter: filter, saved: options?.disposition ?? ""), visit, "After \(event)", line: line)
        }

        func settle() async throws {
            while !(try await network.isQuiet()) {}
            try await view.wait("the layout") { true }
        }

        func fail(_ path: String, missing: Bool = false, shows text: String) async throws {
            let record = missing ? network.missing : network.failing
            record.add(path)
            try await view.press("Refresh media")
            try await view.wait("“\(text)”") { view.shows(text) }
            record.add(nil)
            try await view.press("Refresh media")
        }

        /// A media change ends a running read, before its reply or after it. The read runs again.
        func endRead(of path: String, answered: Bool, start: (() -> Void)? = nil) async throws {
            let before = network.heldReads
            let change = ResourceInvalidation(id: UUID().uuidString, projectID: "p", entityID: "x", entityKind: "media_round",
                                              kind: "updated", revision: 1, occurredAt: nil, delivery: nil)
            network.hold(path)
            if let start { start() } else { try await view.press("Refresh media") }
            try await view.wait("a running read") { network.heldReads == before + 1 }
            if answered {
                await client.endAnsweredReads(of: path, sending: { network.release(from: before) }, by: { $0.invalidateProjections(for: [change]) })
            } else {
                await client.invalidateProjections(for: [change])
                try await view.wait("the repeated read") { network.heldReads == before + 2 }
                network.release(from: before)
            }
        }

        func decide() async throws {
            network.decided.add("video-take")
            network.takes.add(0)
            network.send(family: "media_round")
            try await view.wait("the new count") { view.value(of: "Media review") == "No review waits for your decision" }
        }

        func leaveAndReturn() async throws {
            try await view.pick("second-scene", from: "video scene")
            try await view.wait("the second round") { network.lists.last?.contains("second-round") == true }
            try await view.pick("video scene", from: "second-scene")
        }
    }
}

private extension ChecklistClient {
    /// With 64 running reads, the next one gets a stale answer at once.
    func fillReads(_ full: Bool) {
        guard let scope = binding?.scope, let url = URL(string: "https://localhost/full") else { return }
        for index in 0..<64 {
            let key = ProjectionKey(installation: scope, query: .init(url: url, projectID: "full", generation: "\(index)"))
            reads[key] = full ? ActiveRead(id: UUID(), task: Task { throw CancellationError() }) : nil
        }
    }
}
