import ChecklistNotePanels
import ChecklistSharedTickets
import ChecklistTicketIntents
import Foundation
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistTicketPages
@testable import ChecklistTransport
@testable import ChecklistWatchCore

private struct ContinuityReader: PageReader {
    func read(_ address: PageAddress) async throws -> PageValue { throw PageRefusal() }
    func bytes(of file: PageFile) async throws -> PageFileHandle { throw PageRefusal() }
}

/// The desktop half of the browser's 100-change test. Keep the same connection and window throughout.
@MainActor
final class TicketContinuityTests: XCTestCase {
    private let project = PageProject(id: "p", name: "Project")
    private let events = DesktopEvents()
    private let streams = Record<LoopbackHTTPS.Reply>()
    private let phases = Record<StreamStatus>()
    private let watcher = WatchModel()

    func testLiveChangesReconnectAndNativeSwitchKeepSelectionPlaceAndPrivateDraft() async throws {
        let fixture = try service()
        let client = fixture.client
        addTeardownBlock { await client.close(); fixture.server.close() }
        try await connect(fixture)
        let preference = try makePreference()
        preference.shared = true
        watcher.selectProject(WatchID("p", "p"))
        let host = TicketPageHost(client: client, watcher: watcher, preference: preference)
        let page = try mount(host)
        _ = try view(page, [
            "project_id": "p", "query": #"{"project":"p","search":"release 🚢"}"#,
            "open": #"[{"kind":"ticket","project":"p","id":"t"}]"#,
        ])
        try await select(page, revision: "1")
        try await waitUntil { host.notes.strip.destination != nil }
        host.notes.strip.updateBody("Still editing")
        let place = try keepPlace(page)
        preference.place.keep(place, project: "p", client: client)
        let expected = try view(page)
        try await sendChanges(page, client: client)
        XCTAssertEqual(try view(page), expected)
        XCTAssertEqual(host.notes.strip.draft.body, "Still editing")
        XCTAssertEqual(host.notes.strip.selection?.revision, TicketID("101"))
        try XCTUnwrap(streams.values.last).drop()
        try await waitUntil { self.phases.values.contains(.stale) }
        page.end()
        await client.wakeReconnect()
        try await waitUntil { self.streams.values.count >= 2 && self.phases.values.last == .current }
        XCTAssertEqual(fixture.requests("/v1/events").last?.headers["last-event-id"], "change-100")
        try await checkRecovery(client, preference, expected, place)
        XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
    }

    private func makePreference() throws -> PagePreference {
        let suite = "org.checklist.continuity.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: suite) }
        return TicketPagePreferences(window: nil, defaults: defaults).tickets
    }

    private func checkRecovery(
        _ client: ChecklistClient, _ preference: PagePreference, _ expected: [String: String], _ place: String
    ) async throws {
        for switchToNative in [true, false] {
            let next = TicketPageHost(client: client, watcher: watcher, preference: preference)
            let restored = try mount(next)
            XCTAssertEqual(try view(restored), expected)
            XCTAssertEqual(preference.place.note(project: "p", client: client), place)
            try await select(restored, revision: "101")
            try await waitUntil { next.notes.strip.destination != nil }
            XCTAssertEqual(next.notes.strip.draft.body, "Still editing")
            if switchToNative {
                XCTAssertTrue(next.router.receive(.nativePage))
                XCTAssertFalse(preference.shared)
                XCTAssertEqual(watcher.query.text, "release 🚢")
                XCTAssertEqual(watcher.expandedTriages, [WatchID("p", "g")])
                XCTAssertEqual(watcher.navigation.current?.destination, .ticket(WatchID("p", "t")))
                preference.shared = true
            }
            restored.end()
        }
    }

    private func sendChanges(_ page: any PageSurface, client: ChecklistClient) async throws {
        let stream = DesktopStream(scope: PageScope([project])) { page.classes(of: $0) }
        let subscription = events.add(stream, client: client)
        defer { events.remove(subscription) }
        var tickets: [String] = []
        stream.send = { frame in
            guard frame["type"] as? String == "change", let classes = frame["classes"] as? [String],
                  classes.contains("tickets"), let id = frame["id"] as? String else { return }
            tickets.append(id)
        }
        try stream.subscribe(after: "view_0")
        let connection = try XCTUnwrap(streams.values.last)
        connection.write((1...100).map { index in
            ActivityFrame.change("id-\(index)", cursor: "change-\(index)", project: "p",
                                 entity: .init(revision: Int64(index + 1)))
        }.joined())
        try await waitUntil { tickets.count >= 100 }
        XCTAssertEqual(tickets, Array(repeating: "t", count: 100))
        try await select(page, revision: "101")
    }

