import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistNeedsYou
@testable import ChecklistPreferences
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistWatchCore
@testable import ChecklistWorkspaceWindow
import ChecklistOwner
@testable import ChecklistTransport

final class WatchFixture: @unchecked Sendable {
    let server: LoopbackHTTPS
    let service: ScriptedService
    let device: SoftwareDevice
    let client: ChecklistClient
    let vault = MemoryVault()
    let streams = Record<LoopbackHTTPS.Reply>()

    init(extra: @escaping @Sendable (LoopbackHTTPS.Request, LoopbackHTTPS.Reply, ScriptedService) -> Bool = {
        _, _, _ in false
    }) throws {
        let server = try LoopbackHTTPS()
        let device = SoftwareDevice()
        let streams = self.streams
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        self.server = server
        self.service = service
        self.device = device
        client = server.client(storage: vault, device: device)
        service.install(on: server) { request, reply in
            if request.path == "/v1/events" {
                reply.stream()
                reply.write(ActivityFrame.ready("ready"))
                streams.add(reply)
                return true
            }
            return extra(request, reply, service)
        }
    }

    @MainActor func start(_ model: WatchModel) async throws -> Task<Void, any Error> {
        _ = try await client.probe()
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        let client = client
        let watch = Task {
            try await client.watch { bootstrap, changes, generation in
                try await model.reconcile(bootstrap, changes: changes, generation: generation, client: client)
            } status: { status in
                await model.connectionStatus(status)
            }
        }
        do { try await waitForWatch { model.status == .current } }
        catch { watch.cancel(); throw error }
        return watch
    }

    static func args(_ request: LoopbackHTTPS.Request) -> [String: String] {
        let args = URLComponents(string: "https://localhost/?" + (request.query ?? ""))?.queryItems ?? []
        return Dictionary(args.map { ($0.name, $0.value ?? "") }, uniquingKeysWith: { first, _ in first })
    }

    static func view(_ args: [String: String]) -> [String: String] {
        guard let value = args["filter"], !value.contains("=") else { return [:] }
        let standard = value.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let padded = standard + String(repeating: "=", count: (4 - standard.count % 4) % 4)
        guard let data = Data(base64Encoded: padded),
              let fields = try? JSONSerialization.jsonObject(with: data) as? [String: [String: String]] else { return [:] }
        return fields["view"] ?? [:]
    }

    static func record(_ id: String, _ project: String, _ category: String,
                       title: String? = nil, epic: String = "epic") -> [String: Any] {
        ["id": id, "project_id": project, "title": title ?? id, "key": project.uppercased() + "-1",
         "status_category": category, "status_name": category == "active" ? "In progress" : category.capitalized,
         "active_attention": true, "epic_id": epic, "revision": 4, "brief": "Check the exact result."]
    }

    struct PageCursors {
        var next: String?
        var previous: String?
    }

    struct PageCounts {
        var matched = 31
        var scoped = 50
    }

    static func page(tasks: [[String: Any]], triages: [[String: Any]] = [], ordinary: [String]? = nil,
                     counts: PageCounts = .init(), cursors: PageCursors = .init()) -> [String: Any] {
        ["data": ["schema_version": 1, "tickets_page": [
            "tasks": tasks, "triages": triages, "ordinary_ids": ordinary ?? tasks.compactMap { $0["id"] as? String },
            "matched_count": counts.matched, "scoped_count": counts.scoped, "next_cursor": cursors.next as Any? ?? NSNull(),
            "previous_cursor": cursors.previous as Any? ?? NSNull(), "has_more": cursors.next != nil,
            "statuses": [["id": "active-one", "project_id": "p", "name": "Editing"]],
            "tags": [["id": "tag-a", "project_id": "p", "name": "Tools"]],
            "epics": [["id": "epic", "project_id": "p", "name": "Release tools"]],
            "filter_triages": [["id": "triage", "project_id": "p", "name": "Release plan"]],
        ]]]
    }

    static let triage: [String: WatchValue] = [
        "id": .string("triage"), "project_id": .string("p"), "name": .string("Release plan"),
        "page_member_ids": .array([.string("active"), .string("queued"), .string("review")]),
        "member_status_counts": .array([
            .object(["category": .string("active"), "name": .string("In progress"), "count": .integer(3)]),
            .object(["category": .string("queued"), "name": .string("Queued"), "count": .integer(4)]),
            .object(["category": .string("review"), "name": .string("Review"), "count": .integer(2)]),
        ]),
    ]

    static func dictionary(_ fields: [String: WatchValue]) -> [String: Any] {
        let bytes = try! JSONEncoder().encode(fields)
        return try! JSONSerialization.jsonObject(with: bytes) as! [String: Any]
    }

    @MainActor static func withProjectsOnly(
        _ body: @MainActor (WatchFixture, WatchModel) async throws -> Void
    ) async throws {
        let fixture = try WatchFixture { request, reply, _ in
            guard request.path == "/v1/projects" else { return false }
            Self.projects(reply)
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        try await body(fixture, model)
    }

    static func projects(_ reply: LoopbackHTTPS.Reply) {
        reply.json(["data": ["projects": [
            ["id": "p", "name": "Project P", "grant_generation": "1"],
            ["id": "q", "name": "Project Q", "grant_generation": "4"],
            ["id": "old", "name": "Archived Project", "archived": true],
        ]]], headers: ["ETag": "\"1-" + String(repeating: "a", count: 64) + "\""])
    }
}

@MainActor func waitForWatch(_ condition: () async -> Bool, line: UInt = #line) async throws {
    let deadline = ContinuousClock.now + .seconds(5)
    while !(await condition()) {
        guard ContinuousClock.now < deadline else {
            XCTFail("Timed out waiting for the watcher", line: line)
            throw ClientError.offline
        }
        try await Task.sleep(for: .milliseconds(20))
    }
}
