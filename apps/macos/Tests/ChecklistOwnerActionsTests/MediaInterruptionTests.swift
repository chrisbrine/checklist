@testable import ChecklistTestFixtures
import SwiftUI
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-817: a change during a running media read never leaves the tab, the round or the list empty or stale.
@MainActor
final class MediaInterruptionTests: XCTestCase {
    /// These can change media, as can a family of a newer server or none. A changed grant hides media until it is read again.
    private let media: [String?] = ["media_round", "media_review_context", "media_review_type", "media_intake", "project",
                                    "request", "import_receipt", "family_of_a_newer_server", nil, "grant"]

    override func tearDown() async throws { UserDefaults.standard.removeObject(forKey: "media-list:p:video") }

    func testNoChangeEndsTheVisitDuringTheCountRead() async throws {
        let network = MediaLiveNetwork()
        try await network.open { windows in
            let window = windows[0], view = window.view
            try await view.press("Media review")
            try await view.wait("the round") { view.shows("video scene") && view.isEnabled("video-take") }
            network.takes.add(2)
            network.hold("/v1/workspace")
            network.send(family: "media_round")
            try await view.wait("a running count read") { network.heldReads == 1 }
            try await sendOthers(network, to: window)
            network.release()
            try await view.wait("the new count") { view.value(of: "Media review") == "1 review waits for your decision, with 2 items" }
            XCTAssertEqual(network.reads, 2, "A change that moves no take causes no read")

            network.hold("/v1/workspace")
            network.send(family: "media_round")
            try await view.wait("a running count read") { network.heldReads == 2 }
            for (index, family) in media.enumerated() {
                network.takes.add(index + 3)
                network.send(family: family)
                try await view.wait("one more read after \(family ?? "no family")") { network.heldReads == index + 3 }
                XCTAssertNotNil(window.choice.media, "\(family ?? "no family") took the owner out of Media review")
                XCTAssertTrue(family == "grant" || (view.isEnabled("Media review") && view.shows("video scene")))
            }
            try await endReadWithoutAChange(network, in: window)
            network.release(from: 1)
            try await view.wait("the last count and the round") {
                view.value(of: "Media review") == "1 review waits for your decision, with \(media.count + 2) items" && view.shows("video scene")
            }
        }
    }

    /// Media review reads the round's header to find the take, and the round reads it again.
    func testNoChangeStopsARoundFromOpening() async throws {
        for free in [0, 1] { try await assertOpens(holding: "/v1/queries/media_round_header", after: free) }
    }

    func testNoChangeLeavesTheItemsEmptyOrHidesTheTakeSilently() async throws {
        try save(filter: "accepted")
        try await assertOpens(holding: "/v1/queries/media_item_page", shows: { $0.shows(MediaReviewRouteTests.filterNotice) })
    }

    private func save(filter: String) throws {
        var saved = MediaListOptions()
        saved.disposition = filter
        UserDefaults.standard.set(try JSONEncoder().encode(saved), forKey: "media-list:p:video")
    }

    /// Opens Media review twice with one held read: once with every other change, once with each media change in turn.
    private func assertOpens(holding path: String, after free: Int = 0, shows: (HostedView) -> Bool = { _ in true }) async throws {
        let network = MediaLiveNetwork()
        try await network.open { windows in
            let window = windows[0], view = window.view
            network.hold(path, after: free)
            try await view.press("Media review")
            try await view.wait("a running read") { network.heldReads == 1 }
            try await sendOthers(network, to: window)
            XCTAssertEqual(network.heldReads, 1, "Another change must not end or repeat the read")
            network.release()
            try await view.wait("the round, its cards and the marked take") {
                view.shows("video scene") && view.isSelected("video-take") && shows(view)
            }
            window.choice.media = nil
            try await view.wait("the tickets") { !view.shows("video scene") }
            network.hold(path, after: free)
            try await view.press("Media review")
            // The page that was left can still ask for its round once.
            try await view.wait("a running read") { network.heldReads >= 2 }
            for (index, family) in media.enumerated() {
                let before = network.heldReads
                network.titles.add("scene \(index)")
                network.send(family: family)
                try await view.wait("a new read after \(family ?? "no family")") { network.heldReads > before }
            }
            try await endReadWithoutAChange(network, in: window)
            network.release(from: 1)
            try await view.wait("the current round, its cards and the marked take") {
                view.shows("scene \(media.count - 1)") && view.isSelected("video-take") && shows(view)
            }
        }
    }