    private func mount(_ host: TicketPageHost) throws -> any PageSurface {
        let registry = host.registry(projects: [project], start: TicketsSurfaceStart(projectID: "p"))
        return try XCTUnwrap(registry.page("tickets"))(ContinuityReader())
    }

    private func view(_ page: any PageSurface, _ fields: [String: String] = [:]) throws -> [String: String] {
        try XCTUnwrap(page.received(PageRequest(kind: "view", fields: fields, view: UUID(), number: 1)))
    }

    private func keepPlace(_ page: any PageSurface) throws -> String {
        let position = try wire(["kind": "tickets", "tab": "tickets", "project": "p", "scrollTop": 530,
                                 "openTriages": [["project": "p", "id": "g"]]])
        let place = try XCTUnwrap(page.kept(of: PageValue(position)))
        let saved = try JSONDecoder().decode(WatchValue.self, from: Data(place.utf8))
        XCTAssertEqual(saved["scrollTop"], position["scrollTop"])
        XCTAssertEqual(saved["openTriages"], position["openTriages"])
        XCTAssertFalse(place.contains("release"))
        XCTAssertFalse(place.contains("Still editing"))
        return place
    }

    private func select(_ page: any PageSurface, revision: String) async throws {
        let path = "/v1/projects/p1_70/tickets"
        let address = try PageAddress(path, route: NativeProjection.route(path, in: page.routes))
        let rows = [["ticket": ["project_id": "p", "id": "t", "revision": revision]],
                    ["triage": ["project_id": "p", "id": "g", "revision": "1"]]]
        let reply = try wire(["tickets_page": ["project_id": "p", "units": rows]])
        try page.delivered(PageValue(reply), for: address)
        let fields = ["project_id": "p", "task_id": "t", "revision": revision]
        let action = PageRequest(kind: "ticket_selection", fields: fields, view: UUID(), number: Int(revision) ?? 0)
        _ = try page.received(action)
        _ = try await page.perform(action)
    }

    private func connect(_ fixture: OwnerFixture) async throws {
        let client = fixture.client
        _ = try await client.probe()
        fixture.device.permit()
        try await client.pair(approvalID: fixture.service.approval, code: fixture.service.code,
                              confirmedServerID: fixture.service.serverID)
        let apply: ChecklistClient.Apply = { [events] _, changes, generation in
            try await MainActor.run {
                try generation.publish { events.publish(changes, reset: false, client: client) }
            }
        }
        let feed = Task { [phases] in
            try await client.watch(apply: apply, status: { phases.add($0) })
        }
        addTeardownBlock { feed.cancel(); _ = await feed.result }
        try await waitUntil { self.phases.values.last == .current }
    }

    private func service() throws -> OwnerFixture {
        try OwnerFixture { [streams] request, reply, _ in
            switch request.path {
            case "/v1/events":
                reply.stream()
                streams.add(reply)
                reply.write(ActivityFrame.ready("ready"))
            case "/v1/projects/p/tickets/t":
                OwnerFixture.respond(reply, data: ["id": "t", "project_id": "p", "title": "Release"])
            case "/v1/projects/p/tickets/t/context":
                OwnerFixture.respond(reply, data: ["owner_note_destination": [
                    "project_id": "p", "task_id": "t", "writable": true, "token": "destination",
                    "recipients": [["session_id": "s", "authorization_generation": "1", "display": "A", "role": "holder"]],
                ]])
            default: return false
            }
            return true
        }
    }

    private func waitUntil(line: UInt = #line, _ ready: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(6)
        while !ready() {
            guard ContinuousClock.now < deadline else {
                XCTFail("Timed out waiting for ticket state", line: line)
                throw CancellationError()
            }
            try await Task.sleep(for: .milliseconds(15))
        }
    }
}
