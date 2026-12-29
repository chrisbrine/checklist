import ChecklistTestFixtures
@testable import ChecklistMediaTestFixtures
import AppKit
import ChecklistTestViews
import WebKit
import XCTest
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

/// CL-1023: the strip decides its take only while the page says that exactly this take is on the screen.
extension SharedDeskTests {
    private func sight(_ index: Int, _ state: String, next: String = "", heard: Int = 0) -> [String: String] {
        ["round": "round", "item": "item-\(index)", "target": "target-\(index)", "state": state, "next": next, "heard": String(heard)]
    }

    private func accept(_ card: StripCard) throws { card.press(.decide(card.own("accepted")), displayed: try XCTUnwrap(card.snapshot)) }

    /// A page that writes down what the app asks of it.
    private func recorder(_ session: StripSession) async throws -> WKWebView {
        let page = WKWebView(frame: CGRect(x: 0, y: 0, width: 300, height: 200))
        session.page = page
        page.loadHTMLString("""
            <title>Ready</title><script>
            var asked = []; addEventListener("checklistSight", event => asked.push(event.detail.ask + " " + event.detail.number));
            var __checklistPage = {move: step => asked.push("move " + step), refresh: () => {}};
            </script>
            """, baseURL: nil)
        try await until { page.title == "Ready" }
        return page
    }

    /// One session with its first take on the screen.
    private func withTake(of takes: Int = 1, waiting: Int = 1,
                          _ test: (StripSession, StripCard, OwnerFixture, MediaPageNetwork) async throws -> Void) async throws {
        let network = try await MediaPageNetwork(Array(repeating: .init(), count: takes))
        try await network.open(windows: 0) { _, fixture in
            fixture.device.permit(4)
            let session = StripSession()
            defer { session.clear() }
            try await test(session, open(session, fixture.client, 0, waiting: waiting), fixture, network)
        }
    }

    private func until(_ done: () -> Bool) async throws {
        let end = ContinuousClock.now + .seconds(4)
        while !done(), ContinuousClock.now < end { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertTrue(done())
    }

    func testATakeThatIsNotOnTheScreenIsNeverDecided() async throws {
        try await withTake(of: 2) { session, card, fixture, network in
            let view = HostedView(DecisionStrip(session: session))
            defer { view.close() }
            try await view.wait("the ready strip") { view.isEnabled("Accept") }
            let menu = MediaTakeCommands(card: card)
            // Away, still moving, another take, another version of this one, and a page that does not say anything.
            var other = sight(0, "shown")
            other["target"] = "target-9"
            let old = sight(0, "shown", heard: 7)
            for words in [sight(0, "away"), sight(0, "loading"), sight(0, "moving"), sight(0, "leaving"), sight(1, "shown"), other, sight(0, "shown", next: "item-1"), old, [:]] {
                _ = session.see(words)
                try accept(card)
                card.key("c")
                XCTAssertFalse(card.state.isBusy, "\(words)")
                if words != old { XCTAssertFalse(card.editing || menu.available(.keep) || menu.available(.flag), "\(words)") }
                card.editing = false
            }
            _ = session.see(sight(0, "loading"))
            let show = "Show " + (try XCTUnwrap(card.review)).displayTitle
            try await view.wait("loading details reason without false off-screen flicker") {
                view.shows("Loading details…") && !view.shows("Not on the screen.") && view.isEnabled(show) && !view.isEnabled("Accept")
            }
            _ = session.see(sight(0, "away"))
            try await view.wait("the reason and the way back") { view.shows("Not on the screen.") && view.isEnabled(show) && !view.isEnabled("Accept") }
            let page = try await recorder(session)
            try await view.press(show)
            let shown = try await page.evaluateJavaScript("asked.join()") as? String
            XCTAssertEqual(shown, "show 0")
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
            _ = session.see(sight(0, "shown"))
            try await view.wait("the buttons") { view.isEnabled("Accept") && !view.shows("Not on the screen.") }
            try accept(card)
            XCTAssertTrue(card.state.isSending)
            try await until { !card.state.isBusy }
            XCTAssertEqual(network.decisions.values.map { $0.fields["item"] }, ["item-0"])
        }
    }

    func testEveryInputInThePageMakesItsLastWordOld() async throws {
        try await withTake { session, card, _, _ in
            let browser = MediaBrowser(frame: .zero), surface = MediaSurface(project: .init(id: "p", name: "P"))
            surface.strip = session
            surface.opened(browser)
            let page = try await recorder(session)
            XCTAssertTrue(card.canPress)
            let wheel = try XCTUnwrap(CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: -40, wheel2: 0, wheel3: 0))
            browser.scrollWheel(with: try XCTUnwrap(NSEvent(cgEvent: wheel)))
            XCTAssertFalse(card.canPress)
            try accept(card)
            XCTAssertFalse(card.state.isBusy, "The page may show another take by now")
            // The app asks once the input has ended, also when the page itself has nothing to say.
            var asked: String?
            let end = ContinuousClock.now + .seconds(3)
            while asked != "look 1", ContinuousClock.now < end {
                asked = try await page.evaluateJavaScript("asked.join()") as? String
                try await Task.sleep(for: .milliseconds(20))
            }
            XCTAssertEqual(asked, "look 1")
            _ = session.see(sight(0, "shown"))
            XCTAssertFalse(card.canPress, "The page said this before it knew of the wheel")
            _ = session.see(sight(0, "shown", heard: 1))
            XCTAssertTrue(card.canPress)
            surface.end()
            XCTAssertNil(session.card)
            XCTAssertFalse(session.sees(try selection(0)), "Nothing of a closed page counts for the next one")
        }
    }

