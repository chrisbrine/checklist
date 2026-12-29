import ChecklistTestFixtures
import ChecklistOwner
import Foundation
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class ProjectIconReadTests: XCTestCase {
    func testFourLaunchIconsWaitForTransferCapacity() async throws {
        let fixture = try ProjectSettingsFixture()
        let held = Record<(LoopbackHTTPS.Reply, Data)>()
        let scenarios = try (0..<4).map { index in
            let bytes = try ProjectIconTests.image(width: 10 + index, height: 10, format: .png)
            return IconReadScenario(fixture: fixture, bytes: bytes, projectID: "launch-\(index)",
                                    heldTransfers: index < 2 ? held : nil)
        }
        fixture.configure { request, reply in scenarios.contains { $0.reply(request, reply) } }
        try await fixture.run { channel in
            let cache = ProjectIconCache()
            let initial = scenarios.prefix(2).map { scenario in
                Task { try await scenario.load(channel, cache: cache) }
            }
            try await waitForTransfers(held, count: 2)
            let queued = scenarios.suffix(2).map { scenario in
                Task { try await scenario.load(channel, cache: cache) }
            }
            // Leave both HTTPS responses open while the other sidebar readers start.
            try await Task.sleep(for: .milliseconds(500))
            XCTAssertTrue(scenarios.suffix(2).allSatisfy { $0.leases.values.isEmpty })
            for (reply, bytes) in held.values {
                reply.write(bytes)
                reply.end()
            }
            for (task, scenario) in zip(initial + queued, scenarios) {
                let data = try await task.value
                XCTAssertEqual(data, scenario.bytes)
                XCTAssertEqual(scenario.leases.values, [true])
                XCTAssertEqual(scenario.transfers.values, [true])
            }
        }
    }

    private func waitForTransfers(_ held: Record<(LoopbackHTTPS.Reply, Data)>, count: Int) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while held.values.count < count {
            guard ContinuousClock.now < deadline else { throw ClientError.offline }
            try await Task.sleep(for: .milliseconds(10))
        }
    }

    func testImageRequiresExactGrantAndRejectsObjectOrGenerationSubstitution() async throws {
        let fixture = try ProjectSettingsFixture()
        let bytes = try ProjectIconTests.image(width: 10, height: 10, format: .png)
        let scenario = IconReadScenario(fixture: fixture, bytes: bytes)
        fixture.configure(scenario.reply)
        try await fixture.run { channel in
            let reader = ProjectIconReader(client: channel.client, scope: channel.scope, project: ProjectSettingsFixture.project, generation: "3")
            let different = ProjectIconReader(client: channel.client, scope: channel.scope, project: ProjectSettingsFixture.project, generation: "4")
            let project = try scenario.project(withAsset: true)
            let key = try XCTUnwrap(IconReadKey(project: project, reader: reader))
            XCTAssertNil(IconReadKey(project: try scenario.project(withAsset: false), reader: reader))
            var foreign = project.fields
            foreign["id"] = .string("other-project")
            XCTAssertNil(IconReadKey(project: .object(foreign), reader: reader))
            async let settings = reader.load(key)
            async let sidebar = reader.load(key)
            let rendered = try await [settings, sidebar]
            XCTAssertEqual(rendered, [bytes, bytes])
            XCTAssertEqual(scenario.leases.values, [true])
            await assert(.stale) { try await different.load(key) }
            let cached = try await reader.load(key)
            XCTAssertEqual(cached, bytes)
            let fresh = ProjectIconReader(client: channel.client, scope: channel.scope, project: ProjectSettingsFixture.project, generation: "3")
            await assert(.integrity) { try await fresh.load(key) }
            XCTAssertEqual(scenario.leases.values, [true, true])
            XCTAssertEqual(scenario.transfers.values, [true])
        }
    }

    func testBackoffExhaustionRearmsOnEachNewScopeEvent() async throws {
        let fixture = try ProjectSettingsFixture()
        let bytes = try ProjectIconTests.image(width: 10, height: 10, format: .png)
        let scenario = IconReadScenario(fixture: fixture, bytes: bytes, substituteAfterFirst: false, unavailableLeases: 8)
        fixture.configure(scenario.reply)
        try await fixture.run { channel in
            let cache = ProjectIconCache(retryDelays: [.milliseconds(10), .milliseconds(20)])
            for revision in [1, 1, 2, 2] {
                await assert(.refused(status: 404, code: "NOT_FOUND")) {
                    try await scenario.load(channel, cache: cache, revision: revision)
                }
                XCTAssertEqual(scenario.leases.values, Array(repeating: true, count: 3 * revision))
            }
            XCTAssertTrue(scenario.transfers.values.isEmpty)
            let recovered = try await scenario.load(channel, cache: cache, revision: 3)
            XCTAssertEqual(recovered, bytes)
            XCTAssertEqual(scenario.leases.values, Array(repeating: true, count: 9))
            XCTAssertEqual(scenario.transfers.values, [true])
        }
    }

    func testExpiredLeaseGetsReplacedBeforeDownload() async throws {
        let fixture = try ProjectSettingsFixture()
        let bytes = try ProjectIconTests.image(width: 10, height: 10, format: .png)
        let scenario = IconReadScenario(fixture: fixture, bytes: bytes, substituteAfterFirst: false, expiredLeases: 1)
        fixture.configure(scenario.reply)
        try await fixture.run { channel in
            let cache = ProjectIconCache(retryDelays: [.milliseconds(10)])
            let recovered = try await scenario.load(channel, cache: cache)
            XCTAssertEqual(recovered, bytes)
            XCTAssertEqual(scenario.leases.values, [true, true])
            XCTAssertEqual(scenario.transfers.values, [true])
        }
    }

    func testInterruptedTransferGetsFreshLease() async throws {
        let fixture = try ProjectSettingsFixture()
        let bytes = try ProjectIconTests.image(width: 10, height: 10, format: .png)
        let scenario = IconReadScenario(fixture: fixture, bytes: bytes, substituteAfterFirst: false,
                                        failedTransferStatuses: [403, 503, 429])
        fixture.configure(scenario.reply)
        try await fixture.run { channel in
            let cache = ProjectIconCache(retryDelays: Array(repeating: .milliseconds(10), count: 3))
            let loaded = try await scenario.load(channel, cache: cache)
            XCTAssertEqual(loaded, bytes)
            XCTAssertEqual(scenario.leases.values, [true, true, true, true])
            XCTAssertEqual(scenario.transfers.values, [true, true, true, true])
        }
    }

    func testCancelledViewDoesNotCancelSharedDownloadAcrossScopeEvent() async throws {
        let fixture = try ProjectSettingsFixture()
        let bytes = try ProjectIconTests.image(width: 10, height: 10, format: .png)
        let held = Record<(LoopbackHTTPS.Reply, Data)>()
        let scenario = IconReadScenario(fixture: fixture, bytes: bytes, heldTransfers: held)
        fixture.configure(scenario.reply)
        try await fixture.run { channel in
            let cache = ProjectIconCache()
            let departed = Task { try await scenario.load(channel, cache: cache, revision: 1) }
            try await waitForTransfers(held, count: 1)
            departed.cancel()
            let visible = Task { try await scenario.load(channel, cache: cache, revision: 2) }
            let (reply, finalBytes) = try XCTUnwrap(held.values.first)
            reply.write(finalBytes)
            reply.end()
            let recovered = try await visible.value
            XCTAssertEqual(recovered, bytes)
            guard case .failure(let error) = await departed.result, error is CancellationError else {
                return XCTFail("A cancelled view must discard its shared result")
            }
            XCTAssertEqual(scenario.leases.values, [true])
            XCTAssertEqual(scenario.transfers.values, [true])
        }
    }

    func testDiskCacheReadsVerifiedDigestAndRepairsCorruption() async throws {
        let fixture = try ProjectSettingsFixture()
        let bytes = try ProjectIconTests.image(width: 10, height: 10, format: .png)
        let scenario = IconReadScenario(fixture: fixture, bytes: bytes, substituteAfterFirst: false)
        fixture.configure(scenario.reply)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        try await fixture.run { channel in
            let initial = try await scenario.load(channel, cache: ProjectIconCache(directory: directory))
            XCTAssertEqual(initial, bytes)
            let file = directory.appendingPathComponent(bytes.ownerDigest)
            XCTAssertEqual(try Data(contentsOf: file), bytes)
            let cached = try await scenario.load(channel, cache: ProjectIconCache(directory: directory))
            XCTAssertEqual(cached, bytes)
            XCTAssertEqual(scenario.leases.values, [true])
            XCTAssertEqual(scenario.transfers.values, [true])
            try Data(repeating: 0, count: bytes.count).write(to: file)
            let repaired = try await scenario.load(channel, cache: ProjectIconCache(directory: directory))
            XCTAssertEqual(repaired, bytes)
            XCTAssertEqual(try Data(contentsOf: file), bytes)
            XCTAssertEqual(scenario.leases.values, [true, true])
            XCTAssertEqual(scenario.transfers.values, [true, true])
        }
    }

    func testDigestMismatchDoesNotPopulateDiskCache() async throws {
        let fixture = try ProjectSettingsFixture()
        let bytes = try ProjectIconTests.image(width: 10, height: 10, format: .png)
        let scenario = IconReadScenario(fixture: fixture, bytes: bytes, substituteAfterFirst: false, corruptTransfer: true)
        fixture.configure(scenario.reply)
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        try await fixture.run { channel in
            let cache = ProjectIconCache(directory: directory, retryDelays: [.milliseconds(10)])
            await assert(.integrity) { try await scenario.load(channel, cache: cache) }
            XCTAssertFalse(FileManager.default.fileExists(atPath: directory.appendingPathComponent(bytes.ownerDigest).path))
            XCTAssertEqual(scenario.transfers.values, [true, true])
        }
    }

    private func assert(_ expected: ClientError, _ read: () async throws -> Data) async {
        do {
            _ = try await read()
            XCTFail("Expected an exact-grant failure")
        } catch {
            XCTAssertEqual(error as? ClientError, expected)
        }
    }
}

