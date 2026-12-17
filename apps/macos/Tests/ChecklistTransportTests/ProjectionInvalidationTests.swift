import Foundation
import XCTest
@testable import ChecklistTransport

final class ProjectionInvalidationTests: XCTestCase, @unchecked Sendable {
    func testLargeBoardCacheMetricsAndBytesSaved() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let payload = String(repeating: "x", count: 8_192)
        let tag = "\"1-\(String(repeating: "c", count: 64))\""
        service.install(on: server) { request, reply in
            guard request.path.hasPrefix("/v1/projects/p/tickets/") else { return false }
            let headers = ["ETag": tag, "Cache-Control": "private, no-cache"]
            if request.headers["if-none-match"] == tag {
                reply.send(304, headers: headers)
            } else {
                reply.json(["data": ["body": payload]], headers: headers)
            }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pairClient(client, device: device, service: service)
        let queries = (1...12).map {
            ProjectionQuery(["v1", "projects", "p", "tickets", "t-\($0)"], projectID: "p", scopeGeneration: "1")
        }
        var firstBodyBytes = 0
        for query in queries {
            firstBodyBytes += try await client.read(query).body.count
        }
        for _ in 0..<2 {
            for query in queries {
                _ = try await client.read(query)
            }
        }
        let metrics = await client.cacheMetrics()
        XCTAssertEqual(metrics.requests, 36)
        XCTAssertEqual(metrics.fullReads, 12)
        XCTAssertEqual(metrics.revalidated, 24)
        XCTAssertEqual(metrics.entryCount, 12)
        XCTAssertEqual(metrics.bytesReceived, firstBodyBytes)
        XCTAssertEqual(metrics.bytesSaved, firstBodyBytes * 2)
        XCTAssertEqual(metrics.hitRate, 24.0 / 36.0, accuracy: 0.0001)
        await client.close()
    }

    func testTargetedEventInvalidationPreservesUnrelatedProjections() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let tag = "\"1-\(String(repeating: "d", count: 64))\""
        let validators = Record<(String, String)>()
        service.install(on: server) { request, reply in
            guard request.path.hasPrefix("/v1/projects/") || request.path == "/v1/projects" else { return false }
            let inm = request.headers["if-none-match"]
            validators.add((request.path, inm ?? "<none>"))
            let headers = ["ETag": tag, "Cache-Control": "private, no-cache"]
            if inm == tag { reply.send(304, headers: headers) }
            else { reply.json(["data": ["path": request.path]], headers: headers) }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pairClient(client, device: device, service: service)
        let queries = targetedQueries()
        for query in queries { _ = try await client.read(query) }
        await client.invalidateProjections(for: [
            ResourceInvalidation(
                id: "ev-1", projectID: "p", entityID: "t-1", entityKind: "task",
                kind: "task_updated", revision: 2, occurredAt: nil, delivery: nil
            ),
        ])
        for query in queries { _ = try await client.read(query) }
        let secondRound = Dictionary(uniqueKeysWithValues: validators.values.suffix(queries.count))
        XCTAssertEqual(secondRound["/v1/projects/p/tickets"], "<none>")
        XCTAssertEqual(secondRound["/v1/projects/p/tickets/t-1"], "<none>")
        XCTAssertEqual(secondRound["/v1/projects/p/tickets/t-2"], tag)
        XCTAssertEqual(secondRound["/v1/projects/p/policy"], tag)
        XCTAssertEqual(secondRound["/v1/projects/p/taxonomy"], tag)
        XCTAssertEqual(secondRound["/v1/projects/other/tickets"], tag)
        XCTAssertEqual(secondRound["/v1/projects"], tag)
        await client.close()
    }

