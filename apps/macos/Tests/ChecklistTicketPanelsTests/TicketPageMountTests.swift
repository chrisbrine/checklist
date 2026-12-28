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
    private func freshDefaults() throws -> UserDefaults {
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

    private func makeMinimalWebPackage() throws -> WebPackage {
        let dir = FileManager.default.temporaryDirectory.appending(path: "cl913-web-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let assets: [(String, String, Data)] = [
            ("checklist_web_core.js", "text/javascript; charset=utf-8", Data("export default async function() {}".utf8)),
            ("checklist_web_core_bg.wasm", "application/wasm", Data([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00])),
            ("index.html", "text/html; charset=utf-8", Data("<!doctype html><html><body></body></html>".utf8)),
            ("main.js", "text/javascript; charset=utf-8", Data("export {};".utf8)),
            ("manifest.webmanifest", "application/manifest+json; charset=utf-8", Data("{}".utf8)),
            ("style.css", "text/css; charset=utf-8", Data("body{}".utf8)),
        ]
        var manifestFiles: [[String: Any]] = []
        for (name, type, data) in assets {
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
                watcher.suppressListingReads = true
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
        try await hosted.wait("Epics page") {
            let views = hosted.views(WKWebView.self)
            return views.count == 1 && views.first !== tickets
        }
        XCTAssertEqual(watcher.tab, .epics)
        XCTAssertNil(watcher.navigation.current)
    }
}
