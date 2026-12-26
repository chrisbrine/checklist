import XCTest
@testable import ChecklistEvidence
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistPreferences
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistOwner
@testable import ChecklistTransport

/// What the real server answered for five requests that a worker made and the owner moved with signed commands
/// (`/evidence/checklist/2026-12-26-nalgrove-cl-925/real`). A request that nobody recorded fails the test.
private final class Recording: @unchecked Sendable {
    let project: String
    let requests: [String: String]
    private let lock = NSLock()
    private var stage: [String: WatchValue]
    private let after: [String: WatchValue]
    let missing = Record<String>()

    init() throws {
        let root = URL(filePath: #filePath).deletingLastPathComponent().appending(path: "Fixtures/alert-replies.json")
        let file = try JSONDecoder().decode(WatchValue.self, from: Data(contentsOf: root))
        project = try file.requiredText("project")
        requests = file["requests"].fields.compactMapValues(\.string)
        func keyed(_ name: String) -> [String: WatchValue] {
            Dictionary(file[name].fields.map { (Self.key($0.key), $0.value) }) { first, _ in first }
        }
        (stage, after) = (keyed("before"), keyed("after"))
    }

    /// The same address, whatever the order of its names is.
    private static func key(_ address: String) -> String {
        let parts = URLComponents(string: address)
        let query = (parts?.queryItems ?? []).map { $0.name + "=" + ($0.value ?? "") }.sorted().joined(separator: "&")
        return (parts?.path ?? "") + "?" + query
    }

    func goOn() { lock.withLock { stage = after } }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let key = Self.key(request.path + (request.query.map { "?" + $0 } ?? ""))
        guard let recorded = lock.withLock({ stage[key] }), let status = recorded["status"].integer,
              let body = try? JSONEncoder().encode(recorded["body"]) else {
            if !request.path.hasPrefix("/v1/auth/"), !["/v1/service", "/v1/events", "/v1/workspace/bootstrap"].contains(request.path) { _ = missing.add(key) }
            return false
        }
        reply.send(Int(status), bytes: body, headers: ["Content-Type": "application/json", "Cache-Control": "no-store"])
        return true
    }
}

@MainActor
final class NeedsYouAlertTests: XCTestCase {
    /// The alert, the request on the desk and the reply for the page, for one of the five requests.
    private func assertOpens(_ name: String, _ alerts: [DesktopAlertSignal], _ recording: Recording, _ client: ChecklistClient) async throws {
        let id = try XCTUnwrap(recording.requests[name]), project = recording.project
        let alert = try XCTUnwrap(alerts.first { if case .needsYou(project, id, _) = $0.target { true } else { false } }, "No alert for \(name)")
        guard case .needsYou(_, _, let review) = alert.target else { return }
        XCTAssertEqual(review, name == "rebound" ? "review-one" : nil)

        let made = AlertNotificationRoute(installation: "one", signal: alert)
        let route = try XCTUnwrap(AlertNotificationRoute.decode(JSONEncoder().encode(made), identifier: made.identifier))
        XCTAssertEqual(route.clicked(installation: "one", eligible: []), alert.target, "No list has it any more")

        let visit = NeedsYouVisit(window: UUID(), defaults: UserDefaults()), target = RequestTarget(project: project.opaqueID, request: id.opaqueID, review: review.opaqueID)
        visit.show(target)
        let bridge = NeedsYouBridge(client, visit: visit, links: .init(ticket: { _ in }, project: { _ in }, sheet: { _ in }))
        let versions = try await assertPage(name, id, recording, client)
        try await bridge.select(target.shared, at: versions)
        XCTAssertEqual(bridge.session?.desk.target.request, id.opaqueID, name)
        XCTAssertEqual(visit.notice, name == "rebound" ? "This request changed since the alert." : nil, name)
        let status: [String: InboxStatus] = ["open": .open, "rebound": .open, "snoozed": .snoozed, "answered": .answered, "canceled": .answered]
        XCTAssertEqual(bridge.session?.desk.request?.entry.status, status[name], name)
        if ["answered", "canceled"].contains(name) { XCTAssertEqual(bridge.session?.desk.request?.allowed.isEmpty, true, "\(name) can only be read") }
    }

