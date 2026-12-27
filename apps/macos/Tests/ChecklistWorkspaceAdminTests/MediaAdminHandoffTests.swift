@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistPreferences
import ChecklistStyle
@testable import ChecklistTestFixtures
@testable import ChecklistTransport
import Foundation
import XCTest

@MainActor
final class MediaAdminHandoffTests: XCTestCase {
    func testRareMediaSheetsEnforceStateTypeHistoryLinkAndIntakeContracts() throws {
        XCTAssertEqual(MediaStarter.allCases.map(\.wireID), ["generic", "text", "animation", "video", "animation_video", "audio"])
        XCTAssertEqual(MediaStarter.animationVideo.schema(title: "Anim")["layout"]["review_in_draft"].bool, true)
        let historyAccess = MediaRoundAccess(historyOnly: true)
        XCTAssertTrue(historyAccess.allows(.group))
        for sheet in MediaRoundSheet.allCases where sheet != .group { XCTAssertFalse(historyAccess.allows(sheet)) }
        XCTAssertEqual(MediaRoundLanding(opening: true, state: .open, rows: [], more: false).state, .draft)
        let allowed: [String: Set<MediaRoundSheet>] = [
            "draft": [.item, .link, .linkItem, .intake, .publication, .cancel],
            "open": [.link, .linkItem, .bulk, .cancel, .close, .send, .rework, .successor, .context],
            "closed": [.archive, .successor, .delete], "canceled": [.archive, .delete], "archived": [.delete], "unknown": []
        ]
        for (state, sheets) in allowed {
            XCTAssertEqual(Set(MediaRoundSheet.allCases.filter { $0.permits(state) }), sheets, state)
        }
        let roundLink = try MediaLinkTarget.round(try wire(["id": "r-1", "revision": 4])).command(ticket: "t-9")
        XCTAssertEqual(roundLink.method, "media_round_link_task")
        XCTAssertEqual(roundLink.fields["expected_revision"], .integer(4))
        let itemLink = try MediaLinkTarget.item(try wire(["id": "i-1", "round_id": "r-1", "revision": 2])).command(ticket: nil)
        XCTAssertEqual(itemLink.method, "media_item_link_task")
        XCTAssertEqual(itemLink.fields, ["item_id": .string("i-1"), "round_id": .string("r-1"), "expected_revision": .integer(2), "task_id": .null])

        XCTAssertEqual(MediaIntakeInput.tsv.mapping(declared: ["character", "direction"], filenames: false)["input"].string, "tsv")
        let fileMap = MediaIntakeInput.files.mapping(declared: ["character", "direction"], filenames: true)
        XCTAssertEqual(fileMap["input"].string, "selected_files")
        XCTAssertEqual(fileMap["assignments"].array.last?["source"]["index"].integer, 2)
    }

    func testReadySetPublishRefusesChangedSetAndContextRequiresExactFence() async throws {
        let changed = Record<Bool>()
        let fixture = try OwnerFixture(onPresence: { changed.add(true) }) { request, reply, _ in
            guard request.path == "/v1/commands/media_publication_preview" else { return false }
            OwnerFixture.respond(reply, data: MediaAdminFixture.previewData(changed: !changed.values.isEmpty))
            return true
        }
        try await fixture.withSession { scope in
            let ready = try await MediaReadySet.read(fixture.client, project: "p", round: "round-1")
            XCTAssertEqual(ready.titles, ["Hero frame"])
            let action = try await ready.action(fixture.client, project: "p")
            fixture.device.permit()
            do { _ = try await action.send(using: fixture.client, scope: scope); XCTFail("Changed ready set must refuse") }
            catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            XCTAssertEqual(fixture.requests("/v1/commands/media_publication_preview").count, 3)
            XCTAssertTrue(fixture.requests("/v1/commands/media_round_publish").isEmpty)

            let review = try MediaAdminFixture.contextReview()
            let approve = try JSONDecoder().decode([String: WatchValue].self, from: review.approveContext(client: fixture.client).intent.arguments)
            XCTAssertEqual(approve["context_id"], .string("ctx-doc-1"))
            XCTAssertEqual(approve["expected_project_revision"], .integer(12))
            XCTAssertThrowsError(try review.reconcileContext(reason: "  ", client: fixture.client))
            let reconcile = try JSONDecoder().decode([String: WatchValue].self, from: review.reconcileContext(reason: "Adopt updated brief", client: fixture.client).intent.arguments)
            XCTAssertEqual(reconcile["observed_context_token"], .string("ctx-5"))
            XCTAssertEqual(reconcile["attention_ids"], .array([.string("att-1")]))
            XCTAssertEqual(reconcile["expected_revision"], .integer(5))
        }
    }

