import AppKit
@testable import ChecklistTestFixtures
import ChecklistTestViews
import SwiftUI
import XCTest
@testable import ChecklistSharedTickets
@testable import ChecklistSharedWeb
@testable import ChecklistTicketPages
@testable import ChecklistTicketPanels
@testable import ChecklistTransport
@testable import ChecklistWatchCore

extension TicketPageMountTests {
    func testSharedPageWiresHiddenWindowWatchdogAndDisconnectsCommandsOnDismantle() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        let package = try makeMinimalWebPackage()
        try await fixture.withSession { _ in
            let prefs = PagePreference(window: UUID(), defaults: try self.freshDefaults(), page: "watchdog")
            let commands = PageCommands()
            let project = PageProject(id: "p", name: "Demo")
            let registry = PageRegistry()
            registry.register("tickets") { reader in
                TicketsSurface(reader, projects: [project], start: TicketsSurfaceStart(projectID: "p"),
                               sink: TicketIntentRouter(providers: [], strip: nil), window: WatchTicketWindow(watcher: WatchModel()))
            }
            _ = NSApplication.shared
            let window = IdleTicketWindow(contentRect: NSRect(x: 0, y: 0, width: 800, height: 600),
                                          styleMask: .borderless, backing: .buffered, defer: false)
            window.isReleasedWhenClosed = false
            window.contentView = NSHostingView(rootView: SharedPage("tickets", in: registry, projects: [project],
                                                                    host: (fixture.client, DesktopEvents()), window: (prefs, commands))
                .environment(\.webPackage, package))
            let hosted = try HostedView(of: window)
            defer { hosted.close() }
            try await hosted.wait("Mounted SharedPage") { commands.page != nil }
            let host = try XCTUnwrap(commands.page?.navigationDelegate as? DesktopHost)
            host.expect(within: .milliseconds(150))
            try await Task.sleep(for: .milliseconds(350))
            XCTAssertFalse(host.closed, "SharedPage must pause watchdog while window is occluded")
            window.showPage(true)
            try await hosted.wait("Visible SharedPage times out") { prefs.reason == DesktopFailure.timeout.rawValue }
            XCTAssertNil(commands.page)
            XCTAssertTrue(commands.waiting.isEmpty)
            XCTAssertFalse(commands.finding)
        }
    }
}