struct IconReadScenario {
    let fixture: ProjectSettingsFixture
    let bytes: Data
    var substituteAfterFirst = true
    var unavailableLeases = 0
    var expiredLeases = 0
    var failedTransferStatuses: [Int] = []
    var corruptTransfer = false
    var projectID = ProjectSettingsFixture.project
    var heldTransfers: Record<(LoopbackHTTPS.Reply, Data)>?
    let leases = Record<Bool>()
    let transfers = Record<Bool>()
    private let assetID = "01234567-89ab-4cde-8f01-234512345678"
    private var transferPath: String { "/checklist-managed/projects/\(projectID)/icon/v4" }

    func load(_ channel: ProjectSettingsClient, cache: ProjectIconCache, revision: Int = 0) async throws -> Data {
        let access = ProjectIconAccess(project: projectID, generation: "3", scopeRevision: revision)
        let reader = ProjectIconReader(client: channel.client, scope: channel.scope, access: access, cache: cache)
        let key = try XCTUnwrap(IconReadKey(project: try project(withAsset: true), reader: reader))
        return try await reader.load(key)
    }

    func project(withAsset: Bool) throws -> WatchValue {
        var record = ProjectSettingsFixture.row()
        record["id"] = projectID
        if withAsset {
            record["icon_asset"] = ["object_id": assetID, "object_version": 4, "sha256": bytes.ownerDigest, "availability": "available"]
        }
        return try ProjectSettingsFixture.wire(record)
    }

