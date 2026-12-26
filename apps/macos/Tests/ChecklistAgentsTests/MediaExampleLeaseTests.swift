import Foundation
import XCTest
@testable import ChecklistMedia
@testable import ChecklistSharedWeb
@testable import ChecklistOwner
@testable import ChecklistTransport

final class MediaExampleLeaseTests: XCTestCase, @unchecked Sendable {
    func testNativeAssetsRequireHistoricalWinnerAndConfirmedRelease() async throws {
        for released in [true, false] {
            let model = ExampleLeaseFixture(released: released)
            let fixture = try OwnerFixture(route: model.respond)
            try await fixture.withSession { _ in
                let assets = NativeAssets(client: fixture.client, project: "p", view: "example")
                let key = try model.exampleKey()
                do {
                    let loaded = try await assets.load(key, size: Int64(model.content.count))
                    XCTAssertTrue(released)
                    XCTAssertEqual(loaded.bytes, model.content)
                    XCTAssertEqual(loaded.file?.released, true)
                } catch WatchIssue.changed { XCTAssertFalse(released) }
                XCTAssertEqual(fixture.requests(ExampleLeaseFixture.releasePath).count, 1)
                XCTAssertTrue(fixture.requests("/v1/commands/media_original_read").isEmpty)
            }
        }
    }

    func testApprovedExampleDownloadsOnlyWinnerAndReleasesExactHold() async throws {
        let model = ExampleLeaseFixture()
        let fixture = try OwnerFixture(route: model.respond)
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let historical = try wire(model.historical())
            let item = try await api.exact(.item(round: "source", id: "item"))
            let evidence = try MediaExampleEvidence.inspect(item, example: historical, displayRound: "display")
            XCTAssertEqual(evidence.count, 1)
            XCTAssertEqual(evidence.first?.objectVersion, 7)
            XCTAssertEqual(evidence.first?.comparisonOnly, true)
            let file = try await XCTUnwrap(evidence.first).readOriginal(using: fixture.client)
            defer { file.discard() }
            XCTAssertEqual(try Data(contentsOf: file.url), model.content)
            XCTAssertTrue(file.released)
            XCTAssertEqual(fixture.requests(ExampleLeaseFixture.leasePath).count, 1)
            XCTAssertEqual(fixture.requests(ExampleLeaseFixture.releasePath).count, 1)
            XCTAssertEqual(fixture.requests(ExampleLeaseFixture.objectPath).count, 1)
            XCTAssertTrue(fixture.requests("/v1/commands/attachment_read").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/commands/media_original_read").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testStaleExampleNeverAdmitsWrongBytesAndReleasesAcquiredHold() async throws {
        let model = ExampleLeaseFixture(version: 8)
        let fixture = try OwnerFixture(route: model.respond)
        try await fixture.withSession { _ in
            let historical = try wire(model.historical())
            let item = try wire(model.item())
            XCTAssertThrowsError(try MediaExampleEvidence.inspect(item, example: historical, displayRound: "source"))
            let evidence = try MediaExampleEvidence.inspect(item, example: historical, displayRound: "display")
            do {
                _ = try await XCTUnwrap(evidence.first).readOriginal(using: fixture.client)
                XCTFail("Accepted a replacement version")
            } catch WatchIssue.changed {}
            XCTAssertTrue(fixture.requests(ExampleLeaseFixture.objectPath).isEmpty)
            XCTAssertEqual(fixture.requests(ExampleLeaseFixture.releasePath).count, 1)
        }
    }

    func testExampleLeaseRefusalDoesNotTryGeneralOriginalRoute() async throws {
        for status in [404, 501, 403] {
            let model = ExampleLeaseFixture(refusal: status)
            let fixture = try OwnerFixture(route: model.respond)
            try await fixture.withSession { _ in
                let evidence = try MediaExampleEvidence.inspect(wire(model.item()), example: wire(model.historical()),
                                                                displayRound: "display")
                do {
                    _ = try await XCTUnwrap(evidence.first).readOriginal(using: fixture.client)
                    XCTFail("Inspected an unavailable original")
                } catch ClientError.refused(let observed, _) { XCTAssertEqual(observed, status) }
                XCTAssertTrue(fixture.requests(ExampleLeaseFixture.releasePath).isEmpty)
                XCTAssertTrue(fixture.requests(ExampleLeaseFixture.objectPath).isEmpty)
                XCTAssertTrue(fixture.requests("/v1/commands/attachment_read").isEmpty)
                XCTAssertTrue(fixture.requests("/v1/commands/media_original_read").isEmpty)
            }
        }
    }
}

private struct ExampleLeaseFixture: Sendable {
    static let leasePath = "/v1/commands/media_example_read_lease"
    static let releasePath = "/v1/commands/media_example_read_release"
    static let objectPath = "/checklist-managed/projects/p/historical"
    let content = Data("exact winner".utf8)
    let reference = "c5a31dbc-08d0-4f94-ad16-cb4601900374"
    let hold = "17d8771a-a2ee-4ead-af81-1a30f06474f6"
    let grant = "c98a947c-655d-43bf-81fb-76d686e5a5f2"
    var version = 7
    var refusal: Int?
    var released = true

