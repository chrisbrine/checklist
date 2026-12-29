import ChecklistTestViews
import XCTest
@testable import ChecklistMedia
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTransport

/// CL-1023: once a small preview stayed empty and nobody could say why. The log of the app now gets the kind of the error, and nothing else.
extension SharedDeskTests {
    func testTheKindOfAPreviewErrorHoldsNoData() {
        let secret = "Grub take 1 /Users/owner/take.mp4"
        let deep = NSError(domain: "NSOSStatusErrorDomain", code: -12848, userInfo: [NSLocalizedDescriptionKey: secret])
        let system = NSError(domain: "AVFoundationErrorDomain", code: -11829, userInfo: [
            NSLocalizedDescriptionKey: secret, NSURLErrorKey: URL(filePath: "/Users/owner/take.mp4"), NSUnderlyingErrorKey: deep,
        ])
        let kinds: [(any Error, String)] = [
            (WatchIssue.changed, "WatchIssue.changed"), (MediaPlaybackBudget.Refusal.decoding, "Refusal.decoding"),
            (MediaPlaybackBudget.Refusal.limit(secret), "Refusal.limit"), (ClientError.outcomeUnknown(secret), "ClientError.outcomeUnknown"),
            (ClientError.refused(status: 410, code: "READ_HOLD_EXPIRED"), "refused 410 READ_HOLD_EXPIRED"),
            (ClientError.refused(status: 404, code: secret), "refused 404 (other)"), (ClientError.refused(status: 503, code: nil), "refused 503 none"),
            (CancellationError(), "Swift.CancellationError 1"), (URLError(.timedOut), "NSURLErrorDomain -1001"),
            (system, "AVFoundationErrorDomain -11829, NSOSStatusErrorDomain -12848"), (NSError(domain: secret, code: 7), "(other) 7"),
        ]
        for (error, kind) in kinds { XCTAssertEqual(PreviewLog.kind(of: error), kind) }
    }

    /// The file of the take cannot be played. The strip says so, and the log has one line for it, also after Retry.
    func testAnEmptyPreviewLeavesItsKindInTheLogOnce() async throws {
        let network = try await MediaPageNetwork([.init()])
        network.faults.add((item: 0, bytes: Data("not a movie".utf8), isNamed: true))
        try await network.open(windows: 0) { _, fixture in
            let session = StripSession(), view = HostedView(DecisionStrip(session: session))
            defer { view.close(); session.clear() }
            let before = PreviewLog.noted
            session.display(try selection(0), client: fixture.client)
            try await view.wait("the failure") { view.shows("Preview unavailable. Inspect in Closer look.") && view.isEnabled("Retry") }
            let new = PreviewLog.noted.subtracting(before)
            XCTAssertEqual(new.count, 1, "\(new)")
            XCTAssertTrue(new.allSatisfy { $0.hasPrefix("playing: ") }, "\(new)")
            try await view.press("Retry")
            try await view.wait("the second failure") { view.shows("Preview unavailable. Inspect in Closer look.") && view.isEnabled("Retry") }
            XCTAssertEqual(PreviewLog.noted.subtracting(before), new)
        }
    }
}
