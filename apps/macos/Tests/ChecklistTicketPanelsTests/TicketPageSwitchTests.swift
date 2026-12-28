import ChecklistListOptions
import ChecklistSharedTickets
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
final class TicketPageSwitchTests: XCTestCase {
    private func freshDefaults() throws -> UserDefaults {
        let name = "org.checklist.tickets.switch.\(UUID().uuidString)"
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

    func testSwitchesDefaultToNativeAndAreIndependentPerPageAndPerWindow() throws {
        let defaults = try freshDefaults()
        let primary = TicketPagePreferences(window: nil, defaults: defaults)
        let secondWindow = TicketPagePreferences(window: UUID(), defaults: defaults)

        XCTAssertFalse(primary.tickets.shared)
        XCTAssertFalse(primary.epics.shared)
        XCTAssertFalse(primary.anyShared)

        primary.tickets.shared = true
        XCTAssertTrue(TicketPagePreferences(window: nil, defaults: defaults).tickets.shared)
        XCTAssertFalse(primary.epics.shared, "Tickets switch must not toggle Epics")
        XCTAssertFalse(secondWindow.tickets.shared, "Window switches must be independent")
        XCTAssertFalse(PagePreference(window: nil, defaults: defaults, page: "media").shared,
                       "Media review switch stays independent")

        primary.tickets.fallback(.terminated)
        XCTAssertFalse(primary.tickets.shared)
        XCTAssertTrue(primary.tickets.reason?.contains("stopped responding") == true)
    }

    func testZeroWebViewCreatedWhenAllSwitchesAreNative() throws {
        let defaults = try freshDefaults()
        let prefs = TicketPagePreferences(window: nil, defaults: defaults)
        let watcher = WatchModel()
        let view = HostedView(
            SharedTicketsView(watcher: watcher, preferences: prefs, events: DesktopEvents()) {
                Text("Native tickets view")
            },
            size: CGSize(width: 800, height: 600)
        )
        defer { view.close() }
        XCTAssertTrue(view.views(WKWebView.self).isEmpty, "With all switches on Native no WKWebView may exist")
        XCTAssertFalse(watcher.suppressListingReads)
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

    /// F-4 regression: when both Tickets and Epics switches are Shared, switching tabs must mount a fresh
    /// SharedPage bound to the active tab's `start.tab` and `PagePreference` so `showNative` affects only that tab.
    func testBothTabsSharedRemountsAndBindsShowNativeToActiveTabPreference() async throws {
        let defaults = try freshDefaults()
        let prefs = TicketPagePreferences(window: nil, defaults: defaults)
        prefs.tickets.shared = true
        prefs.epics.shared = true
        let package = try makeMinimalWebPackage()

        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { _ in
            let watcher = WatchModel()
            watcher.status = .current
            watcher.client = fixture.client
            let projectRow = try wire(["id": "p", "project_id": "p", "name": "Demo"])
            watcher.projects = .loaded([try XCTUnwrap(WatchRow(projectRow))])
            watcher.selectedProject = WatchID("p", "p")
            watcher.tab = .tickets

            let ticketsHost = TicketPageHost(client: fixture.client, watcher: watcher, preference: prefs.preference(for: .tickets), defaults: defaults)
            let epicsHost = TicketPageHost(client: fixture.client, watcher: watcher, preference: prefs.preference(for: .epics), defaults: defaults)
            XCTAssertTrue(epicsHost.router.receive(.nativePage))
            XCTAssertFalse(prefs.epics.shared)
            XCTAssertTrue(prefs.tickets.shared)
            prefs.epics.shared = true
            XCTAssertTrue(ticketsHost.router.receive(.nativePage))
            XCTAssertFalse(prefs.tickets.shared)
            XCTAssertTrue(prefs.epics.shared)
            prefs.tickets.shared = true

            let hosted = HostedView(
                SharedTicketsView(watcher: watcher, preferences: prefs, events: DesktopEvents()) { Text("Native") }
                    .environment(\.webPackage, package),
                size: CGSize(width: 800, height: 600)
            )
            defer { hosted.close() }
            try await Task.sleep(for: .milliseconds(50))
            hosted.comeBack()
            let ticketsWebView = try XCTUnwrap(hosted.views(WKWebView.self).first,
                                               "Expected WKWebView on Tickets tab (reason=\(prefs.tickets.reason ?? "nil"))")

            watcher.tab = .epics
            for _ in 0..<20 {
                try await Task.sleep(for: .milliseconds(25))
                hosted.comeBack()
                if let current = hosted.views(WKWebView.self).first, current !== ticketsWebView { break }
            }
            let epicsWebView = try XCTUnwrap(hosted.views(WKWebView.self).first,
                                             "Expected WKWebView on Epics tab (shared=\(prefs.epics.shared) reason=\(prefs.epics.reason ?? "nil"))")
            XCTAssertFalse(ticketsWebView === epicsWebView, "Switching between Tickets and Epics must remount SharedTicketsMounted")
        }
    }
}
