import AppKit
import ChecklistTestViews
import WebKit
import XCTest
@testable import ChecklistSharedWeb

extension WebPageTests {
    @MainActor
    func testReducedMotionStopsAutoplayButAllowsPlayAndPlayAll() async throws {
        let movie = FileManager.default.temporaryDirectory.appending(path: "desktop-test-\(UUID()).mp4")
        defer { DesktopTestMovie.retire(movie) }
        try await DesktopTestMovie.write(movie, proRes: false)
        let fixture = Fixture(media: try Data(contentsOf: movie), filename: "take.mp4")
        let content = WKUserContentController()
        // Emulate this one media query before loading the real deck, without changing the Mac's settings.
        content.addUserScript(.init(source: """
            const originalMatch = window.matchMedia.bind(window);
            const motion = new EventTarget();
            motion.matches = true;
            window.matchMedia = query => query === "(prefers-reduced-motion: reduce)" ? motion : originalMatch(query);
            """, injectionTime: .atDocumentStart, forMainFrameOnly: true))
        let (host, page) = try start(fixture, content: content)
        defer { host.close() }
        let window = MovieWindow(contentRect: page.bounds, styleMask: .borderless, backing: .buffered, defer: false)
        defer { window.orderOut(nil); window.close() }
        try window.host(page)
        _ = try await projectBounds(page)
        try await wait("document.querySelector('.take-card video')?.readyState >= 2", in: page)
        try await assertPlayback(false, in: page)
        _ = try await page.callAsyncJavaScript("""
            const card = document.querySelector('.take-card');
            card.style.transform = "translateY(200vh)";
            await new Promise(resolve => setTimeout(resolve, 200));
            card.style.transform = "";
            """, contentWorld: .page)
        try await assertPlayback(false, in: page)
        let card = ".take-card figcaption button"
        let all = #"[data-key="takes:pause"]"#
        try await wait("document.querySelector('\(card)').textContent === 'Play'", in: page)
        _ = try await page.evaluateJavaScript("document.querySelector('\(card)').click()")
        try await assertPlayback(true, in: page)
        try await reduceMotion(in: page)
        try await assertPlayback(false, in: page)
        _ = try await page.evaluateJavaScript("document.querySelector('\(card)').click()")
        try await assertPlayback(true, in: page)
        _ = try await page.evaluateJavaScript("document.querySelector('\(card)').click()")
        try await assertPlayback(false, in: page)
        try await wait("document.querySelector('\(all)').textContent === 'Play all takes'", in: page)
        _ = try await page.evaluateJavaScript("document.querySelector('\(all)').click()")
        try await assertPlayback(true, in: page)
        try await reduceMotion(in: page)
        try await assertPlayback(false, in: page)
        try await wait("document.querySelector('\(all)').textContent === 'Play all takes'", in: page)
    }

    @MainActor
    private func reduceMotion(in page: WKWebView) async throws {
        _ = try await page.evaluateJavaScript("""
            window.matchMedia("(prefers-reduced-motion: reduce)")
              .dispatchEvent(new MediaQueryListEvent("change", {matches:true}))
            """)
    }

    @MainActor
    private func assertPlayback(_ playing: Bool, in page: WKWebView, line: UInt = #line) async throws {
        let result = try await page.callAsyncJavaScript("""
            const video = document.querySelector('.take-card video');
            const times = new Set();
            // WebKit corrects the time of a stopped movie once more, a moment after the stop.
            if (video.paused) await new Promise(resolve => setTimeout(resolve, 250));
            for (let i = 0; i < 8; i++) {
              await new Promise(resolve => setTimeout(resolve, 85));
              times.add(video.currentTime);
            }
            return [!video.paused, times.size > 1];
            """, contentWorld: .page) as? [Bool]
        XCTAssertEqual(result, [playing, playing], line: line)
    }

    @MainActor
    func testUnsupportedTakeOffersVerifiedInspectionInsteadOfBlockedPopup() async throws {
        let (host, page) = try start(Fixture(filename: "take.mov"))
        defer { host.close() }
        _ = try await projectBounds(page)
        var opened: String?
        host.sheet = { choice in
            guard case .inspect(let targets) = choice, targets.count == 1 else { return XCTFail("Expected one original") }
            opened = targets.first?.name
        }
        let selector = "document.querySelector('.take-fault button')"
        try await wait(selector + "?.textContent === 'Closer look…'", in: page)
        let hint = try await page.evaluateJavaScript("document.querySelector('.take-fault p').textContent")
        XCTAssertEqual(hint as? String, "Use Closer look to open this format.")
        let links = try await page.evaluateJavaScript("document.querySelectorAll('a.download').length")
        XCTAssertEqual(links as? Int, 0)
        _ = try await page.evaluateJavaScript(selector + ".click()")
        let deadline = ContinuousClock.now + .seconds(2)
        while opened == nil, ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(20)) }
        XCTAssertEqual(opened, "take.mov")
    }
}
