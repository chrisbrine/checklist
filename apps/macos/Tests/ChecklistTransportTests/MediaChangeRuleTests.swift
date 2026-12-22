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
        let server = try LoopbackHTTPS(), device = SoftwareDevice(), held = Record<LoopbackHTTPS.Reply>()
        defer { server.close() }
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        service.install(on: server) { request, reply in
            guard request.path == "/v1/workspace" || request.path.contains("/media_") else { return false }
            held.add(reply)
            return true
        }
        device.permit()
        let client = server.client(storage: MemoryVault(), device: device), identity = try await client.probe().service
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: identity.serverID)
        let changes = withoutMedia.map { (event(family: $0), false) } + withMedia.map { (event(family: $0), true) } + [
            (event(family: "media_round", project: "q"), false), (event(family: nil, project: nil), true),
            (event("backup_created", family: nil, project: nil), false), (event("restore_copy_created", family: nil, project: nil), false),
        ]
        for (change, ends) in changes {
            let first = held.values.count
            let reads = queries.map { query in Task { try await client.read(query) } } + [
                Task { try await client.readMedia(.originalLease, project: "p", body: Data(#"{"project_id":"p"}"#.utf8)) },
            ]
            while held.values.count < first + reads.count { try await Task.sleep(for: .milliseconds(5)) }
            await client.invalidateProjections(for: [change])
            held.values.dropFirst(first).forEach { $0.json(["data": [:]], headers: ["Cache-Control": "no-store"]) }
            var ended: [Bool] = []
            for read in reads {
                do { _ = try await read.value; ended.append(false) }
                catch is CancellationError { ended.append(true) }
            }
            XCTAssertEqual(ended, [ends, ends, true, ends], "\(change.kind) \(change.entityKind ?? "none") \(change.projectID ?? "none")")
        }
        await client.close()
    }

    /// The takes list, a round and the list of Needs You. An original that opens comes after them.
    private var queries: [ProjectionQuery] {
        [.init(["v1", "workspace"], arguments: [.init(name: "owner_inbox_kind", value: "media")], projectID: "p", reusable: false),
         .init(["v1", "queries", "media_round_header"], projectID: "p", reusable: false),
         .init(["v1", "workspace"], arguments: [.init(name: "surface", value: "requests")], reusable: false)]
    }

    private func event(_ kind: String = "updated", family: String?, project: String? = "p") -> ResourceInvalidation {
        .init(id: UUID().uuidString, projectID: project, entityID: "x", entityKind: family, kind: kind, revision: 1,
              occurredAt: nil, delivery: nil)
    }
}
