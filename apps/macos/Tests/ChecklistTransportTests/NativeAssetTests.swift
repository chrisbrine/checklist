@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

extension TransportTests {
    func testNativeAssetsRenewQueuedMediaLeaseAndVerifyStagedBytes() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let media = LeasedTake(origin: server.directOrigin)
        service.install(on: server, extra: media.respond)
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let assets = NativeAssets(client: client, project: "p", view: UUID().uuidString)
        let key = try media.key()
        let occupied = Record<Int>()
        let freed = Record<Int>()
        let blockers = (0..<2).map { _ in occupySlot(client, occupied: occupied, freed: freed) }
        defer { blockers.forEach { $0.cancel() } }
        try await waitFor { occupied.values.count == 2 }
        let load = Task { try await assets.load(key, size: Int64(media.bytes.count)) }
        defer { load.cancel() }
        try await waitForQueue(client, count: 1)
        XCTAssertEqual(media.leases.values.count, 1)
        try await Task.sleep(for: .milliseconds(1200))
        freed.add(1)
        for blocker in blockers { try await blocker.value }
        let asset = try await load.value
        XCTAssertEqual(asset.bytes, media.bytes)
        XCTAssertEqual(try Data(contentsOf: XCTUnwrap(asset.file?.url)), media.bytes)
        XCTAssertEqual(asset.response("bytes=1-3").body, media.bytes[1...3])
        XCTAssertEqual(media.leases.values.count, 2)
        XCTAssertEqual(server.requests.filter { $0.path == media.path }.count, 1)
        XCTAssertEqual(server.requests.filter { $0.path == "/v1/events" }.count, 1)
        await assertError(.integrity) { try await assets.load(key, size: Int64(media.bytes.count + 1)) }
        XCTAssertEqual(media.leases.values.count, 3)
        await client.close()
    }

    private func occupySlot(_ client: ChecklistClient, occupied: Record<Int>, freed: Record<Int>) -> Task<Void, Error> {
        Task {
            try await client.transferQueue.run {
                occupied.add(1)
                try await self.waitFor { !freed.values.isEmpty }
            }
        }
    }
}

private struct LeasedTake: Sendable {
    let origin: ServerOrigin
    let reference = UUID().uuidString.lowercased()
    let bytes = Data("Original from the private transfer route".utf8)
    let path = "/checklist-managed/projects/p/take"
    let leases = Record<String>()

    func key() throws -> AssetKey {
        let url = "checklist-app://localhost/v1/web/projects/p1_70/media/r/i/t/\(reference)?object_version=2&sha256=\(bytes.sha256)"
        return try AssetKey(XCTUnwrap(URL(string: url)), project: .init(id: "p", name: "Painted project"))
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let headers = ["Cache-Control": "no-store"]
        switch request.path {
        case "/v1/queries/media_item_get":
            XCTAssertNotNil(request.headers["authorization"])
            reply.json(["data": item], headers: headers)
        case "/v1/commands/media_original_read":
            XCTAssertEqual(request.fields["reference_id"] as? String, reference)
            reply.json(["data": lease()], headers: headers)
        case path:
            XCTAssertNil(request.headers["authorization"])
            XCTAssertEqual(request.headers["x-checklist-grant"], leases.values.last)
            reply.send(200, bytes: bytes, headers: headers)
        default: return false
        }
        return true
    }

    private var item: [String: Any] {
        let original: [String: Any] = [
            "object_id": reference, "reference_id": reference, "name": "take.bin", "object_version": 2,
            "size": bytes.count, "sha256": bytes.sha256, "availability": "available",
        ]
        let sheet = original.merging(["slot_id": "model_sheet"]) { $1 }
        return ["project_id": "p", "round_id": "r", "id": "i", "target": ["id": "t"],
                "published": true, "decision": ["disposition": "accepted"],
                "candidates": [["slots": [sheet]]], "originals": [original]]
    }

    private func lease() -> [String: Any] {
        let id = UUID().uuidString.lowercased()
        leases.add(id)
        let lifetime: TimeInterval = leases.values.count == 1 ? 1 : 60
        let format = ISO8601DateFormatter()
        format.formatOptions.insert(.withFractionalSeconds)
        let expiry = format.string(from: Date().addingTimeInterval(lifetime))
        let transfer: [String: Any] = ["url": "\(origin)\(path)?lease=test", "expires_at": expiry,
                                       "headers": ["x-checklist-grant": id]]
        let attachment: [String: Any] = ["id": reference, "size": bytes.count, "object_version": 2, "sha256": bytes.sha256]
        return ["reference_id": reference, "lease_id": id, "expires_at": expiry, "transfer": transfer, "attachment": attachment]
    }
}
