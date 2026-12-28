import ChecklistSharedTickets
import ChecklistTicketIntents
import ChecklistTicketPanels
import Foundation
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistTicketPages
@testable import ChecklistTransport
@testable import ChecklistWatchCore

private struct WindowReader: PageReader {
    func read(_ address: PageAddress) async throws -> PageValue { throw PageRefusal() }
    func bytes(of file: PageFile) async throws -> PageFileHandle { throw PageRefusal() }
}

@MainActor
final class TicketWindowIntegrationTests: XCTestCase {
    private let project = PageProject(id: "p", name: "First")
    private let ticket = OpenedRecord(project: TicketID("p"), id: TicketID("t"), kind: .ticket)
    private let triage = OpenedRecord(project: TicketID("p"), id: TicketID("g"), kind: .triage)

    private func isolatedPreferences() throws -> UserDefaults {
        let name = "org.checklist.ticket-window.\(UUID().uuidString)"
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: name) }
        return try XCTUnwrap(UserDefaults(suiteName: name))
    }

    private func offlineClient() throws -> ChecklistClient {
        let server = try LoopbackHTTPS()
        addTeardownBlock { server.close() }
        return server.client(storage: MemoryVault(), device: SoftwareDevice())
    }

    private func mounted(_ host: TicketPageHost, tab: String = "tickets") throws -> any PageSurface {
        let registry = host.registry(projects: [project], start: TicketsSurfaceStart(tab: tab, projectID: project.id))
        return try XCTUnwrap(registry.page("tickets"))(WindowReader())
    }

    private func view(_ page: any PageSurface, _ fields: [String: String] = [:]) throws -> [String: String] {
        let result = try page.received(PageRequest(kind: "view", fields: fields, view: UUID(), number: 1))
        return try XCTUnwrap(result)
    }

    func testProjectQueryAndDetailSurviveRefreshSwitchAndReopening() throws {
        let defaults = try isolatedPreferences()
        let preference = TicketPagePreferences(window: nil, defaults: defaults).tickets
        let client = try offlineClient()
        preference.shared = true
        let watcher = WatchModel()
        watcher.selectProject(WatchID("p", "p"))
        let host = TicketPageHost(client: client, watcher: watcher, preference: preference)
        let page = try mounted(host)
        let query = #"{"project":"p","search":"ship 👀","surface":"closed","status":"blocked","tag_ids":["red","blue"],"tag_mode":"all","grouping":"epic","order":"updated_desc","epic":"e","triage":"g","actual_assignee":"worker"}"#
        let stack = #"[{"kind":"triage","project":"p","id":"g"},{"kind":"ticket","project":"p","id":"t"}]"#
        _ = try view(page, ["project_id": "p", "query": query, "open": stack])
        XCTAssertEqual(host.windowAdapter.opened, [triage, ticket])
        XCTAssertEqual(watcher.query.text, "ship 👀")
        XCTAssertEqual(watcher.query.tagIDs, ["red", "blue"])
        XCTAssertEqual(watcher.query.tagMode, .all)
        XCTAssertEqual(watcher.query.order, .updated)
        let expected = try view(page)
        for _ in 0..<100 { page.changed() }
        XCTAssertEqual(try view(page), expected)
        XCTAssertNil(page.start["query"])
        XCTAssertNil(page.start["open"])
        preference.shared = false
        page.end()
        preference.shared = true
        let nextHost = TicketPageHost(client: client, watcher: watcher, preference: preference)
        let reopened = try mounted(nextHost)
        XCTAssertEqual(try view(reopened), expected)
        _ = try view(reopened, ["query": query, "open": #"[{"kind":"triage","project":"p","id":"g"}]"#])
        XCTAssertEqual(nextHost.windowAdapter.opened, [triage])
        _ = try view(reopened, ["query": query])
        XCTAssertEqual(try view(reopened)["open"], "[]")
        XCTAssertNil(watcher.navigation.current)
    }

    func testOnlyListedExpandedTriagesReturnToThisWindow() throws {
        let watcher = WatchModel()
        watcher.selectProject(WatchID("p", "p"))
        let preference = TicketPagePreferences(window: nil, defaults: try isolatedPreferences()).tickets
        let host = TicketPageHost(client: try offlineClient(), watcher: watcher, preference: preference)
        let page = try mounted(host)
        let path = "/v1/projects/p1_70/tickets"
        let address = try PageAddress(path, route: NativeProjection.route(path, in: page.routes))
        let group = ["id": "g", "project_id": "p", "revision": "1", "name": "Release"]
        let rows = try wire(["tickets_page": ["project_id": "p", "units": [["triage": group]]]])
        try page.delivered(PageValue(rows), for: address)
        let place = try wire(["kind": "tickets", "tab": "tickets", "project": "p", "scrollTop": 530,
                              "openTriages": [["project": "p", "id": "g"], ["project": "p", "id": "unknown"]]])
        let kept = try XCTUnwrap(page.kept(of: PageValue(place)))
        XCTAssertFalse(kept.contains("unknown"))
        XCTAssertEqual(watcher.expandedTriages, [WatchID("p", "g")])
        XCTAssertEqual(host.windowAdapter.expanded, [triage])
        watcher.toggle(WatchID("p", "g"))
        XCTAssertEqual(try view(page)["openTriages"], "[]")
        watcher.selectProject(nil)
        XCTAssertNil(page.kept(of: PageValue(place)))
    }

    private func deliverDetail(_ revision: String, to page: any PageSurface) throws {
        let path = "/v1/projects/p1_70/tickets/t"
        let address = try PageAddress(path, route: NativeProjection.route(path, in: page.routes))
        let summary = ["id": "t", "project_id": "p", "revision": revision]
        let detail = try wire(["item": ["summary": summary]])
        try page.delivered(PageValue(detail), for: address)
    }

    private func publishSelection(_ revision: Int, to page: any PageSurface) async throws {
        let fields = ["project_id": "p", "task_id": "t", "revision": String(revision)]
        let action = PageRequest(kind: "ticket_selection", fields: fields, view: UUID(), number: revision)
        _ = try page.received(action)
        _ = try await page.perform(action)
    }

    func testDropUsesTheMatchingNativeSelectionOnly() async throws {
        let watcher = WatchModel()
        watcher.selectProject(WatchID("p", "p"))
        let preference = TicketPagePreferences(window: nil, defaults: try isolatedPreferences()).tickets
        let host = TicketPageHost(client: try offlineClient(), watcher: watcher, preference: preference)
        let urls = [URL(filePath: "/fixture/report.txt")]
        let page = try mounted(host)
        try deliverDetail("5", to: page)
        try await publishSelection(5, to: page)
        let selection = TicketSelectionIntent(project: ticket.project, target: .ticket(ticket.id), revision: TicketID("5"))
        XCTAssertEqual(host.router.strip?.selection, selection)
        XCTAssertFalse(host.drop(urls))
        watcher.open(.ticket(WatchID("p", "t")))
        try deliverDetail("6", to: page)
        XCTAssertTrue(host.drop(urls))
        let displayed = DisplayedRevision(project: ticket.project, id: ticket.id, revision: selection.revision)
        XCTAssertEqual(host.router.activeForm?.intent, .filesAdd(displayed))
        XCTAssertFalse(host.drop(urls))
        host.router.dismissForm()
        try await publishSelection(6, to: page)
        XCTAssertTrue(host.drop(urls))
        let refreshed = DisplayedRevision(project: ticket.project, id: ticket.id, revision: TicketID("6"))
        XCTAssertEqual(host.router.activeForm?.intent, .filesAdd(refreshed))
        host.router.dismissForm()
        watcher.close()
        XCTAssertTrue(host.router.receive(.deselect))
        XCTAssertTrue(host.drop(urls))
        XCTAssertEqual(host.router.activeForm?.intent, .newTicket(project: ticket.project, epic: nil))
    }

    func testArchivedTicketInAllProjectsRefusesDropsEvenAfterDeselect() throws {
        let watcher = WatchModel()
        let archived = try XCTUnwrap(WatchRow(.object([
            "id": .string("p"), "project_id": .string("p"), "name": .string("Old"), "archived": .boolean(true),
        ])))
        watcher.projects = .loaded([archived])
        let preference = TicketPagePreferences(window: nil, defaults: try isolatedPreferences()).tickets
        let host = TicketPageHost(client: try offlineClient(), watcher: watcher, preference: preference)
        watcher.open(.ticket(WatchID("p", "t")))
        XCTAssertNil(host.windowAdapter.query.project)
        XCTAssertEqual(host.windowAdapter.opened.last, ticket)
        XCTAssertFalse(host.drop([URL(filePath: "/fixture/report.txt")]))
        XCTAssertNil(host.router.activeForm)
    }

    func testNativeEpicSearchAndMemberDoNotReplaceTicketFilters() {
        let watcher = WatchModel()
        watcher.selectProject(WatchID("p", "p"))
        watcher.query.text = "ticket search"
        watcher.selectTab(.epics)
        let adapter = WatchTicketWindow(watcher: watcher)
        let epic = OpenedRecord(project: TicketID("p"), id: TicketID("e"), kind: .epic)
        let query = TicketQuery(project: TicketID("p"), search: "epic search", surface: .closed)
        adapter.remember(query, opened: [epic, ticket])
        XCTAssertEqual(watcher.tab, .epics)
        XCTAssertEqual(adapter.query, query)
        XCTAssertEqual(watcher.query.text, "ticket search")
        XCTAssertEqual(watcher.navigation.current?.destination, .ticket(WatchID("p", "t")))
        watcher.back()
        XCTAssertEqual(adapter.opened, [epic])
    }

    func testPlaceOnlySurvivesExplicitTicketSwitchForSameConnection() throws {
        let client = try offlineClient()
        let defaults = try isolatedPreferences()
        let pages = TicketPagePreferences(window: nil, defaults: defaults)
        let media = PagePreference(window: nil, defaults: defaults)
        for page in [pages.tickets, pages.epics, media] {
            page.shared = true
            page.place.keep("kept", project: "p", client: client)
            page.shared = false
            page.shared = true
            XCTAssertEqual(page.place.note(project: "p", client: client), page === media ? "" : "kept")
            XCTAssertEqual(page.place.note(project: "q", client: client), "")
        }
        pages.tickets.fallback(.revoked)
        XCTAssertEqual(pages.tickets.place.note(project: "p", client: client), "")
        pages.epics.checkPlaceScope([project, PageProject(id: "q", name: "Revoked")])
        pages.epics.checkPlaceScope([project])
        XCTAssertEqual(pages.epics.place.note(project: "p", client: client), "")
        pages.epics.place.keep("kept", project: "p", client: client)
        pages.leave()
        XCTAssertEqual(pages.epics.place.note(project: "p", client: client), "")
    }

    func testNativeSidebarChangesTravelOnceAndStaleWebStateIsRejected() throws {
        let watcher = WatchModel()
        let client = try offlineClient()
        let preference = TicketPagePreferences(window: nil, defaults: try isolatedPreferences()).tickets
        let host = TicketPageHost(client: client, watcher: watcher, preference: preference)
        let projects = [project, PageProject(id: "q", name: "Second")]
        let page = try mounted(host)
        page.scope(to: projects)
        watcher.selectProject(WatchID("q", "q"))
        watcher.open(.ticket(WatchID("q", "linked")), from: .search)
        host.windowAdapter.follow(host.commands, projects: projects)
        host.windowAdapter.follow(host.commands, projects: projects)
        XCTAssertEqual(host.commands.waiting.count, 1)
        let json = try XCTUnwrap(host.commands.waiting.first?.json)
        let sent = try JSONDecoder().decode([String: String].self, from: Data(json.utf8))
        XCTAssertEqual(sent["project"], "q")
        XCTAssertTrue(sent["open"]?.contains("linked") == true)
        XCTAssertThrowsError(try view(page, ["project_id": "p", "query": "{}"]))
        XCTAssertEqual(try view(page), sent)
        page.scope(to: [project])
        XCTAssertThrowsError(try view(page))
    }

    func testSavedViewRoundTripAndNativeConfirmation() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        let defaults = try isolatedPreferences()
        try await fixture.withSession { _ in
            let watcher = WatchModel()
            watcher.client = fixture.client
            watcher.query.text = "release"
            watcher.suppressListingReads = true
            let preference = TicketPagePreferences(window: nil, defaults: defaults).tickets
            let host = TicketPageHost(client: fixture.client, watcher: watcher, preference: preference, defaults: defaults)
            let page = try mounted(host)
            await page.prepare()
            _ = try await saved(page, ["form": "save", "name": "Release"])
            let preset = try XCTUnwrap(host.windowAdapter.savedViews(for: nil).first)
            XCTAssertTrue(preset.isActive)
            _ = try view(page, ["query": #"{"search":"other"}"#])
            let applied = try await saved(page, ["form": "apply", "id": preset.id.rawValue])
            XCTAssertEqual(watcher.query.text, "release")
            XCTAssertEqual(applied, try view(page))
            try await remove(preset, from: page, adapter: host.windowAdapter, accept: false)
            XCTAssertEqual(host.windowAdapter.savedViews(for: nil), [preset])
            try await remove(preset, from: page, adapter: host.windowAdapter, accept: true)
            XCTAssertTrue(host.windowAdapter.savedViews(for: nil).isEmpty)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    private func saved(_ page: any PageSurface, _ fields: [String: String]) async throws -> [String: String] {
        try await page.perform(PageRequest(kind: "saved_view", fields: fields, view: UUID(), number: 1))
    }

    private func remove(_ preset: SavedViewSummary, from page: any PageSurface, adapter: WatchTicketWindow, accept: Bool) async throws {
        let pending = Task { try await saved(page, ["form": "remove", "id": preset.id.rawValue]) }
        for _ in 0..<100 where adapter.removal == nil { await Task.yield() }
        XCTAssertEqual(adapter.removal, preset)
        XCTAssertEqual(adapter.savedViews(for: nil), [preset])
        adapter.answerRemoval(accept)
        do {
            _ = try await pending.value
            XCTAssertTrue(accept)
        } catch is PageRefusal {
            XCTAssertFalse(accept)
        }
    }
}