    func reply(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        switch request.path {
        case "/v1/projects/" + projectID + "/icon/lease":
            respondToLease(request, reply)
            return true
        case transferPath:
            respondToTransfer(request, reply)
            return true
        default: return false
        }
    }

    private func respondToTransfer(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        let count = transfers.add(request.method == "GET" && request.headers["authorization"] == nil &&
                                  request.headers["x-checklist-grant"] == ProjectSettingsFixture.fileID)
        if count <= failedTransferStatuses.count {
            reply.send(failedTransferStatuses[count - 1], headers: ProjectSettingsFixture.noStore)
        } else if let heldTransfers {
            reply.start(200, headers: ["Content-Length": String(bytes.count), "Cache-Control": "no-store"])
            reply.write(Data(bytes.dropLast()))
            _ = heldTransfers.add((reply, Data(bytes.suffix(1))))
        } else {
            let payload = corruptTransfer ? Data(repeating: 0, count: bytes.count) : bytes
            reply.send(200, bytes: payload, headers: ProjectSettingsFixture.noStore)
        }
    }

    private func respondToLease(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        let args = URLComponents(string: "https://localhost/?" + (request.query ?? ""))?.queryItems ?? []
        let fields = Dictionary(uniqueKeysWithValues: args.map { ($0.name, $0.value ?? "") })
        let exact = request.method == "GET" && request.headers["authorization"] != nil &&
            fields == ["object_id": assetID, "object_version": "4", "sha256": bytes.ownerDigest]
        let count = leases.add(exact)
        guard count > unavailableLeases else {
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ProjectSettingsFixture.noStore)
            return
        }
        let transfer: [String: Any] = [
            "url": fixture.server.directOrigin.description + transferPath + "?grant=icon",
            "expires_at": ISO8601DateFormatter().string(from: Date.now.addingTimeInterval(count <= expiredLeases ? -5 : 60)),
            "headers": ["x-checklist-grant": ProjectSettingsFixture.fileID]
        ]
        let record: [String: Any] = ["project_id": projectID, "object_id": assetID,
                                     "object_version": count == 1 || !substituteAfterFirst ? 4 : 5, "sha256": bytes.ownerDigest,
                                     "size": bytes.count, "transfer": transfer]
        reply.json(["data": record], headers: ProjectSettingsFixture.noStore)
    }
}
