@testable import ChecklistConnection
@testable import ChecklistNeedsYou
import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport
@testable import ChecklistWatchCore

@MainActor
final class OwnerInboxStreamTests: XCTestCase {
    func testOwnerCredentialsAreDisabledForWindowSmoke() {
        XCTAssertTrue(ConnectionModel(windowSmoke: false).credentialsEnabled)
        XCTAssertFalse(ConnectionModel(windowSmoke: true).credentialsEnabled)
    }

    func testWorkspace503ReplaysOrdinaryRequestThroughSharedCallback() async throws {
        try await assertWorkspaceFailureReplays(overlap: false)
    }

    func testForegroundWorkspaceFailureReplaysSupersededReconciliation() async throws {
        try await assertWorkspaceFailureReplays(overlap: true)
    }

    private func assertWorkspaceFailureReplays(overlap: Bool) async throws {
        let streams = Record<LoopbackHTTPS.Reply>()
        let changes = Record<Bool>()
        let failures = Record<Int>()
        let heldReads = Record<LoopbackHTTPS.Reply>()
        let fixture = try replayFixture(overlap: overlap, streams: streams, changes: changes,
                                        failures: failures, heldReads: heldReads)
        defer { fixture.server.close() }
        let (watcher, inbox, watch) = try await startInboxWatch(fixture)
        let client = fixture.client
        defer { watch.cancel() }
        try await waitUntil { watcher.status == .current && inbox.count == 0 && streams.values.count == 1 }
        let event = ActivityFrame.change("created", cursor: "request-frontier", project: "p",
                                         entity: .init(id: "replayed-request", kind: "request"),
                                         kind: "human_request_created")
        changes.add(true)
        try XCTUnwrap(streams.values.first).write(event)
        if overlap {
            try await waitUntil { heldReads.values.count == 1 }
            inbox.invalidate()
            let foreground = Task { try await inbox.read(using: client) }
            defer { foreground.cancel() }
            try await waitUntil { heldReads.values.count == 2 }
            let reads = fixture.requests("/v1/workspace")
            XCTAssertEqual(reads.count, 3)
            XCTAssertEqual(reads.dropLast().last?.query, reads.last?.query)
            Self.replyUnavailable(try XCTUnwrap(heldReads.values.last))
            try await foreground.value
            XCTAssertNotNil(inbox.issue)
            XCTAssertNil(inbox.count)
        } else {
            try await waitUntil { failures.values == [503] }
        }
        do { try await waitUntil { streams.values.count == 2 } }
        catch { return XCTFail("The failed workspace read did not reopen the stream for replay") }
        XCTAssertEqual(fixture.requests("/v1/events").last?.headers["last-event-id"], "initial")
        let replay = try XCTUnwrap(streams.values.last)
        replay.write(event)
        replay.write(ActivityFrame.ready("request-frontier"))
        try await waitUntil { watcher.status == .current && inbox.count == 1 }
        XCTAssertNil(inbox.issue)
        await client.close()
    }

    private nonisolated static func replyUnavailable(_ reply: LoopbackHTTPS.Reply) {
        reply.json(503, ["error": ["code": "TEMPORARILY_UNAVAILABLE", "details": [:]]])
    }

    func testOffProjectRequestAndSlowRevocationOnTheExistingStream() async throws {
        let events = Record<LoopbackHTTPS.Reply>()
        let replacement = Record<LoopbackHTTPS.Reply>()
        let state = Record<String>()
        let fixture = try revocationFixture(events: events, replacement: replacement, state: state)
        defer { fixture.server.close() }
        let (watcher, inbox, watch) = try await startInboxWatch(fixture)
        let client = fixture.client
        defer { watch.cancel() }
        try await waitUntil { watcher.status == .current && inbox.count == 0 && events.values.count == 1 }
        watcher.selectProject(WatchID("p", "p"))
        try await waitUntil { watcher.projects.value != nil }
        let ticketReads = fixture.requests("/v1/projects/p/tickets").count
        XCTAssertEqual(ticketReads, 0)

        let stream = try XCTUnwrap(events.values.first)
        state.add("created")
        stream.write(ActivityFrame.change("request-create", cursor: "request-frontier", project: "q",
                                          entity: .init(id: "other-request", kind: "request"), kind: "human_request_created"))
        try await waitUntil { inbox.count == 1 }
        XCTAssertEqual(fixture.requests("/v1/projects/p/tickets").count, ticketReads)
        XCTAssertTrue(inbox.allows("q", visible: ["q".opaqueID]))

        state.add("revoke")
        stream.write(ActivityFrame.change("revoke", cursor: "revoke-frontier", project: "q", entity: .init(kind: "grant"),
                                          kind: "grant_revoked"))
        try await waitUntil { !replacement.values.isEmpty }
        XCTAssertTrue(inbox.loading)
        XCTAssertNil(inbox.count)
        XCTAssertFalse(inbox.allows("q", visible: ["q".opaqueID]))
        Self.replyInbox(try XCTUnwrap(replacement.values.first), rows: [])
        try await waitUntil { inbox.count == 0 && !inbox.loading }

        state.add("hidden")
        stream.write(ActivityFrame.change("hidden-request", cursor: "hidden-frontier", project: "p",
                                          entity: .init(id: "hidden-request", kind: "request"), kind: "human_request_created"))
        try await waitUntil { inbox.count == 1 && !inbox.loading }
        try await inbox.read(using: client)
        XCTAssertEqual(inbox.count, 1)
        XCTAssertEqual(fixture.requests("/v1/events").count, 1)
        await client.close()
    }