    func exampleKey() throws -> AssetKey {
        let path = "checklist-app://localhost/v1/web/projects/p1_70/media/source/item/target/" + reference
        let url = try XCTUnwrap(URL(string: path + "?object_version=7&sha256=" + content.ownerDigest))
        var key = try AssetKey(url, project: .init(id: "p", name: "Display"))
        key.example = .init(project: "p", round: "display", target: "target", decision: "decision")
        return key
    }

    private var slot: [String: Any] {
        ["slot_id": "video", "object_id": reference, "object_version": 7,
         "sha256": content.ownerDigest, "size": content.count]
    }

    func historical() -> [String: Any] {
        ["round_id": "source", "item_id": "item", "target_id": "target", "decision_id": "decision",
         "winner_id": "winner", "review_basis_signature": fixtureDigest, "slots": [slot],
         "display_only": true, "grants_current_approval": false,
         "original_references": [["slot_id": "video", "reference_id": reference,
                                  "size": content.count, "sha256": content.ownerDigest]]]
    }

    func item() -> [String: Any] {
        ["project_id": "p", "round_id": "source", "id": "item", "published": true,
         "target": ["id": "target", "revision": 3, "review_basis_signature": fixtureDigest],
         "decision": ["id": "decision", "winner_id": "winner", "disposition": "accepted"],
         "candidates": [["id": "winner", "slots": [slot]], ["id": "loser", "slots": [["slot_id": "other", "text": "skip"]]]],
         "originals": [["reference_id": reference, "object_id": reference, "name": "example.mov",
                        "sha256": content.ownerDigest, "size": content.count, "availability": "available", "object_version": 7]]]
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/queries/media_item_get":
            OwnerFixture.respond(reply, data: item())
        case Self.leasePath:
            respondLease(request, reply, service)
        case Self.objectPath:
            XCTAssertNil(request.headers["authorization"])
            XCTAssertEqual(request.headers["x-checklist-grant"], grant)
            reply.send(200, bytes: content, headers: ["Cache-Control": "no-store"])
        case Self.releasePath:
            XCTAssertEqual(request.fields["project_id"] as? String, "p")
            XCTAssertEqual(request.fields["lease_id"] as? String, hold)
            OwnerFixture.respond(reply, data: ["lease_id": hold, "state": "released", "closed": released])
        default: return false
        }
        return true
    }

    private func respondLease(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        let expected = ["project_id": "p", "round_id": "display", "target_id": "target",
                        "decision_id": "decision", "reference_id": reference]
        XCTAssertEqual(request.fields as? [String: String], expected)
        XCTAssertTrue(request.headers["authorization"]?.hasPrefix("Bearer ") == true)
        if let refusal { reply.send(refusal); return }
        let expiry = ISO8601DateFormatter().string(from: Date().addingTimeInterval(120))
        OwnerFixture.respond(reply, data: [
            "lease_id": hold, "reference_id": reference, "expires_at": expiry,
            "attachment": ["id": reference, "name": "example.mov", "object_version": version,
                           "size": content.count, "sha256": content.ownerDigest],
            "transfer": ["url": service.origin.description + Self.objectPath + "?fixture=1", "expires_at": expiry,
                         "headers": ["x-checklist-grant": grant]],
        ])
    }
}
