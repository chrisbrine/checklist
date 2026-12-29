import ChecklistTestSurface
import ChecklistTestViews
import ChecklistTransport
import WebKit
import XCTest
@testable import ChecklistSharedWeb

/// The page of another module in the real web view, with the signed bundle.
extension WebPageTests {
    /// A detached document can paint, but live updates start only in a visible window.
    @MainActor
    func liveWindow(_ page: WKWebView) throws -> MovieWindow {
        let window = MovieWindow(contentRect: page.frame, styleMask: .borderless, backing: .buffered, defer: false)
        try window.host(page)
        return window
    }

    @MainActor
    func waitForSubscription(_ host: DesktopHost) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while !host.stream.subscribed, ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertTrue(host.stream.subscribed)
    }

    @MainActor
    private func board(_ service: BoardService) throws -> (DesktopHost, BoardSurface, MediaBrowser, MovieWindow) {
        let bundle = try builtPage(), (host, surface) = try PageSurfaceTests.open(service, bundle: bundle)
        host.onFailure = { XCTFail($0.rawValue) }
        let pin = try Data(contentsOf: bundle.root.appendingPathComponent("asset-manifest.json")).sha256
        let page = try XCTUnwrap(host.start(pin: pin) as? MediaBrowser)
        page.frame = CGRect(x: 0, y: 0, width: 1100, height: 740)
        return (host, surface, page, try liveWindow(page))
    }

    private func shows(_ project: String) -> String { "document.querySelector('#list')?.innerText.includes('Question of \(project)') === true" }

    @MainActor
    func testPageOfAnotherModuleOpensAndAsksOnlyItsOwnRequests() async throws {
        let (host, surface, page, window) = try board(BoardService())
        defer { host.close(); window.close() }
        try await wait(shows("a") + " && " + shows("b"), in: page)
        XCTAssertEqual(page.accessibilityLabel(), "Board")
        let port = try await page.callAsyncJavaScript("""
            const refused = async (kind, args) => { try { await __checklistHost.request(kind, args); return false; } catch { return true; } };
            return [location.hash === "#surface=inbox", __checklistHost.capabilities.join() === "chrome,place,typed",
              await refused("native_page", {}),
              await refused("proposal", {}), await refused("selection", {}), await refused("typed", {field: "q"}),
              await refused("typed", {field: "q", value: "x", method: "sign"}), await refused("typed", {field: "q", value: 1}),
              await refused("typed", {field: "q", value: "x".repeat(65537)}), await refused("read", {path: "/v1/projects", validator: ""})];
            """, contentWorld: .page) as? [Bool]
        XCTAssertEqual(port, Array(repeating: true, count: 10))
        XCTAssertTrue(surface.asked.isEmpty)
        try await verifyPress(page, surface)
        try await verifyFullQueue(page, surface)
        XCTAssertTrue(host.ready && !host.closed)
    }

    /// A script alone opens nothing. The app then offers the same action itself.
    @MainActor
    private func verifyPress(_ page: MediaBrowser, _ surface: BoardSurface) async throws {
        let ask = "return (await __checklistHost.request('open_ticket', {task_id: 't'})).offered ?? 'done'"
        let first = try await page.callAsyncJavaScript(ask, contentWorld: .page) as? String
        XCTAssertEqual(first, "native")
        XCTAssertEqual(surface.offered, ["open_ticket"])
        XCTAssertTrue(surface.asked.isEmpty)
        page.press.genuine = { _ in true }
        let event = try XCTUnwrap(NSEvent.mouseEvent(with: .leftMouseDown, location: .zero, modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: 0, context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
        page.press.began(event)
        for expected in ["done", "native"] {
            let answer = try await page.callAsyncJavaScript(ask, contentWorld: .page) as? String
            XCTAssertEqual(answer, expected)
        }
        XCTAssertEqual(surface.asked.map(\.kind), ["open_ticket"])
    }

    /// Typed text goes over although 32 requests wait, with the view and the number that the host knows.
    @MainActor
    private func verifyFullQueue(_ page: MediaBrowser, _ surface: BoardSurface) async throws {
        let result = try await page.callAsyncJavaScript("""
            for (let i = 0; i < 32; i++) void checklistDesktop.request("slow").catch(() => {});
            const typed = await __checklistHost.request("typed", {field: "q", value: "é"});
            let refused = false;
            try { await checklistDesktop.request("read", {path: "/v1/projects", validator: ""}); } catch { refused = true; }
            return [typed.state, String(refused), typed.number];
            """, contentWorld: .page) as? [String]
        XCTAssertEqual(result?.prefix(2), ["held", "true"])
        let last = try XCTUnwrap(surface.asked.last)
        XCTAssertEqual([last.text("field"), last.text("value"), String(last.number)], ["q", "é", result?.last])
    }

    /// The surface can still work for a project when it leaves the window. The page hears nothing about it, and the other goes on.
    @MainActor
    func testARequestOfAProjectThatLeftIsNotAnswered() async throws {
        let (host, surface, page, window) = try board(BoardService())
        defer { surface.reading = {}; host.close(); window.close() }
        try await wait(shows("a") + " && " + shows("b"), in: page)
        surface.reading = { host.end("a") }
        let told = try await page.callAsyncJavaScript("""
            const answer = async project => { try { await __checklistHost.request("show", {project_id: project}); return "answered"; } catch { return "refused"; } };
            return [await answer("a"), await answer("a"), await answer("b"), await answer("secret")];
            """, contentWorld: .page) as? [String]
        XCTAssertEqual(told, ["refused", "refused", "answered", "refused"])
        XCTAssertEqual(surface.asked.map { $0.text("project_id") }, ["a", "b"], "Only a project of the window reaches the surface")
    }

    @MainActor
    func testTheAppKeepsOnlyTheNoteThatTheSurfaceBuilt() async throws {
        let (host, _, page, window) = try board(BoardService())
        defer { host.close(); window.close() }
        var kept: [String] = []
        host.keep = { kept.append($0) }
        try await wait(shows("a") + " && " + shows("b"), in: page)
        for note in [#"{"list":"open","answer":"secret plan"}"#, #"{"list":"secret plan"}"#, "secret plan"] {
            _ = try await page.callAsyncJavaScript("await __checklistHost.request('place', {place: note}); return true", arguments: ["note": note], contentWorld: .page)
        }
        XCTAssertEqual(kept, [#"{"list":"open"}"#])
    }

    /// An alert can come before the web view, while it loads and later. The page gets every call once and in order.
    @MainActor
    func testCallsWaitUntilThePageStandsOnTheScreen() async throws {
        let content = WKUserContentController(), commands = PageCommands()
        content.addUserScript(.init(source: """
            globalThis.calls = [];
            const recorder = {select: chosen => calls.push(chosen)};
            Object.defineProperty(globalThis, "__checklistPage", {get: () => recorder, set: () => {}});
            """, injectionTime: .atDocumentStart, forMainFrameOnly: true))
        commands.ask(.select, "1")
        let (host, page) = try start(Fixture(), content: content)
        host.onOpen = { commands.opened() }
        let window = try liveWindow(page)
        defer { host.close(); window.close() }
        commands.page = page
        commands.ask(.select, "2")
        _ = try await projectBounds(page)
        commands.ask(.select, "3")
        try await wait("calls.join() === '1,2,3'", in: page)
    }

    @MainActor
    func testRevokedProjectLeavesTheOpenPageAndTheOtherStays() async throws { try await loseProject(whileAway: false) }

    /// The first read after the loss fails. The page is shown all the same, and the rows of the project are gone.
    @MainActor
    func testRevokedProjectLeavesThePageAlsoWhenNothingCanBeRead() async throws { try await loseProject(whileAway: true) }

    @MainActor
    private func loseProject(whileAway isAway: Bool) async throws {
        let service = BoardService(), (host, _, page, window) = try board(service)
        defer { host.close(); window.close() }
        try await wait(shows("a") + " && " + shows("b"), in: page)
        _ = try await page.evaluateJavaScript("window.sameDocument = true")
        await service.show(["b"])
        if isAway { await service.goAway() }
        let event = Data(#"{"event_id":"private","project_id":"a","kind":"grant_revoked"}"#.utf8)
        host.stream.receive([try JSONDecoder().decode(ResourceInvalidation.self, from: event)], reset: false)
        XCTAssertEqual(page.alphaValue, 0, "The rows of the project are still in sight")
        try await wait("!(\(shows("a"))) && \(shows("b")) && window.sameDocument", in: page)
        let end = ContinuousClock.now + .seconds(5)
        while page.alphaValue == 0, ContinuousClock.now < end { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(page.alphaValue, 1)
        XCTAssertTrue(host.stream.subscribed && !host.closed)
    }
}