    func testBadgeReadRejectsAnInconsistentOpenCount() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/workspace" else { return false }
            Self.replyInbox(reply, rows: [fixtureEntry("request", "first")], count: 3)
            return true
        }
        try await fixture.withSession { _ in
            let inbox = OwnerInboxModel()
            try await inbox.read(using: fixture.client)
            XCTAssertNil(inbox.count)
            XCTAssertNotNil(inbox.issue)
            XCTAssertEqual(fixture.requests("/v1/workspace").count, 1)
        }
    }

    private func replayFixture(overlap: Bool, streams: Record<LoopbackHTTPS.Reply>, changes: Record<Bool>,
                               failures: Record<Int>, heldReads: Record<LoopbackHTTPS.Reply>) throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/events":
                reply.stream()
                if request.headers["last-event-id"] == nil { reply.write(ActivityFrame.ready("initial")) }
                streams.add(reply)
            case "/v1/orchestrator":
                OwnerFixture.respond(reply, data: ["designation": NSNull()])
            case "/v1/projects":
                OwnerFixture.respond(reply, data: ["projects": [["id": "p", "name": "P", "grant_generation": "1"]]])
            case "/v1/tickets":
                Self.replyEmptyTickets(reply)
            case "/v1/workspace":
                Self.replyReplayWorkspace(reply, overlap: overlap, changes: changes, failures: failures, heldReads: heldReads)
            default: return false
            }
            return true
        }
    }

    private nonisolated static func replyReplayWorkspace(
        _ reply: LoopbackHTTPS.Reply, overlap: Bool, changes: Record<Bool>,
        failures: Record<Int>, heldReads: Record<LoopbackHTTPS.Reply>
    ) {
        guard changes.values.last == true else { Self.replyInbox(reply, rows: []); return }
        if overlap && heldReads.values.count < 2 {
            heldReads.add(reply)
        } else if !overlap && failures.values.isEmpty {
            failures.add(503)
            Self.replyUnavailable(reply)
        } else {
            Self.replyInbox(reply, rows: [fixtureEntry("request", "replayed-request")])
        }
    }

    private func revocationFixture(events: Record<LoopbackHTTPS.Reply>, replacement: Record<LoopbackHTTPS.Reply>,
                                    state: Record<String>) throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/events":
                reply.stream()
                reply.write(ActivityFrame.ready("ready"))
                events.add(reply)
            case "/v1/orchestrator": OwnerFixture.respond(reply, data: ["designation": NSNull()])
            case "/v1/projects":
                OwnerFixture.respond(reply, data: ["projects": [
                    ["id": "p", "name": "P", "grant_generation": "1"],
                    ["id": "q", "name": "Q", "grant_generation": "1"],
                ]])
            case "/v1/tickets", "/v1/projects/p/tickets":
                Self.replyEmptyTickets(reply)
            case "/v1/workspace":
                switch state.values.last {
                case "revoke": replacement.add(reply)
                case "created":
                    var row = fixtureEntry("request", "other-request")
                    row["project_id"] = "q"
                    row["title"] = "Off-project request"
                    Self.replyInbox(reply, rows: [row])
                case "hidden": Self.replyInbox(reply, rows: [fixtureEntry("request", "hidden-request")])
                default: Self.replyInbox(reply, rows: [])
                }
            default: return false
            }
            return true
        }
    }

    private func startInboxWatch(_ fixture: OwnerFixture) async throws -> (WatchModel, OwnerInboxModel, Task<Void, any Error>) {
        let client = try await fixture.pairClient()
        let watcher = WatchModel()
        let inbox = OwnerInboxModel()
        let connection = ConnectionModel(windowSmoke: true, client: client)
        connection.watcher = watcher
        connection.inbox = inbox
        let watch = Task {
            try await client.watch { bootstrap, changes, generation in
                try await connection.apply(bootstrap, changes: changes, generation: generation, from: client)
            } status: { phase in
                await watcher.connectionStatus(phase)
            }
        }
        return (watcher, inbox, watch)
    }

    private nonisolated static func replyEmptyTickets(_ reply: LoopbackHTTPS.Reply) {
        OwnerFixture.respond(reply, data: ["schema_version": 1, "tickets_page": [
            "tasks": [], "triages": [], "ordinary_ids": [], "matched_count": 0, "scoped_count": 0,
            "has_more": false, "statuses": [], "tags": [], "epics": [], "filter_triages": [],
        ]])
    }

    private nonisolated static func replyInbox(_ reply: LoopbackHTTPS.Reply, rows: [[String: Any]], count: Int? = nil,
                                               more: String? = nil) {
        OwnerFixture.respond(reply, data: ["owner_inbox": ["version": 1, "status": "open",
            "actionable_count": count ?? rows.count, "rows": rows, "has_more": more != nil,
            "next_cursor": more as Any? ?? NSNull()]])
    }

    private func waitUntil(_ condition: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while !condition() {
            guard ContinuousClock.now < deadline else { throw ClientError.offline }
            try await Task.sleep(for: .milliseconds(15))
        }
    }
}
