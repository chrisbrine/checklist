import ChecklistSharedTickets
import ChecklistTestViews
import ChecklistTransport
import os
import WebKit
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures

/// All Tickets in the real web view, with the packaged page and real answers. The access to one of two projects ends, and the first reads after that go wrong.
@MainActor
final class LostProjectTests: XCTestCase {
    private enum Fault: CaseIterable { case busy, unusable, silent }
    private let app = QuietApp()
    private let lost = "project-identity"

    private func source(_ answers: RealAnswers, _ fault: Fault, isLost: OSAllocatedUnfairLock<Bool>) -> PageSource {
        PageSource(fetch: { query in
            guard let row = answers.row(for: query) else { throw ClientError.refused(status: 404, code: "NOT_FOUND") }
            guard isLost.withLock({ $0 }) else { return (try JSONEncoder().encode(["data": row.data]), nil) }
            switch fault {
            case .busy: throw ClientError.refused(status: 503, code: nil)
            case .unusable: return (Data(#"{"data":[]}"#.utf8), nil)
            case .silent: try await Task.sleep(for: .seconds(60)); throw WatchIssue.stale
            }
        }, load: { _, _ in throw WatchIssue.missing })
    }

    /// The whole page with every name in it, or nothing while the app hides it.
    private func seen(_ web: WKWebView) async throws -> String {
        guard web.alphaValue == 1 else { return "" }
        return try await web.evaluateJavaScript("document.documentElement.outerHTML") as? String ?? ""
    }

    private func wait(_ web: WKWebView, within seconds: Int, _ isRight: (String) -> Bool) async throws -> String {
        var page = ""
        for _ in 0..<(seconds * 20) {
            page = try await seen(web)
            if isRight(page) { break }
            try await Task.sleep(for: .milliseconds(50))
        }
        return page
    }

    func testAllTicketsComesBackWithoutARowOfTheProject() async throws {
        let answers = try RealAnswers("tickets"), folder = try packagedPage()
        for fault in Fault.allCases {
            let isLost = OSAllocatedUnfairLock(initialState: false)
            let host = DesktopHost(bundle: WebBundle(root: folder), source: source(answers, fault, isLost: isLost)) { [app] in
                TicketsSurface($0, projects: answers.projects, start: .init(), sink: app, window: app)
            }
            host.onFailure = { XCTFail("\(fault): \($0.rawValue)") }
            let (web, window) = try show(host, from: folder)
            defer { host.close(); window.close() }
            let before = try await wait(web, within: 5) { $0.contains("Second") }
            XCTAssertTrue(before.contains("Second") && before.contains(lost), "\(fault)")
            isLost.withLock { $0 = true }
            host.end(lost)
            XCTAssertEqual(web.alphaValue, 0)
            let after = try await wait(web, within: 12) { !$0.isEmpty }
            XCTAssertFalse(after.isEmpty, "\(fault): the page stays away")
            XCTAssertFalse(after.contains(lost) || after.contains("Second"), "\(fault)")
        }
    }
}