    func testBulkPreviewOmissionsFailedRetryAndClosureReadinessGates() async throws {
        let snapshot = try wire([
            "round_id": "round-1", "expected_revision": 6, "observed_context_token": "ctx-6",
            "manifest_id": "man-1", "manifest_digest": fixtureDigest, "state": "open", "context_attention": false, "unpublished": 1, "selected_count": 4,
            "entries": [MediaAdminFixture.bulkEntry("i-ok", candidates: ["c1"]), MediaAdminFixture.bulkEntry("i-note", candidates: ["c1"]),
                        MediaAdminFixture.bulkEntry("i-open", candidates: ["c1"]), MediaAdminFixture.bulkEntry("i-multi", candidates: ["c1", "c2"])]
        ])
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/queries/media_round_header" else { return false }
            OwnerFixture.respond(reply, data: MediaAdminFixture.closureHeader()); return true
        }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let selection = MediaBulkSelection(api: api, round: "round-1", list: .object([:]), explicit: nil, filter: .object([:]))
            let preview = try MediaBulkPreview(snapshot: snapshot, query: selection, choice: .init(disposition: .accepted, note: "", undecidedOnly: true),
                                               drafts: ["i-note".opaqueID: .object(["note": .string("Hold")])], open: ["i-open".opaqueID])
            XCTAssertEqual(preview.items.map { $0["item_id"].string }, ["i-ok"])
            XCTAssertEqual([preview.omissions[.unpublished], preview.omissions[.unsentNote],
                            preview.omissions[.openDecision], preview.omissions[.needsTake]], [1, 1, 1, 1])

            let (chunkID, cmdID) = (UUID().uuidString.lowercased(), UUID().uuidString.lowercased())
            let plan = MediaBulkPlan(operation: try wire([
                "id": "op-1", "failed_item_ids": ["i-fail", "i-changed"], "uncommitted_item_ids": [],
                "selection": [MediaAdminFixture.bulkEntry("i-fail", candidates: ["c1"]), MediaAdminFixture.bulkEntry("i-changed", candidates: ["c1"])],
                "chunk_results": [["id": chunkID, "state": "uncommitted", "command_id": cmdID]]
            ]))
            XCTAssertEqual(try plan.unsent(in: "p").map(\.commandID), [cmdID])
            let retryable = try plan.retrySelection(from: [
                try wire(MediaAdminFixture.bulkEntry("i-ok", candidates: ["c1"])),
                try wire(MediaAdminFixture.bulkEntry("i-fail", candidates: ["c1"])),
                try wire(["item_id": "i-changed", "expected_revision": 2, "target_id": "replaced",
                          "review_basis_signature": fixtureDigest, "disposition": "pending"])
            ])
            XCTAssertEqual(retryable.map { $0["item_id"].string }, ["i-fail"])

