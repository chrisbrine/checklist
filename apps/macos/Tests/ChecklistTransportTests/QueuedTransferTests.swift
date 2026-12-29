@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistTransport

extension TransportTests {
    func testNativeAndDesktopTransfersShareTwoLiveSlots() async throws {
        let (server, device, service, client) = try makeTransferFixture()
        defer { server.close() }
        let replies = Record<LoopbackHTTPS.Reply>()
        let prefix = "/checklist-managed/projects/p/"
        service.install(on: server) { request, reply in
            guard request.path.hasPrefix(prefix) else { return false }
            XCTAssertNil(request.headers["authorization"])
            XCTAssertNil(request.headers["cookie"])
            replies.add(reply)
            return true
        }
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let scope = try await client.currentScope()
        let folder = try makeScratch("desktop-transfers")
        defer { retireScratch(folder) }
        let bytes = Data("verified queue fixture".utf8)
        var tasks = [Task<Data, Error>]()
        defer { tasks.forEach { $0.cancel() } }
        for (index, name) in ["native-original", "shared-icon", "shared-original", "native-preview"].enumerated() {
            let grant = TransferGrant(
                url: try XCTUnwrap(URL(string: "\(server.directOrigin)\(prefix)\(name)?lease=test")), scope: scope, projectID: "p",
                payload: .init(bytes: Int64(bytes.count), sha256: bytes.sha256), expiresAt: Date().addingTimeInterval(60),
                headers: ["x-checklist-grant": UUID().uuidString.lowercased()]
            )
            tasks.append(Task { try await self.receive(client, grant, at: folder.appending(path: name), file: index.isMultiple(of: 2)) })
            if index < 2 { try await waitFor { replies.values.count == index + 1 } }
            else { try await waitForQueue(client, count: index - 1) }
        }
        XCTAssertEqual(replies.values.count, 2)
        for index in tasks.indices {
            try await waitFor { replies.values.count >= min(index + 2, tasks.count) }
            XCTAssertEqual(replies.values.count, min(index + 2, tasks.count))
            replies.values[index].send(200, bytes: bytes, headers: ["Cache-Control": "no-store"])
            let received = try await tasks[index].value
            XCTAssertEqual(received, bytes)
        }
        XCTAssertEqual(server.requests.filter { $0.path == "/v1/events" }.count, 1)
        await client.close()
    }

    func waitForQueue(_ client: ChecklistClient, count: Int) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while await client.transferQueue.queued != count, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        let queued = await client.transferQueue.queued
        XCTAssertEqual(queued, count)
    }

    private func receive(_ client: ChecklistClient, _ grant: TransferGrant, at url: URL, file: Bool) async throws -> Data {
        if !file { return try await client.downloadPreview(grant) }
        try Data().write(to: url)
        let handle = try FileHandle(forWritingTo: url)
        defer { try? handle.close() }
        try await client.download(grant, toStagingFile: handle)
        return try Data(contentsOf: url)
    }

    func testChunkedDownloadsVerifyStreamingSHA256AndSkipServiceProbesWhileLive() async throws {
        let (server, device, service, client) = try makeTransferFixture()
        defer { server.close() }
        let payload = Data((0..<(192 * 1024)).map { UInt8($0 & 0xff) })
        let prefix = "/checklist-managed/projects/p/"
        service.install(on: server) { request, reply in
            guard request.path.hasPrefix(prefix) else { return false }
            let sendBytes = request.path.hasSuffix("bad-digest") ? Data(payload.dropLast()) + Data([payload.last! ^ 0xff]) : payload
            reply.start(200, headers: ["Content-Length": String(sendBytes.count), "Cache-Control": "no-store"])
            for offset in stride(from: 0, to: sendBytes.count, by: 3072) {
                reply.write(sendBytes[offset..<min(offset + 3072, sendBytes.count)])
            }
            reply.end()
            return true
        }
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let serviceCallsBefore = server.requests.filter { $0.path == "/v1/service" }.count
        let scope = try await client.currentScope()
        let folder = try makeScratch("chunked-downloads")
        defer { retireScratch(folder) }
        let preview = try await client.downloadPreview(transferGrant(server.directOrigin, prefix + "preview", payload: payload, scope: scope))
        XCTAssertEqual(preview, payload)
        let staged = try await receive(client, transferGrant(server.directOrigin, prefix + "file", payload: payload, scope: scope),
                                       at: folder.appending(path: "staged.bin"), file: true)
        XCTAssertEqual(staged, payload)
        do {
            _ = try await client.downloadPreview(transferGrant(server.directOrigin, prefix + "bad-digest", payload: payload, scope: scope))
            XCTFail("Expected integrity mismatch")
        } catch let error as ClientError { XCTAssertEqual(error, .integrity) }
        let serviceCallsAfter = server.requests.filter { $0.path == "/v1/service" }.count
        XCTAssertEqual(serviceCallsAfter, serviceCallsBefore, "Live transfers must not trigger redundant GET /v1/service probes")
        await client.close()
    }

    func testOwnerDeviceStoreMemoryCacheReadsOnceAndInvalidatesAcrossInstances() throws {
        let storage = CountingStorage()
        let first = OwnerDeviceStore(files: storage)
        let second = OwnerDeviceStore(files: storage)
        let origin = try ServerOrigin("https://cache-store.test")
        let installation = OwnerInstallation(origin: origin, serverID: "srv", incarnation: "inc", authorityEpoch: "1")
        try first.pin(installation)
        _ = try first.pinned(origin)
        let afterFirst = storage.readCount
        XCTAssertEqual(try first.pinned(origin), installation)
        XCTAssertEqual(try first.pinned(origin), installation)
        XCTAssertEqual(storage.readCount, afterFirst, "Repeated pinned() reads must hit memory cache")
        let next = OwnerInstallation(origin: origin, serverID: "srv", incarnation: "inc-2", authorityEpoch: "2")
        try second.pin(next, confirmingReplacement: true)
        XCTAssertEqual(try first.pinned(origin), next, "Cross-instance write must invalidate first store cache via epoch")
    }

    private func makeTransferFixture() throws -> (LoopbackHTTPS, SoftwareDevice, ScriptedService, ChecklistClient) {
        let server = try LoopbackHTTPS()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        return (server, device, service, server.client(storage: MemoryVault(), device: device))
    }

    private func transferGrant(_ origin: ServerOrigin, _ path: String, payload: Data, scope: InstallationScope) throws -> TransferGrant {
        TransferGrant(
            url: try XCTUnwrap(URL(string: "\(origin)\(path)?lease=chunk")), scope: scope, projectID: "p",
            payload: .init(bytes: Int64(payload.count), sha256: payload.sha256),
            expiresAt: Date().addingTimeInterval(60), headers: ["x-checklist-grant": UUID().uuidString.lowercased()]
        )
    }
}

private final class CountingStorage: PrivateStorage, @unchecked Sendable {
    private let inner = MemoryVault()
    private let counter = Record<Int>()
    private let writes = Record<Int>()
    var readCount: Int { counter.values.count }

    func cacheStamp(_ account: String) -> PrivateStorageStamp? {
        PrivateStorageStamp(device: 1, inode: UInt64(writes.values.count + 1), mtimeSeconds: 0, mtimeNanos: 0, size: 1)
    }

    func read(_ account: String) throws -> Data? {
        counter.add(1)
        return try inner.read(account)
    }

    func update(_ account: String, _ change: (Data?) throws -> Data?) throws {
        try inner.update(account, change)
        writes.add(1)
    }
}