    func testCommittedCommandInvalidationIsTargeted() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let tag = "\"1-\(String(repeating: "e", count: 64))\""
        let validators = Record<(String, String)>()
        service.install(on: server) { request, reply in
            guard request.path.hasPrefix("/v1/projects/") else { return false }
            let inm = request.headers["if-none-match"]
            validators.add((request.path, inm ?? "<none>"))
            let headers = ["ETag": tag, "Cache-Control": "private, no-cache"]
            if inm == tag { reply.send(304, headers: headers) }
            else { reply.json(["data": [:]], headers: headers) }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pairClient(client, device: device, service: service)
        let queries = [
            ProjectionQuery(["v1", "projects", "p", "tickets", "t-1"], projectID: "p", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects", "p", "tickets", "t-2"], projectID: "p", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects", "p", "policy"], projectID: "p", scopeGeneration: "1"),
        ]
        for query in queries { _ = try await client.read(query) }
        let intent = OwnerIntent(
            method: "task_edit",
            target: .init(projectID: "p", form: "edit:t-1"),
            arguments: Data("{\"task_id\":\"t-1\",\"title\":\"New\"}".utf8)
        )
        await client.invalidateProjections(forCommitted: intent)
        for query in queries { _ = try await client.read(query) }
        let secondRound = Dictionary(uniqueKeysWithValues: validators.values.suffix(queries.count))
        XCTAssertEqual(secondRound["/v1/projects/p/tickets/t-1"], "<none>")
        XCTAssertEqual(secondRound["/v1/projects/p/tickets/t-2"], tag)
        XCTAssertEqual(secondRound["/v1/projects/p/policy"], tag)
        await client.close()
    }

    func testRevocationEpochBumpFenceAndReauthPurgeCache() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let tag = "\"1-\(String(repeating: "f", count: 64))\""
        let validators = Record<String>()
        let denyProject = Record<Bool>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/projects/p/policy" else { return false }
            validators.add(request.headers["if-none-match"] ?? "<none>")
            if denyProject.values.last == true {
                reply.json(403, ["error": ["code": "FORBIDDEN"]])
                return true
            }
            let headers = ["ETag": tag, "Cache-Control": "private, no-cache"]
            if request.headers["if-none-match"] == tag { reply.send(304, headers: headers) }
            else { reply.json(["data": ["v": 1]], headers: headers) }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pairClient(client, device: device, service: service)
        let policy = ProjectionQuery(["v1", "projects", "p", "policy"], projectID: "p", scopeGeneration: "1")
        _ = try await client.read(policy)
        _ = try await client.read(policy)
        XCTAssertEqual(validators.values, ["<none>", tag])

        device.permit()
        try await client.reauthenticate()
        _ = try await client.read(policy)
        XCTAssertEqual(validators.values.last, "<none>")

        await client.fence()
        let afterFence = await client.cacheMetrics()
        XCTAssertEqual(afterFence.entryCount, 0)
        device.permit()
        try await client.reauthenticate()
        _ = try await client.read(policy)

        denyProject.add(true)
        await assertClientError(.refused(status: 403, code: "FORBIDDEN")) { _ = try await client.read(policy) }
        await assertClientError(.revoked) { _ = try await client.read(policy) }
        let afterDeny = await client.cacheMetrics()
        XCTAssertEqual(afterDeny.entryCount, 0)
        await client.close()
    }

    private func pairClient(_ client: ChecklistClient, device: SoftwareDevice, service: ScriptedService) async throws {
        _ = try await client.probe()
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
    }

    private func assertClientError(_ expected: ClientError, _ body: () async throws -> Void) async {
        do {
            try await body()
            XCTFail("Expected \(expected)")
        } catch let error as ClientError {
            XCTAssertEqual(error, expected)
        } catch {
            XCTFail("Unexpected error \(error)")
        }
    }

    private func targetedQueries() -> [ProjectionQuery] {
        [
            ProjectionQuery(["v1", "projects", "p", "tickets"], projectID: "p", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects", "p", "tickets", "t-1"], projectID: "p", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects", "p", "tickets", "t-2"], projectID: "p", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects", "p", "policy"], projectID: "p", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects", "p", "taxonomy"], projectID: "p", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects", "other", "tickets"], projectID: "other", scopeGeneration: "1"),
            ProjectionQuery(["v1", "projects"]),
        ]
    }
}
