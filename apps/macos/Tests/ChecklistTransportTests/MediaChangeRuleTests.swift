@testable import ChecklistTestFixtures
import XCTest
@testable import ChecklistTransport

/// CL-817: one rule ends a running media read and makes the app read again. Needs You uses the same route with its own rule.
final class MediaChangeRuleTests: XCTestCase, @unchecked Sendable {
    private let withoutMedia = ["agent", "attachment", "attempt", "backup", "batch", "browser_reader", "delivery", "direction",
                                "epic", "finding", "group", "machine", "message", "object", "orchestrator", "policy", "relation",
                                "review", "session", "status", "tag", "task", "taxonomy", "ticket", "triage", "workspace"]
    private let withMedia = ["media_round", "media_review_context", "media_review_type", "media_intake", "project", "request",
                             "human_request", "import_receipt", "grant", "family_of_a_newer_server", nil]

    func testOnlyAChangeOfMediaEndsARunningMediaRead() async throws {
        let (server, client, held) = try await session()
        defer { server.close() }
        let changes = withoutMedia.map { (event(family: $0), false) } + withMedia.map { (event(family: $0), true) } + [
            (event(family: "media_round", project: "q"), false), (event(family: nil, project: nil), true),
            (event("backup_created", family: nil, project: nil), false), (event("restore_copy_created", family: nil, project: nil), false),
        ]
        for (change, ends) in changes {
            let first = held.values.count
            let reads = reads.map { read in Task { try await read(client) } }
            while held.values.count < first + reads.count { try await Task.sleep(for: .milliseconds(5)) }
            await client.invalidateProjections(for: [change])
            held.values.dropFirst(first).forEach(Self.answer)
            var ended: [Bool] = []
            for read in reads {
                do { _ = try await read.value; ended.append(false) }
                catch is CancellationError { ended.append(true) }
            }
            XCTAssertEqual(ended, [ends, ends, true, ends], "\(change.kind) \(change.entityKind ?? "none") \(change.projectID ?? "none")")
        }
        await client.close()
    }

    /// The reply can arrive before the end of its read cancels it. A media read reports the end then too, and no stale answer.
    func testAReadThatEndsAfterItsReplyIsNoStaleAnswer() async throws {
        let ended = "CancellationError()", media = event(family: "media_round"), project = event(family: "project")
        let ends: [(String, @Sendable (isolated ChecklistClient) -> Void, [String])] = [
            ("another change", { _ in }, ["read", "read", "read", "read"]),
            ("a media change", { $0.invalidateProjections(for: [media]) }, [ended, ended, "stale", ended]),
            ("a project change", { $0.invalidateProjections(for: [project]) }, [ended, ended, "stale", ended]),
            ("a command", { $0.invalidateProjections(project: "p") }, [ended, ended, "stale", ended]),
            ("a stream reset", { $0.resetProjections() }, [ended, ended, "stale", ended]),
            ("the end of the access", { $0.deny("p") }, ["stale", "stale", "stale", "revoked"]),
        ]
        let (server, client, held) = try await session()
        defer { server.close() }
        func outcome(_ read: @escaping Read, _ path: String, _ end: @Sendable (isolated ChecklistClient) -> Void) async throws -> String {
            let first = held.values.count
            let result = Task { do { _ = try await read(client); return "read" } catch { return "\(error)" } }
            while held.values.count == first { try await Task.sleep(for: .milliseconds(5)) }
            await client.endAnsweredReads(of: path, sending: { held.values.last.map(Self.answer) }, by: end)
            let outcome = await result.value
            await client.resetProjections()
            return outcome
        }
        for (name, end, expected) in ends {
            var outcomes: [String] = []
            for (read, path) in zip(reads, paths) { outcomes.append(try await outcome(read, path, end)) }
            XCTAssertEqual(outcomes, expected, name)
        }
        await client.close()
    }

    private func session() async throws -> (LoopbackHTTPS, ChecklistClient, Record<LoopbackHTTPS.Reply>) {
        let server = try LoopbackHTTPS(), device = SoftwareDevice(), held = Record<LoopbackHTTPS.Reply>()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        service.install(on: server) { request, reply in
            guard request.path == "/v1/workspace" || request.path.contains("/media_") else { return false }
            held.add(reply)
            return true
        }
        device.permit()
        let client = server.client(storage: MemoryVault(), device: device), identity = try await client.probe().service
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: identity.serverID)
        return (server, client, held)
    }

    @Sendable private static func answer(_ reply: LoopbackHTTPS.Reply) { reply.json(["data": [:]], headers: ["Cache-Control": "no-store"]) }

    /// The takes list, a round, the list of Needs You and an original that opens.
    private let paths = ["/v1/workspace", "/v1/queries/media_round_header", "/v1/workspace", "/v1/commands/media_original_read"]
    private typealias Read = @Sendable (ChecklistClient) async throws -> Projection
    private let reads: [Read] = [
        { try await $0.read(.init(["v1", "workspace"], arguments: [.init(name: "owner_inbox_kind", value: "media")], projectID: "p", reusable: false)) },
        { try await $0.read(.init(["v1", "queries", "media_round_header"], projectID: "p", reusable: false)) },
        { try await $0.read(.init(["v1", "workspace"], arguments: [.init(name: "surface", value: "requests")], reusable: false)) },
        { try await $0.readMedia(.originalLease, project: "p", body: Data(#"{"project_id":"p"}"#.utf8)) },
    ]

    private func event(_ kind: String = "updated", family: String?, project: String? = "p") -> ResourceInvalidation {
        .init(id: UUID().uuidString, projectID: project, entityID: "x", entityKind: family, kind: kind, revision: 1,
              occurredAt: nil, delivery: nil)
    }
}
