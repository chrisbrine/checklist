import ChecklistTicketIntents
@testable import ChecklistTicketPages
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTransport
@testable import ChecklistWatchCore

@MainActor
final class TicketPageMountTests: XCTestCase {
    func freshDefaults() throws -> UserDefaults {
        let name = "org.checklist.tickets.mount.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: name) }
        return defaults
    }

    func testArchiveOnlyChangeReachesBootstrapAndLiveCatalogInBothTabs() throws {
        let watcher = WatchModel()
        let scope = PageScope([])
        for (offset, archived) in [true, false, true].enumerated() {
            let project = try XCTUnwrap(WatchRow(.object([
                "id": .string("p"), "project_id": .string("p"), "name": .string("Same"),
                "archived": .boolean(archived),
            ])))
            watcher.projects = .loaded([project])
            XCTAssertTrue(scope.replace(with: watcher.ticketPageProjects))
            XCTAssertEqual(scope.epoch, offset + 1)
            watcher.tab = .epics
            XCTAssertFalse(scope.replace(with: watcher.ticketPageProjects))
            watcher.tab = .tickets
            for sequence: Int? in [nil, 7] {
                let body = try XCTUnwrap(scope.bootstrap(sequence: sequence)["body"] as? String)
                let reply = try JSONDecoder().decode(WatchValue.self, from: Data(body.utf8))
                let row = try XCTUnwrap(reply["data"]["projects"].array.first)
                XCTAssertEqual(row["archived"].bool, archived)
                XCTAssertEqual(row["id"].string, "p")
            }
        }
    }

    func testFailureAndRetryAreIndependentPerPageAndWindow() throws {
        let defaults = try freshDefaults()
        let primary = TicketPagePreferences(window: nil, defaults: defaults)
        let second = TicketPagePreferences(window: UUID(), defaults: defaults)
        primary.tickets.fallback(.terminated)
        XCTAssertNotNil(primary.preference(for: .tickets).reason)
        XCTAssertNil(primary.preference(for: .epics).reason)
        XCTAssertNil(second.tickets.reason)
        primary.tickets.retry()
        XCTAssertNil(primary.tickets.reason)
    }

    func testDisconnectedWindowOffersReconnectWithoutWebView() async throws {
        let watcher = WatchModel()
        watcher.status = .stale
        let prefs = TicketPagePreferences(window: nil, defaults: try freshDefaults())
        var reconnects = 0
        var callbacks = TicketPageCallbacks()
        callbacks.reconnect = { reconnects += 1 }
        let view = HostedView(SharedTicketsView(watcher: watcher, preferences: prefs, events: nil, callbacks: callbacks))
        defer { view.close() }
        try await view.wait("Reconnect") { view.isEnabled("Reconnect") }
        XCTAssertTrue(view.views(WKWebView.self).isEmpty)
        try await view.press("Reconnect")
        try await view.wait("reconnect callback") { reconnects == 1 }
    }

    func testWatchTicketWindowRoundTripsQueryAndOpenedRecords() {
        let watcher = WatchModel()
        let window = WatchTicketWindow(watcher: watcher)
        var query = TicketQuery(project: TicketID("p"), search: "urgent", surface: .trash)
        query.status = TicketID("blocked")
        query.grouping = .epic
        query.order = .priority
        query.tagIDs = [TicketID("tag-1")]
        query.tagMode = .all
        window.remember(query, opened: [OpenedRecord(project: TicketID("p"), id: TicketID("t1"), kind: .ticket)])

        XCTAssertEqual(watcher.query.project, "p")
        XCTAssertEqual(watcher.query.text, "urgent")
        XCTAssertEqual(watcher.query.surface, .trash)
        XCTAssertEqual(watcher.query.grouping, .epic)
        XCTAssertEqual(watcher.query.order, .priority)
        XCTAssertEqual(watcher.query.tagIDs, ["tag-1"])
        XCTAssertEqual(window.query, query)
        XCTAssertEqual(window.opened, [OpenedRecord(project: TicketID("p"), id: TicketID("t1"), kind: .ticket)])
    }

