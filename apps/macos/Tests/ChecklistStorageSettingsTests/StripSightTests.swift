import AppKit
import ChecklistTestViews
import WebKit
import XCTest
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

/// CL-1023: the strip decides its take only while the page says that exactly this take is on the screen.
extension SharedDeskTests {
    private func sight(_ index: Int, _ state: String, next: String = "") -> [String: String] {
        ["round": "round", "item": "item-\(index)", "target": "target-\(index)", "state": state, "next": next]
    }

    private func accept(_ card: StripCard) throws { card.press(.decide(card.own("accepted")), displayed: try XCTUnwrap(card.snapshot)) }

    /// A page that writes down what the app asks of it.
    private func recorder(_ session: StripSession) async throws -> WKWebView {
        let page = WKWebView(frame: CGRect(x: 0, y: 0, width: 300, height: 200))
        session.page = page
        page.loadHTMLString("""
            <title>Ready</title><script>
            var asked = []; addEventListener("checklistSight", event => asked.push(event.detail));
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
            for words in [sight(0, "away"), sight(0, "moving"), sight(1, "shown"), other, sight(0, "shown", next: "item-1"), [:]] {
                _ = session.see(words)
                try accept(card)
                card.key("c")
                XCTAssertFalse(card.state.isBusy || card.editing || menu.available(.keep) || menu.available(.flag), "\(words)")
            }
            _ = session.see(sight(0, "away"))
            let show = "Show " + (try XCTUnwrap(card.review)).displayTitle
            try await view.wait("the reason and the way back") { view.shows("Not on the screen.") && view.isEnabled(show) && !view.isEnabled("Accept") }
            let page = try await recorder(session)
            try await view.press(show)
            let shown = try await page.evaluateJavaScript("asked.join()") as? String
            XCTAssertEqual(shown, "show")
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
            while asked != "look", ContinuousClock.now < end {
                asked = try await page.evaluateJavaScript("asked.join()") as? String
                try await Task.sleep(for: .milliseconds(20))
            }
            XCTAssertEqual(asked, "look")
            _ = session.see(sight(0, "shown"))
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

    func testALoopCountsOnlyWhileItsTakeIsOnTheScreen() async throws {
        try await withTake { session, card, _, _ in
            let view = NSView(), file = try XCTUnwrap(card.review?.stripPictures.first)
            let picture = VerifiedThumbnail(file: file, client: card.client, rate: 8, play: true, onScreen: { card.canPress }, finished: { _ in })
            XCTAssertTrue(picture.isVisible(view) { _ in true })
            XCTAssertFalse(picture.isVisible(view) { _ in false }, "The strip itself is covered")
            for words in [sight(0, "away"), sight(0, "moving"), sight(1, "shown")] {
                _ = session.see(words)
                XCTAssertFalse(picture.isVisible(view) { _ in true }, "\(words)")
            }
        }
    }
}
