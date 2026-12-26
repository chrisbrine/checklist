@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistTransport

extension TransportTests {
    func testNativeAndDesktopTransfersShareTwoLiveSlots() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let client = server.client(storage: MemoryVault(), device: device)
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
}