    func makeMinimalWebPackage() throws -> WebPackage {
        let dir = FileManager.default.temporaryDirectory.appending(path: "cl913-web-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try FileManager.default.trashItem(at: dir, resultingItemURL: nil) }
        let package = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        let release = package.appending(path: "WebApp")
        let web = FileManager.default.fileExists(atPath: release.path) ? release : package.deletingLastPathComponent().appending(path: "web")
        var assets: [(String, String, Data)] = [
            ("checklist_web_core.js", "text/javascript; charset=utf-8", Data("export default async function() {}".utf8)),
            ("checklist_web_core_bg.wasm", "application/wasm", Data([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00])),
            ("desktop-adapter.js", "text/javascript; charset=utf-8", try Data(contentsOf: web.appending(path: "desktop-adapter.js"))),
            ("host.js", "text/javascript; charset=utf-8", try Data(contentsOf: web.appending(path: "host.js"))),
            ("index.html", "text/html; charset=utf-8", Data("<!doctype html><html><body></body></html>".utf8)),
            ("main.js", "text/javascript; charset=utf-8", Data("export {};".utf8)),
            ("manifest.webmanifest", "application/manifest+json; charset=utf-8", Data("{}".utf8)),
            ("style.css", "text/css; charset=utf-8", Data("body{}".utf8)),
        ]
        let bytes = web.appending(path: "desktop-bytes.js")
        if FileManager.default.fileExists(atPath: bytes.path) {
            assets.append(("desktop-bytes.js", "text/javascript; charset=utf-8", try Data(contentsOf: bytes)))
        }
        var manifestFiles: [[String: Any]] = []
        for (name, type, data) in assets.sorted(by: { $0.0 < $1.0 }) {
            try data.write(to: dir.appending(path: name))
            manifestFiles.append(["path": name, "media_type": type, "bytes": data.count, "sha256": data.sha256])
        }
        let manifest: [String: Any] = ["schema_version": 1, "files": manifestFiles]
        let manifestData = try JSONSerialization.data(withJSONObject: manifest, options: [.sortedKeys, .withoutEscapingSlashes])
        try manifestData.write(to: dir.appending(path: "asset-manifest.json"))
        return WebPackage(root: dir, digest: manifestData.sha256)
    }

    /// F-4. A tab change must remount the page with its own start.tab and place.
    func testFreshAndUpgradedWindowsMountBothTabsDirectly() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        let package = try makeMinimalWebPackage()
        try await fixture.withSession { _ in
            for upgraded in [false, true] {
                let defaults = try self.freshDefaults()
                if upgraded {
                    defaults.set(false, forKey: "workspace.page.tickets.primary.shared")
                    defaults.set(false, forKey: "workspace.page.epics.primary.shared")
                }
                let watcher = WatchModel()
                watcher.status = .current
                watcher.client = fixture.client
                let project = try wire(["id": "p", "project_id": "p", "name": "Demo"])
                watcher.projects = .loaded([try XCTUnwrap(WatchRow(project))])
                watcher.selectedProject = WatchID("p", "p")
                watcher.open(.ticket(WatchID("p", "linked")))
                let prefs = TicketPagePreferences(window: nil, defaults: defaults)
                XCTAssertNil(defaults.object(forKey: "workspace.page.tickets.primary.shared"))
                XCTAssertNil(defaults.object(forKey: "workspace.page.epics.primary.shared"))
                let size = upgraded ? CGSize(width: 900, height: 650) : CGSize(width: 1100, height: 740)
                let hosted = HostedView(
                    SharedTicketsView(watcher: watcher, preferences: prefs, events: DesktopEvents())
                        .environment(\.webPackage, package).dynamicTypeSize(.accessibility2),
                    size: size
                )
                defer { hosted.close() }
                try await self.checkTabs(hosted, watcher: watcher)
                XCTAssertEqual(hosted.width, size.width)
            }
        }
    }

    private func checkTabs(_ hosted: HostedView, watcher: WatchModel) async throws {
        try await hosted.wait("Tickets page") { hosted.views(WKWebView.self).count == 1 }
        let tickets = try XCTUnwrap(hosted.views(WKWebView.self).first)
        XCTAssertEqual(WatchTicketWindow(watcher: watcher).opened.last?.id, TicketID("linked"))
        watcher.selectTab(.epics)
        try await hosted.wait("Epics page reuses WKWebView") {
            let views = hosted.views(WKWebView.self)
            return views.count == 1 && views.first === tickets && tickets.accessibilityLabel() == "Epics"
        }
        XCTAssertEqual(watcher.tab, .epics)
        XCTAssertNil(watcher.navigation.current)
    }
}