            let loadedClosure = try await MediaRoundClosure.read("round-1", using: api)
            let closure = try XCTUnwrap(loadedClosure)
            XCTAssertTrue(closure.isBlocked)
            XCTAssertEqual(closure.references?.first?.kind, .missingFollowUp)
            XCTAssertThrowsError(try closure.command(using: api)) { XCTAssertEqual($0 as? ClientError, .stale) }
        }
    }

    func testSuccessorManifestReworkEpicAndDeliveryVsAckSeparation() throws {
        let header = try wire(["id": "round-1", "revision": 8, "observed_context_token": "ctx-8", "manifest": ["id": "man-8", "digest": fixtureDigest]])
        let successor = try MediaRoundFence(header: header).manifest(idKey: "source_round_id")
        XCTAssertEqual(successor["source_round_id"], .string("round-1"))
        XCTAssertEqual(successor["manifest_id"], .string("man-8"))
        XCTAssertEqual(successor["manifest_digest"], .string(fixtureDigest))
        XCTAssertThrowsError(try MediaRoundFence(header: try wire(["id": "round-1", "revision": 8, "observed_context_token": "ctx-8"])).manifest(idKey: "source_round_id"))

        let reworkArgs = try MediaQueryWire.arguments(for: "media_rework_preview", fields: [
            "round_id": .string("round-1"), "epic_id": .string("epic-4"), "items": .array([.object(["item_id": .string("item-2")])])
        ])
        XCTAssertEqual(reworkArgs.first { $0.name == "epic_id" }?.value, "epic-4")
        XCTAssertNotNil(reworkArgs.first { $0.name == "filter" }?.value)

        let deliveries = try wire([
            "task_id": "t-1", "message_id": "msg-1",
            "deliveries": [
                ["project_id": "p", "id": "del-relayed", "message_id": "msg-1", "recipient_authorization_generation": "4",
                 "state": "relayed", "external_outcome": "delivery_uncertain", "acknowledged_at": NSNull()],
                ["project_id": "p", "id": "del-acked", "message_id": "msg-1", "recipient_authorization_generation": "4",
                 "state": "acknowledged", "external_outcome": "delivery_uncertain", "acknowledged_at": "2026-12-26T18:05:00Z"],
                ["project_id": "foreign", "id": "del-foreign", "message_id": "msg-1", "recipient_authorization_generation": "4",
                 "state": "failed", "route_receipt": ["result": "failed"], "acknowledged_at": NSNull()]
            ]
        ])
        let issues = AlertProjection.deliveryIssues(deliveries, target: .note(project: "p", ticket: "t-1", id: "msg-1"))
        let expected = try XCTUnwrap(DeliveryAlertAddress(project: "p".opaqueID, ticket: "t-1".opaqueID,
                                                          message: "msg-1".opaqueID, delivery: "del-relayed".opaqueID, generation: "4".opaqueID))
        XCTAssertEqual(issues.map(\.target), [.delivery(expected)])
    }
}

private enum MediaAdminFixture {
    static func previewData(changed: Bool) -> [String: Any] {
        let basis = changed ? String(repeating: "d", count: 64) : fixtureDigest
        return [
            "round": ["id": "round-1", "project_id": "p", "state": "draft", "revision": 3, "observed_context_token": "ctx-1"],
            "items": [
                ["item_id": "item-1", "expected_revision": 2, "target_id": "target-1", "review_basis_signature": basis, "title": "Hero frame", "publication_ready": true],
                ["item_id": "item-2", "expected_revision": 1, "target_id": "target-2", "review_basis_signature": fixtureDigest, "title": "Incomplete", "publication_ready": false]
            ],
            "has_more": false, "next_cursor": NSNull(), "selection": ["item_count": 1, "digest": basis, "window": "win-1"]
        ]
    }

    static func contextReview() throws -> MediaReview {
        let entry = try InboxEntry(wire(mediaEntry("item-1", state: "draft", target: "draft-1")))
        let round = try wire([
            "id": "round", "project_id": "p", "state": "draft", "revision": 5, "observed_context_token": "ctx-5",
            "manifest": NSNull(), "type_revision": ["schema": ["layout": ["review_in_draft": true]]],
            "project_context_approval_required": true,
            "project_context_approval": ["id": "ctx-doc-1", "project_id": "p", "project_revision": 12, "sha256": fixtureDigest],
            "context_attention": true, "attention": [["id": "att-1"]], "attention_sources": [["id": "att-1", "title": "Updated brief"]]
        ])
        let item = try wire([
            "id": "item-1", "project_id": "p", "round_id": "round", "revision": 4, "publication_ready": true, "originals": [],
            "target": ["id": "draft-1", "revision": 1, "review_basis_signature": fixtureDigest]
        ])
        return try MediaReview.of(entry, round: round, item: item, checkListedTarget: true)
    }

    static func bulkEntry(_ id: String, candidates: [String]) -> [String: Any] {
        ["item_id": id, "expected_revision": 1, "target_id": "t-" + id,
         "review_basis_signature": fixtureDigest, "disposition": "pending", "candidate_ids": candidates, "title": id]
    }

    static func closureHeader() -> [String: Any] {
        ["id": "round-1", "project_id": "p", "state": "open", "revision": 6, "observed_context_token": "ctx-6",
         "manifest": ["id": "man-1", "digest": fixtureDigest],
         "closure_readiness": ["pending": 0, "stale": 0, "missing_follow_up": 1],
         "closure_readiness_blockers": [["kind": "missing_follow_up", "item_id": "item-9", "target_id": "target-9",
                                         "decision_id": "dec-9", "review_basis_signature": fixtureDigest]]]
    }
}
