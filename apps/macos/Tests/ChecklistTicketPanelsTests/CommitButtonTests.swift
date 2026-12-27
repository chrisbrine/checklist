import ChecklistTrustedControls
import SwiftUI
import XCTest
@testable import ChecklistTestViews

@MainActor
final class CommitButtonTests: XCTestCase {
    func testNativeEntryRendersStandardSwiftUIButtonAndActivates() async throws {
        var fired = 0
        let view = HostedView(
            CommitButton("Archive", entry: .native, style: (true, false, true)) { fired += 1 },
            size: CGSize(width: 240, height: 60)
        )
        defer { view.close() }
        XCTAssertTrue(view.views(DecisionButton.self).isEmpty, "Native entry must use the standard button")
        try await view.press("Archive")
        XCTAssertEqual(fired, 1)
    }

    func testPageEntryWrapsDecisionButtonAndRejectsUnsettledPress() async throws {
        var fired = 0
        let gate = StripGuard(visible: { _ in true })
        gate.current = { true }
        let content = CommitButton("Archive", key: "archive", entry: .page, style: (true, false, true)) {
            fired += 1
        }
        .environment(\.commitGuard, gate)
        .background(StripSurface(gate: gate))
        let view = HostedView(content, size: CGSize(width: 240, height: 60))
        defer { view.close() }
        let buttons = view.views(DecisionButton.self)
        XCTAssertEqual(buttons.count, 1, "Page entry must render a guarded DecisionButton")
        // Immediate synthetic press before 400 ms settle must NOT fire.
        buttons[0].performClick(nil)
        XCTAssertEqual(fired, 0)
        _ = buttons[0].accessibilityPerformPress()
        XCTAssertEqual(fired, 0)
    }
}