    private func sendOthers(_ network: MediaLiveNetwork, to window: LiveWindow) async throws {
        let before = window.model.invalidationID
        for project in ["p", "q"] { for family in MediaLiveNetwork.otherFamilies { network.send(family: family, project: project) } }
        network.send(family: "media_round", project: "q")
        network.send("backup_created", family: nil, project: nil)
        try await window.view.wait("the changes") { window.model.invalidationID != before }
        try await Task.sleep(for: .milliseconds(700))
    }

    /// An owner command can end every read of its project without any change on the stream.
    private func endReadWithoutAChange(_ network: MediaLiveNetwork, in window: LiveWindow) async throws {
        let before = network.heldReads
        await window.model.client?.invalidateProjections(project: "p")
        try await window.view.wait("a new read after a command") { network.heldReads > before }
    }

    /// A list that failed has not shown whether the saved filter hides the take.
    func testTheSavedFilterIsCheckedAfterAFailedList() async throws {
        let network = MediaLiveNetwork()
        try save(filter: "accepted")
        try await network.open { windows in
            let view = windows[0].view
            network.failing.add("/v1/queries/media_item_page")
            try await view.press("Media review")
            try await view.wait("the failed list") { view.texts.contains { $0.contains("STORE_UNAVAILABLE") } }
            network.failing.add(nil)
            try await view.press("Refresh round")
            try await view.wait("the notice and the take") { view.shows(MediaReviewRouteTests.filterNotice) && view.isSelected("video-take") }
        }
    }

    func testTwoWindowsOnOneRoundBothFollowAChange() async throws {
        let network = MediaLiveNetwork()
        try await network.open(windows: 2) { windows in
            for window in windows { try await window.view.press("Media review") }
            for window in windows { try await window.view.wait("the marked take") { window.view.isSelected("video-take") } }
            network.titles.add("new scene")
            network.send(family: "media_round")
            for window in windows { try await window.view.wait("the changed round") { window.view.shows("new scene") } }
        }
    }

    func testEveryLayoutShowsTheItemThatTheOwnerChose() async throws {
        let network = MediaLiveNetwork()
        try await network.open { windows in
            let view = windows[0].view
            try await view.press("Media review")
            try await view.wait("the marked take") { view.isSelected("video-take") }
            try await view.wait("the cards' own items") { Set(network.items).count == 3 }
            let own = network.items.count
            try await view.press("other")
            try await view.press("Item comparison")
            try await view.wait("the chosen card's item") { network.items.count > own }
            try await view.press("Cards")
            try await view.press("approved, Accepted")
            try await view.wait("the chosen item") { network.items.last == "approved" }
            let lists = network.lists.count, reads = network.items.count
            try await view.press("Directions")
            try await view.wait("the changed list") { network.lists.count > lists }
            try await Task.sleep(for: .milliseconds(500))
            XCTAssertTrue(network.items.dropFirst(reads).allSatisfy { $0 == "approved" }, "A changed list option keeps the item: \(network.items)")
            try await view.press("Back to cards")
            try await view.wait("the chosen card") { view.isSelected("approved") }
            try await view.press("Closer look…")
            try await view.wait("the first card's mark") { view.isSelected("other") }
        }
    }

    func testKeepSelectedOpensTheMarkedCard() async throws {
        for (pick, marked) in [(nil, "video-take"), ("other", "other")] as [(String?, String)] {
            let network = MediaLiveNetwork()
            try await network.open { windows in
                let view = windows[0].view
                try await view.press("Media review")
                try await view.wait("the marked take") { view.isSelected("video-take") }
                if let pick { try await view.press(pick) }
                try await view.wait("the marked card") { view.isSelected(marked) }
                // The cards in view read their own items first.
                try await Task.sleep(for: .milliseconds(500))
                let reads = network.items.count
                try await view.press("Keep selected…")
                try await view.wait("its review") { network.items.count > reads }
                XCTAssertEqual(Set(network.items.dropFirst(reads)), [marked])
            }
        }
    }

    func testAnItemThatTheOwnerDecidesKeepsTheOwnersFilter() async throws {
        let network = MediaLiveNetwork()
        try save(filter: "pending")
        try await network.open { windows in
            let api = MediaClient(client: try XCTUnwrap(windows[0].model.client), project: "p")
            let view = HostedView(MediaTypeWorkspace(api: api, typeID: "video", refresh: UUID(), openTicket: { _ in }, entry: .rounds))
            defer { view.close() }
            try await view.pick("video scene", from: "Choose a round")
            try await view.press("other")
            network.decided.add("other")
            let lists = network.lists.count
            try await view.press("Refresh round")
            try await view.wait("the reloaded list") { network.lists.count > lists && !view.isEnabled("other") }
            try await Task.sleep(for: .milliseconds(500))
            XCTAssertFalse(view.isEnabled("approved"), "The owner's filter was set aside")
        }
    }
}
