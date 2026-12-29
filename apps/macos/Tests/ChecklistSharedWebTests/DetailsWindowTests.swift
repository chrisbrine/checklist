import WebKit
import XCTest
@testable import ChecklistSharedWeb

/// CL-1023: the script of the app and the rules of the page once both set the layout, and Details was a strip of 31 px without the takes beside it.
extension WebPageTests {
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
}
