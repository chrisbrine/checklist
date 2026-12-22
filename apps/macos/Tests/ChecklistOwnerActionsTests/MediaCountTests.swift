import SwiftUI
import XCTest
@testable import ChecklistApp
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-817: each change that can move a waiting take reads the count once, and no other change reads it.
@MainActor
final class MediaCountTests: XCTestCase {
    private let otherFamilies = ["task", "ticket", "message", "delivery", "attempt", "session", "attachment", "review", "epic", "group"]
    func testOtherChangesReadNothingAndABurstReadsOnce() async throws {
        let network = MediaCountNetwork()
        try await network.open(windows: 1) { models, views in
            XCTAssertEqual(network.reads, 1)
            for family in otherFamilies { network.send(family: family) }
            network.send(family: "media_round", project: "q")
            try await processed(models[0], in: views)
            try await Task.sleep(for: .milliseconds(2_300))
            XCTAssertEqual(network.reads, 1, "Media reads after \(otherFamilies.count + 1) changes that move no take")
            network.takes.add(5)
            for _ in 0..<4 {
                network.send(family: "media_round")
                try await processed(models[0], in: views)
            }
            try await assertCount(5, in: views)
            try await Task.sleep(for: .milliseconds(2_300))
            XCTAssertEqual(network.reads, 2, "Media reads after four changes in a row")
        }
    }

    func testEveryWindowFollowsEachChangeOnce() async throws {
        let changes: [(kind: String, family: String?)] = [
            ("media_round_publish", "media_round"), ("media_decide", "media_round"), ("media_decision_withdraw", "media_round"),
            ("human_request_created", "request"), ("grant_updated", "grant"), ("updated", "family_of_a_newer_server"), ("updated", nil),
        ]
        let network = MediaCountNetwork()
        try await network.open(windows: 2) { _, views in
            for (step, change) in changes.enumerated() {
                network.takes.add(step + 2)
                network.send(change.kind, family: change.family)
                try await assertCount(step + 2, in: views)
                XCTAssertEqual(network.reads, 2 * (step + 2), "\(change)")
            }
        }
    }

    func testAReconnectAndAStreamResetReadOnce() async throws {
        let network = MediaCountNetwork()
        try await network.open(windows: 1) { _, views in
            for (count, interrupt) in [(2, { $0.write(ActivityFrame.reset) }), (3, { $0.end() })] as [(Int, (LoopbackHTTPS.Reply) -> Void)] {
                network.takes.add(count)
                interrupt(try XCTUnwrap(network.streams.values.last))
                try await assertCount(count, in: views)
                try await Task.sleep(for: .milliseconds(2_300))
                XCTAssertEqual(network.reads, count)
            }
        }
    }

    func testAnyChangeRepeatsAFailedRead() async throws {
        let network = MediaCountNetwork()
        network.takes.add(-1)
        try await network.open(windows: 1) { _, views in
            network.takes.add(4)
            network.send(family: "task")
            try await assertCount(4, in: views)
        }
    }

    private func assertCount(_ count: Int, in views: [HostedView]) async throws {
        for view in views {
            try await view.wait("\(count) waiting takes") { view.value(of: "Media review")?.hasPrefix("\(count) take") == true }
        }
    }

    private func processed(_ model: WatchModel, in views: [HostedView]) async throws {
        let before = model.invalidationID
        try await views[0].wait("the change") { model.invalidationID != before }
    }
}

/// A live stream and the takes list of project p. The last value in `takes` is its length, and -1 fails the read.
private final class MediaCountNetwork: @unchecked Sendable {
    let streams = Record<LoopbackHTTPS.Reply>(), takes = Record<Int>()
    private let lists = Record<Int>(), events = Record<Int>()
    var reads: Int { lists.values.count }

    @MainActor func open(windows: Int, _ test: ([WatchModel], [HostedView]) async throws -> Void) async throws {
        let fixture = try OwnerFixture { [self] request, reply, _ in respond(request, reply) }
        let client = fixture.client, service = fixture.service
        defer { fixture.server.close() }
        _ = try await client.probe()
        fixture.device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        let models = (0..<windows).map { _ in WatchModel() }
        let peers = WatchWorkspacePeers(primary: models[0])
        models.dropFirst().forEach(peers.register)
        let watch = Task {
            try await client.watch { try await models[0].reconcile($0, changes: $1, generation: $2, client: client) }
                status: { await models[0].connectionStatus($0) }
        }
        defer { watch.cancel() }
        let views = models.map { HostedView(ProjectWorkspace(watcher: $0, connectionLabel: "", mediaProject: .constant(nil)) { _ in }) }
        defer { views.forEach { $0.close() } }
        try await views[0].wait("the connection") { models[0].status == .current }
        for model in models { model.selectProject(WatchID("p", "p")) }
        for view in views { try await view.wait("the Media review tab") { view.isEnabled("Media review") } }
        try await test(models, views)
    }

    func send(_ kind: String = "updated", family: String?, project: String = "p") {
        let id = "event-\(events.add(0))"
        streams.values.last?.write(ActivityFrame.change(id, cursor: id, project: project, entity: .init(id: "x", kind: family), kind: kind)
            + ActivityFrame.checkpoint(id))
    }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        switch request.path {
        case "/v1/events":
            reply.stream()
            reply.write(ActivityFrame.ready("ready-\(streams.add(reply))"))
        case "/v1/projects":
            OwnerFixture.respond(reply, data: ["projects": [["id": "p", "name": "Project P", "grant_generation": "1"]]])
        case "/v1/tickets", "/v1/projects/p/tickets":
            OwnerFixture.respond(reply, data: ["schema_version": 1, "tickets_page": [
                "tasks": [], "triages": [], "ordinary_ids": [], "matched_count": 0, "scoped_count": 1, "next_cursor": NSNull(),
                "previous_cursor": NSNull(), "has_more": false, "statuses": [], "tags": [], "epics": [], "filter_triages": [],
            ]])
        case "/v1/queries/media_navigation":
            OwnerFixture.respond(reply, data: ["types": [["id": "video", "title": "Video", "project_id": "p", "enabled": true]]])
        case "/v1/workspace":
            let count = takes.values.last ?? 1
            lists.add(count)
            if count < 0 { reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]]) }
            else { OwnerFixture.respond(reply, data: ["owner_inbox": Self.page(count)]) }
        default: return false
        }
        return true
    }

    private static func page(_ count: Int) -> [String: Any] {
        ["version": 1, "status": "open", "actionable_count": count, "has_more": false, "next_cursor": NSNull(),
         "rows": (0..<count).map { mediaEntry("take-\($0)", state: "open") }]
    }
}
