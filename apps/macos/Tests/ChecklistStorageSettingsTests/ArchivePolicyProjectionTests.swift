import ChecklistTestFixtures
import Foundation
import XCTest
import ChecklistOwner
@testable import ChecklistPreferences
@testable import ChecklistTransport

@MainActor
final class ArchivePolicyProjectionTests: XCTestCase {
    func testAuthorizedArchivePolicyUsesScopedETagAndSignedRevisions() async throws {
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case Self.settingsPath:
                Self.settings(request, reply, tag: Self.tag)
            case Self.commandPath:
                XCTAssertEqual(request.fields["expected_revision"] as? Int, 14)
                XCTAssertEqual(request.fields["settings_revision"] as? Int, 4)
                XCTAssertEqual((request.fields["archive_storage"] as? [String: Any])?["preset"] as? String, "keep_originals")
                OwnerFixture.accept(request, using: service, reply, data: ["id": "p", "revision": 15])
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let client = StorageClient(fixture.client)
            let observed = try await client.projectSettings("p")
            let snapshot = try XCTUnwrap(observed)
            XCTAssertEqual(snapshot.etag, Self.tag)
            XCTAssertEqual(ArchiveStoragePolicy.observed(snapshot.value["archive_storage"])?.threshold, "23")
            let intent = try Self.change(snapshot)
            fixture.device.permit()
            let receipt = try await client.confirm(intent)
            XCTAssertTrue(StorageResult(receipt).succeeded)
            XCTAssertEqual(fixture.requests(Self.commandPath).count, 1)
            XCTAssertEqual(fixture.requests(Self.settingsPath).count, 3)
            XCTAssertTrue(fixture.requests(Self.settingsPath).dropFirst().allSatisfy {
                $0.headers["if-none-match"] == Self.tag
            })
        }
    }

    func testUnavailableArchivePolicyIsEmptyAndRefusalIsPreserved() async throws {
        for status in [404, 501, 403] {
            let fixture = try OwnerFixture { request, reply, _ in
                guard request.path == Self.settingsPath else { return false }
                reply.json(status, [:])
                return true
            }
            try await fixture.withSession { _ in
                let client = StorageClient(fixture.client)
                do {
                    let result = try await client.projectSettings("p")
                    XCTAssertNotEqual(status, 403)
                    XCTAssertNil(result)
                } catch ClientError.refused(403, _) { XCTAssertEqual(status, 403) }
                XCTAssertEqual(fixture.requests(Self.settingsPath).count, 1)
                XCTAssertTrue(fixture.requests(Self.commandPath).isEmpty)
            }
        }
    }

    func testChangedArchiveETagAfterOwnerPresencePreventsSigning() async throws {
        let presence = Record<Bool>()
        let fixture = try OwnerFixture(onPresence: { presence.add(true) }) { request, reply, _ in
            guard request.path == Self.settingsPath else { return false }
            Self.settings(request, reply, tag: presence.values.isEmpty ? Self.tag : "\"14-\(String(repeating: "b", count: 64))\"")
            return true
        }
        try await fixture.withSession { _ in
            let client = StorageClient(fixture.client)
            let observed = try await client.projectSettings("p")
            let intent = try Self.change(XCTUnwrap(observed))
            let before = fixture.device.signAttempts
            fixture.device.permit()
            do {
                _ = try await client.confirm(intent)
                XCTFail("A changed archive policy observation must stop the command.")
            } catch ClientError.stale {}
            XCTAssertEqual(fixture.device.signAttempts, before)
            XCTAssertTrue(fixture.requests(Self.commandPath).isEmpty)
        }
    }

    nonisolated private static let settingsPath = "/v1/projects/p/settings"
    nonisolated private static let commandPath = "/v1/commands/archive_storage_settings"
    nonisolated private static let tag = "\"14-\(fixtureDigest)\""

    private static func change(_ snapshot: ProjectStorageSnapshot) throws -> StorageIntent {
        let edit = try wire(["preset": "keep_originals", "large_original_bytes": 30, "retained_budget_bytes": 75])
        return try storagePolicyIntent("archive_storage_settings", project: "p", field: "archive_storage", value: edit, observed: snapshot)
    }

    nonisolated private static func settings(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, tag: String) {
        if request.headers["if-none-match"] == tag {
            reply.send(304, headers: ["ETag": tag])
        } else {
            reply.json(["data": ["id": "p", "revision": 14, "settings_revision": 4, "archive_storage": [
                "preset": "clean_large_managed_on_archive", "large_original_bytes": 23, "retained_budget_bytes": 51
            ]]], headers: ["ETag": tag])
        }
    }
}