extension TicketPageMountTests {
    private func ticketWindow(_ watcher: WatchModel, _ prefs: TicketPagePreferences) throws -> (HostedView, IdleTicketWindow) {
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: 900, height: 700)
        let window = IdleTicketWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        let content = SharedTicketsView(watcher: watcher, preferences: prefs, events: DesktopEvents())
            .environment(\.webPackage, try makeMinimalWebPackage())
        window.contentView = NSHostingView(rootView: content)
        return try (HostedView(of: window), window)
    }

    private func mounted(in window: HostedView, after previous: WKWebView? = nil) async throws -> WKWebView {
        try await window.wait("Fresh verified Tickets page") {
            guard let page = window.views(WKWebView.self).first, page !== previous,
                  let host = page.navigationDelegate as? DesktopHost else { return false }
            return host.scheme.adapterReady
        }
        return try XCTUnwrap(window.views(WKWebView.self).first)
    }

    // Use the real page host and its view-scoped read path, without an installed app or a live server.
    private func readTicket(on page: WKWebView, in window: HostedView) async throws -> String {
        let host = try XCTUnwrap(page.navigationDelegate as? DesktopHost)
        XCTAssertEqual(host.surface.start["project"], "p")
        let path = "/v1/projects/p1_70/tickets"
        let results = Record<String>()
        try host.receive(["operation": "read", "number": "2", "version": "1", "view": host.view.uuidString,
                          "path": path, "validator": ""]) { data, error in
            results.add((data as? Wire)?["body"] as? String ?? error ?? "")
        }
        try await window.wait("Ticket response") { !results.values.isEmpty }
        return try XCTUnwrap(results.values.first)
    }

    private func ticketWatcher(_ client: ChecklistClient) throws -> WatchModel {
        let watcher = WatchModel()
        watcher.client = client
        watcher.status = .current
        watcher.projects = .loaded(try ["p", "q"].map { id in
            try XCTUnwrap(WatchRow(wire(["id": id, "project_id": id, "name": id])))
        })
        watcher.selectProject(WatchID("p", "p"))
        return watcher
    }

    private func ticketFixture(_ reads: Record<String>) throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/owner/web/v1/projects/p1_70/tickets" else { return false }
            reads.add(request.path)
            let row = ["id": "ticket-\(reads.values.count)", "project_id": "p", "revision": "1"]
            OwnerFixture.respond(reply, data: ["tickets_page": ["project_id": "p", "units": [["ticket": row]]]])
            return true
        }
    }

    func testHiddenReconnectAndVisibleOpenTimeoutRecoverFreshTicketsWithoutRetry() async throws {
        let reads = Record<String>()
        let fixture = try ticketFixture(reads)
        try await fixture.withSession { _ in
            let watcher = try self.ticketWatcher(fixture.client)
            let prefs = TicketPagePreferences(window: nil, defaults: try self.freshDefaults())
            watcher.connectionStatus(.stale)
            let (window, display) = try self.ticketWindow(watcher, prefs)
            defer { window.close() }
            try await window.wait("Disconnected") { window.isEnabled("Reconnect") }
            watcher.connectionStatus(.current)
            let first = try await self.mounted(in: window)
            let host = try XCTUnwrap(first.navigationDelegate as? DesktopHost)
            let before = try await self.readTicket(on: first, in: window)
            XCTAssertTrue(before.contains("ticket-1"))
            host.expect(within: .milliseconds(150))
            try await Task.sleep(for: .milliseconds(350))
            XCTAssertFalse(host.closed, "A background reconnect can wait for WebKit to resume")
            XCTAssertNil(prefs.tickets.reason)
            display.showPage(true)
            try await window.wait("Connected but the page timed out") {
                window.shows("The shared page took too long to open.") && window.isEnabled("Retry")
            }
            XCTAssertEqual(watcher.status, .current)
            XCTAssertTrue(host.closed && first.isHidden)
            let next = try await self.mounted(in: window, after: first)
            let fresh = try await self.readTicket(on: next, in: window)
            XCTAssertTrue(fresh.contains("ticket-2"))
            try await self.subscribe(next, in: window)
            XCTAssertNil(prefs.tickets.reason)
            XCTAssertEqual(reads.values.count, 2)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    private func visibleTicketWindow(_ watcher: WatchModel) throws -> (HostedView, TicketPagePreferences) {
        let prefs = TicketPagePreferences(window: nil, defaults: try freshDefaults())
        let (window, display) = try ticketWindow(watcher, prefs)
        display.showPage(true)
        return (window, prefs)
    }

    func testExpiredAccessDuringRetryRecoversOnSameClientWithoutStatusChange() async throws {
        let reads = Record<String>()
        let fixture = try ticketFixture(reads)
        try await fixture.withSession { scope in
            let watcher = try self.ticketWatcher(fixture.client)
            let (window, prefs) = try self.visibleTicketWindow(watcher)
            defer { window.close() }
            let first = try await self.mounted(in: window)
            let before = try await self.readTicket(on: first, in: window)
            XCTAssertTrue(before.contains("ticket-1"))
            try XCTUnwrap(first.navigationDelegate as? DesktopHost).fail(.timeout)
            try await window.wait("Timed out") { window.isEnabled("Retry") }
            try await fixture.client.expireThroughTicketRetry()
            XCTAssertTrue(window.views(WKWebView.self).isEmpty)
            XCTAssertEqual(prefs.tickets.ticketRetryDelay(at: .now), .seconds(1))
            XCTAssertEqual(reads.values.count, 1)

            fixture.device.permit()
            try await fixture.client.restoreOwnerAccess()
            let renewed = try await fixture.client.currentScope()
            XCTAssertEqual(renewed, scope)
            XCTAssertEqual(fixture.service.refreshCount, 1)
            let next = try await self.mounted(in: window, after: first)
            XCTAssertTrue(watcher.client === fixture.client)
            XCTAssertEqual(watcher.status, .current)
            XCTAssertEqual(watcher.selectedProject, WatchID("p", "p"))
            let fresh = try await self.readTicket(on: next, in: window)
            XCTAssertTrue(fresh.contains("ticket-2"))
            XCTAssertEqual(reads.values.count, 2)
            try await self.subscribe(next, in: window)
            XCTAssertNil(prefs.tickets.reason)
        }
    }

    private func subscribe(_ page: WKWebView, in window: HostedView) async throws {
        let host = try XCTUnwrap(page.navigationDelegate as? DesktopHost)
        host.expect(within: .milliseconds(150))
        try host.receive(["version": "1", "operation": "subscribe", "number": "3", "view": host.view.uuidString,
                          "after": "view_0"]) { _, error in XCTAssertNil(error) }
        try await window.wait("Following live updates") { host.ready }
        host.windowVisible = false
        host.windowVisible = true
        try await Task.sleep(for: .milliseconds(350))
        XCTAssertFalse(host.closed, "Returning to an open page must not rearm the watchdog")
    }

    func testTimedOutWindowWaitsForUnlockUsesNewProjectAndBoundsRetries() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { _ in
            let watcher = try self.ticketWatcher(fixture.client)
            let (window, prefs) = try self.visibleTicketWindow(watcher)
            defer { window.close() }
            let first = try await self.mounted(in: window)
            try XCTUnwrap(first.navigationDelegate as? DesktopHost).fail(.timeout)
            try await window.wait("Interruption") { prefs.tickets.reason != nil }
            watcher.connectionStatus(.waitingForUnlock)
            try await window.wait("Locked") { window.isEnabled("Reconnect") }
            try await Task.sleep(for: .milliseconds(1100))
            XCTAssertNotNil(prefs.tickets.reason)
            XCTAssertTrue(window.views(WKWebView.self).isEmpty)
            watcher.selectProject(WatchID("q", "q"))
            watcher.connectionStatus(.current)
            let next = try await self.mounted(in: window, after: first)
            let host = try XCTUnwrap(next.navigationDelegate as? DesktopHost)
            XCTAssertEqual(host.surface.start["project"], "q")
            host.fail(.timeout)
            let last = try await self.mounted(in: window, after: next)
            try XCTUnwrap(last.navigationDelegate as? DesktopHost).fail(.timeout)
            try await window.wait("Manual retry after repeated timeouts") { window.isEnabled("Retry") }
            XCTAssertNil(prefs.tickets.ticketRetryDelay(at: .now))
            XCTAssertEqual(prefs.tickets.ticketRetryDelay(at: .now + .seconds(61)), .seconds(1))
            watcher.connectionStatus(.revoked)
            try await window.wait("Access ended") { window.isEnabled("Reconnect") }
            XCTAssertTrue(window.views(WKWebView.self).isEmpty)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testAccessAndVerificationFailuresNeverScheduleReopening() throws {
        let page = TicketPagePreferences(window: nil, defaults: try freshDefaults()).tickets
        for reason in [DesktopFailure.revoked, .scope, .handshake, .assets] {
            page.fallback(reason)
            XCTAssertNil(page.ticketRetryDelay(at: .now))
        }
    }
}

private extension ChecklistClient {
    func expireThroughTicketRetry() async throws {
        accessExpiry = .now
        // Wait for the delayed scope check to fence the expired session before renewing.
        let deadline = ContinuousClock.now + .seconds(5)
        while access != nil {
            guard ContinuousClock.now < deadline else { throw ClientError.stale }
            try await Task.sleep(for: .milliseconds(20))
        }
    }
}

/// Drive AppKit's actual occlusion notification without putting a window on the owner's screen.
final class IdleTicketWindow: NSWindow {
    private var shown = false
    override var occlusionState: OcclusionState { shown ? [.visible] : [] }

    func showPage(_ visible: Bool) {
        shown = visible
        NotificationCenter.default.post(name: NSWindow.didChangeOcclusionStateNotification, object: self)
    }
}
