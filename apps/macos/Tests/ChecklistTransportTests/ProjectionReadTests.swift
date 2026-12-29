@testable import ChecklistTestFixtures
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
    /// It fails, and nothing leaves. Each request tells the server whether `close()` had returned when it started.
    func testNoRequestLeavesAClosedSession() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        server.route { _, reply in reply.json([:]) }
        for attempt in 0..<30 {
            let http = HTTPS(origin: server.directOrigin, configuration: .ephemeral, testRoots: [server.certificate]), closed = Record<Bool>()
            let reads = (0..<8).map { place in
                Task.detached {
                    try? await Task.sleep(for: .microseconds(place * 40))
                    return await Self.read(http, isLate: !closed.values.isEmpty)
                }
            }
            try? await Task.sleep(for: .microseconds(attempt * 12))
            http.close()
            closed.add(true)
            for read in reads { _ = await read.value }
            let error = await Self.read(http, isLate: true)
            XCTAssertTrue(error is CancellationError, "\(String(describing: error))")
        }
        try await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(server.requests.filter { $0.path == "/late" }.count, 0)
    }

    private static func read(_ http: HTTPS, isLate: Bool) async -> (any Error)? {
        do { _ = try await http.exchange(http.request("GET", [isLate ? "late" : "early"])) } catch { return error }
        return nil
    }

    func testCanonicalJSONAndWatchValueFastParserParityAndValidation() throws {
        let sample = #"{"\uE000":1,"\uD83D\uDE00":"hi\n\"\\","negZero":-0.0,"big":9007199254740991,"flt":1.5,"arr":[true,false,null,-42]}"#
        let data = Data(sample.utf8)
        try CanonicalJSON.validate(data)
        let canonical = try CanonicalJSON.encode(data)
        let expected = #"{"arr":[true,false,null,-42],"big":9007199254740991,"flt":1.5,"negZero":0,"😀":"hi\n\"\\","":1}"#
        XCTAssertEqual(String(decoding: canonical, as: UTF8.self), expected)
        XCTAssertEqual(try WatchValue.decode(from: data), try JSONDecoder().decode(WatchValue.self, from: data))
        let envelope = Data(#"{"data":{"id":"t1","count":7,"ok":true}}"#.utf8)
        XCTAssertEqual(try WatchValue.decodeEnvelope(from: envelope),
                       try JSONDecoder().decode(WatchValue.self, from: Data(#"{"id":"t1","count":7,"ok":true}"#.utf8)))
        for bad in [#"{"a":1,"a":2}"#, #"{"s":"\uD800"}"#, #"{"n":1e999}"#] {
            XCTAssertThrowsError(try CanonicalJSON.validate(Data(bad.utf8)))
            XCTAssertThrowsError(try CanonicalJSON.encode(Data(bad.utf8)))
        }
        for _ in 0..<250 { _ = try CanonicalJSON.encode(data) }
    }

    func testFrameParserChunkedDeliveryAndSizeBounds() throws {
        var parser = FrameParser()
        let wire = "\u{feff}:ping\r\nevent: change\nid: c-1\ndata: {\"a\":1}\ndata: {\"b\":2}\r\n\r\n"
        var frames: [Frame] = []
        let bytes = Data(wire.utf8)
        for offset in stride(from: 0, to: bytes.count, by: 5) {
            frames.append(contentsOf: try parser.push(bytes[offset..<min(offset + 5, bytes.count)]))
        }
        XCTAssertEqual(frames.count, 1)
        XCTAssertEqual(frames[0].type, "change")
        XCTAssertEqual(frames[0].cursor, "c-1")
        XCTAssertEqual(String(decoding: frames[0].data, as: UTF8.self), "{\"a\":1}\n{\"b\":2}")

        var overLine = FrameParser()
        XCTAssertThrowsError(try overLine.push(Data(repeating: 65, count: FrameParser.maxLineBytes + 1))) { error in
            XCTAssertEqual(error as? ClientError, .responseTooLarge)
        }
        var overEvent = FrameParser()
        let line = Data(("data: " + String(repeating: "x", count: 32 * 1024) + "\n").utf8)
        XCTAssertThrowsError(try { for _ in 0..<10 { _ = try overEvent.push(line) } }()) { error in
            XCTAssertEqual(error as? ClientError, .responseTooLarge)
        }
    }

    func testSSEReadyFlushesImmediatelyAndDuplicateAdvancesCursor() async throws {
        let reconciled = Record<[ResourceInvalidation]>()
        let batch = EventBatch(
            coverage: Coverage(cursor: "c0", fromBootstrap: false, applied: ["dup-1".opaqueID]),
            reconcile: { changes in reconciled.add(changes) },
            cancelReader: {}
        )
        let dupPayload = Data(#"{"event_id":"dup-1","kind":"updated","entity_kind":"task","entity_id":"t1"}"#.utf8)
        try await batch.receive(Frame(type: "change", cursor: "c1", data: dupPayload))
        let start = ContinuousClock.now
        try await batch.receive(Frame(type: "ready", cursor: "c2", data: Data()))
        try await batch.reconcileReady()
        let elapsed = ContinuousClock.now - start
        XCTAssertLessThan(elapsed, .milliseconds(150), "SSE ready frame must not sleep 200ms")
        let coverage = await batch.coverage
        XCTAssertEqual(coverage.cursor, "c2")
        XCTAssertTrue(reconciled.values.isEmpty, "Duplicate event must advance cursor without re-reconciling")
        await batch.finish(commitPending: false)
    }

    func testReadLeaseCommandsDoNotCancelInFlightAttachmentRead() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let held = Record<LoopbackHTTPS.Reply>()
        service.install(on: server) { request, reply in
            guard request.path == "/v1/queries/attachment_read" else { return false }
            held.add(reply)
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        _ = try await client.probe()
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        let readTask = Task {
            try await client.read(.init(["v1", "queries", "attachment_read"],
                                        arguments: [.init(name: "project_id", value: "p")], projectID: "p", reusable: false))
        }
        let deadline = ContinuousClock.now + .seconds(3)
        while held.values.isEmpty, ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        XCTAssertEqual(held.values.count, 1)
        for method in ["attachment_read", "attachment_read_release", "media_original_read"] {
            await client.invalidateProjections(forCommitted: OwnerIntent(
                method: method, target: .init(projectID: "p", form: "\(method):lease"), arguments: Data("{}".utf8)
            ))
        }
        held.values[0].json(["data": ["id": "a1"]], headers: ["Cache-Control": "no-store"])
        let value = try await readTask.value.decode(WatchValue.self)
        XCTAssertEqual(value["id"].string, "a1")
        await client.close()
    }

    func testWatchValueInt64BoundaryAndUnderflowParity() throws {
        let cases = [
            "-9223372036854775808", "-9223372036854775809", "-9223372036854776320",
            "9223372036854775807", "9223372036854775808", "-0", "-0.0", "1e2",
        ]
        for raw in cases {
            let data = Data("{\"n\":\(raw)}".utf8)
            let fast = try WatchValue.decode(from: data)
            let foundation = try JSONDecoder().decode(WatchValue.self, from: data)
            XCTAssertEqual(fast, foundation, "Parity mismatch for \(raw)")
        }
        let underflow = try WatchValue.decode(from: Data("-9223372036854775809".utf8))
        XCTAssertEqual(underflow, .number(-9_223_372_036_854_775_808.0))
        XCTAssertNil(underflow.integer, "Int64.min - 1 must decode as .number, not .integer(Int64.min)")
    }
}