    func testANoteAnOriginalAndADecisionKeepTheirTake() async throws {
        let asking = sight(0, "away", next: "item-1")
        XCTAssertEqual(StripSession().see(asking), ["follow": "yes"], "An empty strip holds nothing back")
        try await withTake(of: 2) { session, card, _, network in
            XCTAssertEqual(session.see(sight(0, "shown")), [:])
            card.editing = true
            XCTAssertEqual(session.see(asking), ["follow": "no"])
            XCTAssertFalse(card.canPress)
            card.editing = false
            card.inspecting = true
            XCTAssertEqual(session.see(asking), ["follow": "no"])
            card.inspecting = false
            XCTAssertEqual(session.see(asking), ["follow": "yes"])
            XCTAssertFalse(card.canPress, "The next take is on its way")
            _ = session.see(sight(0, "shown"))
            card.type("Stay with the first take.")
            try accept(card)
            XCTAssertEqual(session.see(asking), ["follow": "later"])
            try await until { !card.state.isBusy }
            XCTAssertEqual(session.see(asking), ["follow": "yes"])
            XCTAssertEqual(network.decisions.values.map { $0.fields["item"] }, ["item-0"])
            XCTAssertEqual(network.decisions.values.first?.fields["note"], "Stay with the first take.")
        }
    }

    func testAfterADecisionThePageGoesOnOnlyFromTheTakeThatWasDecided() async throws {
        for (state, moves) in [("shown", "move 1"), ("away", "")] {
            try await withTake(of: 2, waiting: 2) { session, card, _, _ in
                let page = try await recorder(session)
                try accept(card)
                // The owner scrolls on while the decision is under way.
                _ = session.see(sight(0, "moving"))
                try await until { !card.state.isSending && card.state.decision.result != nil }
                try await Task.sleep(for: .milliseconds(120))
                var asked = try await page.evaluateJavaScript("asked.join()") as? String
                XCTAssertEqual(asked, "", "The page moves. Nobody pulls it to another place meanwhile")
                _ = session.see(sight(0, state))
                try await until { session.previous != nil }
                asked = try await page.evaluateJavaScript("asked.join()") as? String
                XCTAssertEqual(asked, moves, state)
                XCTAssertEqual(session.previous?.review.targetID, "target-0", "Withdraw belongs to the decided take")
            }
        }
    }

    func testAfterANoteWithoutOwnWordsThePageLooksAgain() async throws {
        try await withTake { session, card, _, _ in
            let page = try await recorder(session)
            card.editing = true
            session.released(card)
            card.editing = false
            session.released(card)
            card.inspecting = true
            session.released(card)
            card.inspecting = false
            session.released(card)
            var asked = try await page.evaluateJavaScript("asked.join()") as? String
            XCTAssertEqual(asked, "again 0,again 0", "At the end of the note and of the original")
            card.type("A begun note stays with its take.")
            session.released(card)
            asked = try await page.evaluateJavaScript("asked.join()") as? String
            XCTAssertEqual(asked, "again 0,again 0")
        }
    }

    /// A loop that is over while the page moves. An old word says that the page shows the take, and only `last` answers the newest input.
    private func loopCounts(_ picture: VerifiedThumbnail, _ session: StripSession, last: String) async throws -> Bool {
        _ = session.see(sight(0, "moving"))
        let end = Task { try await picture.settles(NSView()) { _ in true } }
        try await Task.sleep(for: .milliseconds(100))
        _ = session.see(sight(0, "shown"))
        try await Task.sleep(for: .milliseconds(100))
        _ = session.see(sight(0, last, heard: 1))
        return try await end.value
    }

    func testALoopCountsOnlyWhileItsTakeIsOnTheScreen() async throws {
        try await withTake { session, card, _, _ in
            let view = NSView(), file = try XCTUnwrap(card.review?.stripPictures.first)
            let picture = VerifiedThumbnail(file: file, client: card.client, rate: 8, play: true, onScreen: { card.isInView },
                                            isSettled: { card.canPress }, finished: { _ in })
            XCTAssertTrue(picture.isVisible(view) { _ in true })
            XCTAssertFalse(picture.isVisible(view) { _ in false }, "The strip itself is covered")
            // A small movement does not begin the loop again. It counts when the page rests and still shows the take.
            session.stirred()
            _ = session.see(sight(0, "moving"))
            XCTAssertTrue(picture.isVisible(view) { _ in true })
            var counts = try await loopCounts(picture, session, last: "shown")
            XCTAssertTrue(counts)
            counts = try await loopCounts(picture, session, last: "away")
            XCTAssertFalse(counts)
            for words in [sight(0, "away"), sight(0, "leaving"), sight(1, "shown")] {
                _ = session.see(words)
                XCTAssertFalse(picture.isVisible(view) { _ in true }, "\(words)")
            }
        }
    }
}
