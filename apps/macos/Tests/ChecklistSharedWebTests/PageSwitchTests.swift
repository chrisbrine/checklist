import ChecklistTestViews
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class PageSwitchTests: XCTestCase {
    func testSwitchThroughAccessibilityAndFailureRecovery() async throws {
        let name = "desktop-switch-\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let preference = PagePreference(window: nil, defaults: defaults)
        let view = HostedView(PageSwitch(preference: preference), size: CGSize(width: 270, height: 70))
        defer { view.close() }
        try await view.wait("both page choices") { view.isEnabled("Shared") && view.isEnabled("Native") }
        XCTAssertTrue(view.views(WKWebView.self).isEmpty)
        XCTAssertFalse(preference.shared)
        try await view.press("Shared")
        try await view.wait("Shared selected") { preference.shared && view.shows("Shared, native decisions") }
        XCTAssertTrue(PagePreference(window: nil, defaults: defaults).shared)
        try await view.press("Native")
        try await view.wait("Native selected") { !preference.shared && view.shows("Native") }
        try await view.press("Shared")
        try await view.wait("Shared reopened") { preference.shared }
        preference.fallback(.terminated)
        try await view.wait("Native after the process stops") { !preference.shared && !view.shows("Shared, native decisions") }
        XCTAssertFalse(PagePreference(window: nil, defaults: defaults).shared)
    }
}
