import WebKit
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTrustedControls

/// CL-1023: the script of the app and the rules of the page once both set the layout, and Details was a strip of 31 px without the takes beside it.
extension SharedPageWindowTests {
    /// Details in the place of the takes, over them and beside them, as the window grows. It always has room for its words.
    @MainActor
    func testDetailsOfATakeHasRoomInTheWindowOfTheApp() async throws {
        for (width, details, takes) in [(650, 650, 0), (900, 390, 900), (1250, 300, 950), (1700, 300, 1400)] {
            try await review(ReconnectNetwork(hasStrip: true), size: CGSize(width: width, height: 900)) { window, _ in
                try await openLooks(window)
                try await window.settles()
                try await window.run("document.querySelector('.card button[aria-label^=\"Details of\"]').click()")
                try await window.wait("Details") { try await window.holds("document.querySelector('.shell').dataset.view === 'detail'") }
                try await Task.sleep(for: .milliseconds(300))
                let seen = try await window.page?.evaluateJavaScript("""
                    (() => { const [detail, main] = ["detail", "main"].map(id => document.getElementById(id).getBoundingClientRect());
                      return [detail.width, detail.right, main.left, main.width].map(Math.round); })()
                    """) as? [Int]
                XCTAssertEqual(seen, [details, width, 0, takes], "\(width) px")
                try await window.run("document.getElementById('back').click()")
                try await window.wait("the takes") { try await window.holds("document.getElementById('main').getBoundingClientRect().width === innerWidth && !document.getElementById('detail').checkVisibility()") }
            }
        }
    }
    /// The real strip decides only the take that Details shows. A scroll of the takes beside it chooses none, and when the page goes on, Details goes away.
    @MainActor
    func testTheStripAndDetailsAlwaysNameOneTake() async throws {
        try await review(ReconnectNetwork(hasStrip: true), size: CGSize(width: 1250, height: 900)) { window, _ in
            let keyboard = Keyboard(window: window), strip = { keyboard.views(DecisionButton.self).first { $0.key == "title" }?.title }
            let details = "(document.getElementById('detail').checkVisibility() ? document.getElementById('detail-heading').textContent.trim() : '')"
            let marked = "document.querySelector('.card[aria-current=true] .quick-title').textContent.trim()"
            try await openLooks(window)
            try await window.settles()
            try await window.run("document.querySelector('.card button[aria-label^=\"Details of\"]').click()")
            try await window.wait("the strip of the take in Details") {
                let names = try await [keyboard.text(details), keyboard.text(marked)]
                return strip() != nil && names[0] == names[1]
            }
            let before = strip(), name = try await keyboard.text(details)
            for _ in 0..<2 {
                try await keyboard.scroll(900, x: 300)
                let now = try await [keyboard.text(details), keyboard.text(marked)]
                XCTAssertEqual(now, [name, name])
                XCTAssertEqual(strip(), before)
            }
            let choices = keyboard.views(DecisionButton.self).filter { $0.key != "title" }
            XCTAssertFalse(choices.isEmpty || choices.contains { $0.isEnabled }, "Its pictures are not on the screen, so nothing can be decided")
            try await window.run("window.__checklistPage.move(1)")
            try await window.wait("the strip of the next take") { strip() != nil && strip() != before }
            let end = try await [keyboard.text(details), keyboard.text(marked)]
            XCTAssertEqual(end.first, "", "Details of the take before went away")
            XCTAssertNotEqual(end.last, name)
            XCTAssertEqual(strip(), end.last)
        }
    }
}
