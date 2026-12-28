import ChecklistTestViews
import ChecklistTestSurface
@testable import ChecklistTransport
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class PageRecoveryTests: XCTestCase {
    func testFirstLaunchAndUpgradeOpenDirectlyAndRetryInPlace() async throws {
        let suite = "desktop-recovery-\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let key = "workspace.page.media.primary.shared"
        for choice in [nil, false, true] as [Bool?] {
            if let choice { defaults.set(choice, forKey: key) }
            let preference = PagePreference(window: nil, defaults: defaults)
            let view = HostedView(PageRecovery(preference: preference) { Text("Current page") })
            defer { view.close() }
            try await view.wait("Direct entry") { view.shows("Current page") }
            XCTAssertNil(defaults.object(forKey: key))
            XCTAssertFalse(view.isEnabled("Native"))
            for fault in [DesktopFailure.assets, .terminated] {
                preference.fallback(fault)
                try await view.wait("Recovery") { view.shows(fault.rawValue) && view.isEnabled("Retry") }
                XCTAssertFalse(view.shows("Current page"))
                try await view.press("Retry")
                try await view.wait("Reopened") { view.shows("Current page") }
                XCTAssertNil(preference.reason)
            }
        }
    }
}

extension WebPageTests {
    @MainActor
    func testDamagedPackageClosesBeforeReadingAndRetryChecksItAgain() async throws {
        let suite = "broken-web-\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let preference = PagePreference(window: nil, defaults: defaults)
        let registry = PageRegistry(), fixture = try OwnerFixture(route: { _, _, _ in false })
        defer { fixture.server.close() }
        var attempts: [BoardSurface] = []
        let projects = PageSurfaceTests.projects
        BoardSurface.register(in: registry, projects: projects) { attempts.append($0) }
        let page = SharedPage("board", in: registry, projects: projects,
                              host: (fixture.client, DesktopEvents()), window: (preference, PageCommands()))
        let package = WebPackage(root: try builtPage().root, digest: String(repeating: "0", count: 64))
        let view = HostedView(page.environment(\.webPackage, package))
        defer { view.close() }
        for count in 1...2 {
            if count > 1 { try await view.press("Retry") }
            try await view.wait("Failed closed") {
                attempts.count == count && view.shows(DesktopFailure.assets.rawValue) && view.isEnabled("Retry")
            }
            XCTAssertTrue(attempts.allSatisfy { $0.ended && $0.asked.isEmpty })
            XCTAssertTrue(view.views(WKWebView.self).isEmpty)
        }
        await fixture.client.close()
    }
}
