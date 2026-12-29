import ChecklistOwner
import Foundation
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class ProjectIconEvictionTests: XCTestCase {
    func testFailedAttemptsEvictOnTTLCapAndClientClose() async throws {
        let fixture = try ProjectSettingsFixture()
        let bytes = try ProjectIconTests.image(width: 10, height: 10, format: .png)
        let scenarios = (0..<3).map { index in
            IconReadScenario(fixture: fixture, bytes: bytes, substituteAfterFirst: false,
                             unavailableLeases: 10, projectID: "fail-\(index)")
        }
        fixture.configure { request, reply in scenarios.contains { $0.reply(request, reply) } }
        try await fixture.run { channel in
            let cache = ProjectIconCache(retryDelays: [], maxFailedAttempts: 2, failedTTL: .milliseconds(80))
            for scenario in scenarios {
                do { _ = try await scenario.load(channel, cache: cache); XCTFail("Expected 404") }
                catch { XCTAssertEqual(error as? ClientError, .refused(status: 404, code: "NOT_FOUND")) }
            }
            let capped = await cache.attemptCount
            XCTAssertLessThanOrEqual(capped, 2, "Failed attempts must be bounded by maxFailedAttempts")
            try await Task.sleep(for: .milliseconds(100))
            do { _ = try await scenarios[0].load(channel, cache: cache); XCTFail("Expected 404") }
            catch { XCTAssertEqual(error as? ClientError, .refused(status: 404, code: "NOT_FOUND")) }
            let afterTTL = await cache.attemptCount
            XCTAssertEqual(afterTTL, 1, "Expired failed attempts must be evicted after TTL")
            await cache.evictClient(ObjectIdentifier(channel.client))
            let afterClose = await cache.attemptCount
            XCTAssertEqual(afterClose, 0, "Client close must evict failed attempts for that client")
        }
    }

    func testDiskCacheEnforcesMaxFilesAndMaxBytesByLRU() async throws {
        let fixture = try ProjectSettingsFixture()
        let images = try (0..<4).map { idx in try ProjectIconTests.image(width: 12 + idx, height: 12 + idx, format: .png) }
        let scenarios = images.enumerated().map { idx, bytes in
            IconReadScenario(fixture: fixture, bytes: bytes, substituteAfterFirst: false, projectID: "lru-\(idx)")
        }
        fixture.configure { request, reply in scenarios.contains { $0.reply(request, reply) } }
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        try await fixture.run { channel in
            let cache = ProjectIconCache(directory: directory, retryDelays: [], diskLimits: (bytes: 1024 * 1024, files: 2))
            for scenario in scenarios {
                _ = try await scenario.load(channel, cache: cache)
                try await Task.sleep(for: .milliseconds(15))
            }
            let stored = try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)
            XCTAssertLessThanOrEqual(stored.count, 2, "Disk cache must trim files down to maxDiskFiles")
            XCTAssertTrue(stored.contains { $0.lastPathComponent == images[3].ownerDigest })
        }
    }
}