    /// What the page reads, and the strip that it may ask for. Gives the versions that it shows.
    private func assertPage(_ name: String, _ id: String, _ recording: Recording, _ client: ChecklistClient) async throws -> NeedsYouVersions {
        let desk = ScriptedDesk(), project = PageProject(id: recording.project, name: "Recorded")
        let surface = NeedsYouSurface(projects: [project], desk: desk)
        let reads = DesktopReads(surface: surface, rules: PageRules(surface), scope: PageScope([project]), view: "v", source: PageSource(fetch: { query in
            let reply = try await client.read(query)
            return (reply.body, reply.etag)
        }, load: { _, _ in throw WatchIssue.denied }))
        let reply = try await reads.read("/v1/projects/\(project.selector)/requests/\(id)?more=1", validator: "")
        let body = try JSONDecoder().decode(WatchValue.self, from: Data(XCTUnwrap(reply["body"] as? String).utf8))
        let words = ["open": "open", "rebound": "open", "snoozed": "snoozed", "answered": "answered", "canceled": "canceled"]
        XCTAssertEqual(body["data"]["item"]["summary"]["status"].string, words[name], name)
        XCTAssertEqual(body["data"]["item"]["summary"]["id"].string, id)
        let summary = body["data"]["item"]["summary"], moved = ["open": "1", "rebound": "3"][name] ?? "2"
        let versions = try NeedsYouVersions(revision: summary.requiredText("revision"), form: summary.requiredText("form_revision"))
        XCTAssertEqual(versions.revision, moved, "The real server counted each change of \(name)")
        func select(_ revision: String, _ number: Int) async throws -> [String: String] {
            let ask = PageRequest(kind: "request_selection", fields: ["project_id": project.id, "request_id": id, "revision": revision, "form_revision": versions.form],
                                  view: UUID(), number: number)
            _ = try surface.received(ask)
            return try await surface.perform(ask)
        }
        do { _ = try await select("9", 1); XCTFail("A version that no reply had") } catch {}
        let shown = try await select(versions.revision, 2)
        XCTAssertNotNil(shown["presentation"], "The page may select a request in the state \(name)")
        return versions
    }

    func testAlertsOpenTheirRequestInEveryStateWithTheRepliesOfTheRealServer() async throws {
        let recording = try Recording(), fixture = try OwnerFixture { request, reply, _ in recording.respond(request, reply) }
        try await fixture.withSession { _ in
            let alerts = try await AlertProjection.assigned(StorageClient(fixture.client))
            // The fixture of the server has one more request of its own.
            XCTAssertEqual(alerts.count, 6)
            let before = try await OwnerInboxPage.count(fixture.client, namespace: "count")
            XCTAssertEqual(before, 6)
            recording.goOn()
            for name in ["open", "snoozed", "answered", "canceled", "rebound"] { try await assertOpens(name, alerts, recording, fixture.client) }
            let after = try await OwnerInboxPage.count(fixture.client, namespace: "count-after")
            XCTAssertEqual(after, 3, "Snoozed, answered and canceled ones count no more, and opening one changes nothing")
            XCTAssertEqual(recording.missing.values, [], "The app asked for something that the real server was not asked")
        }
    }

    /// Why the alerts were blind before: the server knows this name only for a key approval.
    func testTheFormerLinkIsRefusedByTheRealServer() async throws {
        let recording = try Recording(), fixture = try OwnerFixture { request, reply, _ in recording.respond(request, reply) }
        recording.goOn()
        try await fixture.withSession { _ in
            for kind in [InboxEntry.Kind.request, .review] {
                let id = InboxEntry.ID(project: recording.project, kind: kind, id: recording.requests["open"] ?? "")
                do { _ = try await OwnerInboxPage.exact(fixture.client, id: id, status: .open); XCTFail("\(kind)") }
                catch { XCTAssertEqual(error as? ClientError, .refused(status: 400, code: "INVALID_INPUT")) }
            }
        }
    }
}
