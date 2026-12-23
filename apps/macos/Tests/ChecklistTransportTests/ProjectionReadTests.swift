import Foundation
import XCTest
@testable import ChecklistTransport

final class ProjectionReadTests: XCTestCase, @unchecked Sendable {
    func testCursorProjectionRevalidatesByQueryAndGeneration() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let tag = "\"1-\(String(repeating: "b", count: 64))\""
        let observed = Record<String?>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/projects/p/tickets" else { return false }
            let validator = request.headers["if-none-match"]
            observed.add(validator)
            let policy = request.query == "cursor=private" ? "no-store" : "private, no-cache"
            let headers = ["ETag": tag, "Cache-Control": policy]
            if validator == tag { reply.send(304, headers: headers) }
            else { reply.json(["data": ["value": request.query ?? ""]], headers: headers) }
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        _ = try await client.probe()
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        func query(_ cursor: String, generation: String = "1") -> ProjectionQuery {
            .init(["v1", "projects", "p", "tickets"], arguments: [.init(name: "cursor", value: cursor)],
                  projectID: "p", scopeGeneration: generation)
        }
        let cursor = query("page-2")
        let initial = try await client.read(cursor)
        let revalidated = try await client.read(cursor)
        XCTAssertEqual(revalidated.body, initial.body)
        _ = try await client.read(query("page-3"))
        _ = try await client.read(query("page-2", generation: "2"))
        _ = try await client.read(query("private"))
        _ = try await client.read(query("private"))
        await client.invalidateProjections(project: "p")
        _ = try await client.read(cursor)
        XCTAssertEqual(observed.values, [nil, tag, nil, nil, nil, nil, nil])
        await client.close()
    }

    func testCacheSkipsOverBudgetPageWithoutEvictingOtherEntries() throws {
        var cache = ProjectionCache()
        let small = Projection(body: Data([0]), etag: nil)
        let ordinary = try key("ordinary")
        let oversized = try key("oversized")
        cache.insert(small, for: ordinary)
        cache.insert(small, for: oversized)
        // Charging both the body and its spare capacity reaches 8 MiB before the key is added.
        cache.insert(Projection(body: Data(count: 4 * 1024 * 1024), etag: nil), for: oversized)
        XCTAssertNil(cache.value(for: oversized))
        XCTAssertEqual(cache.value(for: ordinary)?.body, small.body)
    }

    func testCacheEvictsOldestPageWhenAggregateChargeExceedsBudget() throws {
        var cache = ProjectionCache()
        let page = Projection(body: Data(count: 3 * 1024 * 1024), etag: nil)
        let first = try key("first")
        let second = try key("second")
        cache.insert(page, for: first)
        XCTAssertEqual(cache.value(for: first)?.body.count, page.body.count)
        cache.insert(page, for: second)
        XCTAssertNil(cache.value(for: first))
        XCTAssertEqual(cache.value(for: second)?.body.count, page.body.count)
    }

    private func key(_ cursor: String) throws -> ProjectionKey {
        let origin = try ServerOrigin("https://cache.test")
        let scope = InstallationScope(origin: origin, serverID: "server", incarnation: "store",
                                      authorityEpoch: "1", issuer: "owner", issuerGeneration: "1")
        let url = try XCTUnwrap(URL(string: "\(origin)/v1/tickets?cursor=\(cursor)"))
        return ProjectionKey(installation: scope, query: QueryIdentity(url: url, projectID: nil, generation: nil))
    }

    /// A read can start at the moment when its client closes, for example when the owner leaves a page and quits.
    func testAReadThatStartsWhileItsClientClosesOnlyFails() async throws {
        let http = try HTTPS(origin: ServerOrigin("https://127.0.0.1:1")), request = try http.request("GET", ["v1", "service"])
        http.close()
        do {
            _ = try await http.exchange(request)
            XCTFail("Nothing answers there")
        } catch { XCTAssertEqual(error as? ClientError, .offline) }
    }
}
