@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistStyle
@testable import ChecklistTransport

@MainActor
final class MediaWorkspaceTests: XCTestCase {
    func testDirectionPagerAppendsNewRowsAndRejectsRepeatedCursor() throws {
        func page(_ ids: [String], next: String?) throws -> MediaPage {
            try MediaPage(wire(["round_id": "round", "rows": ids.map { ["id": $0] },
                                "next_cursor": next as Any? ?? NSNull(), "has_more": next != nil]), round: "round")
        }
        var pager = MediaGroupPager()
        try pager.append(page(["first"], next: "later"))
        XCTAssertThrowsError(try pager.append(page(["duplicate-page"], next: "later")))
        try pager.append(page(["first", "last"], next: nil))
        XCTAssertEqual(pager.rows.map(\.id), ["first", "last"])
        XCTAssertNil(pager.next)
    }

    func testSummaryPageAndExactItemUseSeparateRequestsAndScopes() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/queries/media_item_page":
                OwnerFixture.respond(reply, data: ["round_id": "round", "rows": [
                    ["id": "one", "title": "Summary", "target_id": "target", "revision": 3]
                ], "has_more": true, "next_cursor": "next", "counts": ["pending": 1]])
            case "/v1/queries/media_item_get":
                OwnerFixture.respond(reply, data: ["project_id": "p", "id": "one", "round_id": "round",
                    "target": ["id": "target", "title": "Exact selected material"]])
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let model = MediaItemsModel()
            await model.load(api: api, round: "round", options: .init(), more: false)
            XCTAssertEqual(model.rows.first?.title, "Summary")
            XCTAssertEqual(model.next, "next")
            XCTAssertTrue(fixture.requests("/v1/queries/media_item_get").isEmpty)
            let item = try await api.exact(.item(round: "round", id: "one"))
            XCTAssertEqual(item["target"]["title"].string, "Exact selected material")
            let request = try XCTUnwrap(fixture.requests("/v1/queries/media_item_get").only)
            XCTAssertTrue(request.query?.contains("project_id=p") == true)
            XCTAssertTrue(request.query?.contains("item_id=one") == true)
        }
    }

    func testMediaQueriesMatchCanonicalServerFilter() throws {
        let list = try wire(["group_by": ["direction"], "sort": []])
        let page = try MediaQueryWire.arguments(for: "media_item_page", fields: [
            "round_id": .string("round"), "list": list, "filter": try wire(["has_note": true])
        ])
        XCTAssertEqual(page.first?.name, "round_id")
        XCTAssertEqual(try decodeFilter(page), #"{"has_note":true,"list":{"group_by":["direction"],"sort":[]}}"#)
        let examples = try MediaQueryWire.arguments(for: "media_approved_examples", fields: [
            "expanded": .boolean(true), "examples": try wire(["page_size": 4, "enabled": true])
        ])
        XCTAssertEqual(try decodeFilter(examples), #"{"examples":{"enabled":true,"page_size":4}}"#)
        let rework = try MediaQueryWire.arguments(for: "media_rework_preview", fields: [
            "epic_id": .string("epic"), "items": .array([try wire(["item_id": "item"])])
        ])
        XCTAssertEqual(try decodeFilter(rework), #"{"items":[{"item_id":"item"}]}"#)
    }

    private func decodeFilter(_ arguments: [URLQueryItem]) throws -> String {
        let encoded = try XCTUnwrap(arguments.first { $0.name == "filter" }?.value)
        XCTAssertFalse(encoded.contains("="))
        let base64 = encoded.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let pad = String(repeating: "=", count: (4 - base64.count % 4) % 4)
        return try String(decoding: XCTUnwrap(Data(base64Encoded: base64 + pad)), as: UTF8.self)
    }

    func testPlaybackLimitsForComparisonsAndDirections() {
        let square = MediaPlaybackBudget.Dimensions(width: 1024, height: 1024, frames: 36_000)
        XCTAssertTrue(square.permitted(MediaPlaybackBudget.group))
        XCTAssertTrue(square.permitted(MediaPlaybackBudget.comparison))
        let tooWide = MediaPlaybackBudget.Dimensions(width: 1025, height: 1024, frames: 100)
        XCTAssertFalse(tooWide.permitted(MediaPlaybackBudget.group))
        XCTAssertTrue(tooWide.permitted(MediaPlaybackBudget.comparison))
        let tooManyFrames = MediaPlaybackBudget.Dimensions(width: 400, height: 400, frames: 36_001)
        XCTAssertFalse(tooManyFrames.permitted(MediaPlaybackBudget.comparison))
        XCTAssertNil(MediaPlaybackBudget.kind(URL(string: "https://fixture.invalid/file.mov") ?? URL(fileURLWithPath: "/")))
    }

    func testIntakeTransferFailureRetainsExactReservation() async throws {
        let file = try XCTUnwrap(Bundle.module.url(forResource: "mixed-draft-publication", withExtension: "json"))
        let data = try Data(contentsOf: file)
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/queries/media_round_header":
                OwnerFixture.respond(reply, data: ["id": "round", "project_id": "p", "state": "draft"])
            case "/v1/projects/p/uploads":
                OwnerFixture.accept(request, using: service, reply, data: [
                    "upload_id": "ca9314cc-6b2f-4df9-9790-169528507c17", "object_id": "db9b96d0-e566-42b3-bbc5-74505b5ae25b",
                    "object_version": 1, "size": data.count, "sha256": data.ownerDigest
                ])
            case "/v1/projects/p/uploads/ca9314cc-6b2f-4df9-9790-169528507c17/reissue":
                reply.send(404)
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            fixture.device.permit()
            let api = MediaClient(client: fixture.client, project: "p")
            let upload = MediaIntakeUpload(api: api, roundID: "round", file: file)
            for _ in 0..<2 {
                do {
                    _ = try await upload.readSource()
                    XCTFail("A reservation without a transfer grant must fail.")
                } catch ClientError.invalidResponse {} catch { throw error }
            }
            XCTAssertEqual(fixture.requests("/v1/projects/p/uploads").count, 1)
            XCTAssertEqual(fixture.requests("/v1/projects/p/uploads/ca9314cc-6b2f-4df9-9790-169528507c17/reissue").count, 1)
        }
    }

    func testPageRejectsDuplicateAndUnscopedRows() throws {
        let duplicates = try wire(["round_id": "round", "rows": [["id": "one"], ["id": "one"]],
                                   "has_more": false, "next_cursor": NSNull()])
        XCTAssertThrowsError(try MediaPage(duplicates, round: "round"))
        let wrongScope = try wire(["round_id": "elsewhere", "rows": [["id": "one"]],
                                   "has_more": false, "next_cursor": NSNull()])
        XCTAssertThrowsError(try MediaPage(wrongScope, round: "round"))
    }

    func testRetryCarriesOnlyUnresolvedUnchangedTargetsAndReservedIDs() throws {
        let unsent = "F255CA46-727A-419D-B76A-7FEC8A23349E"
        let command = "A64E35BB-6573-4268-BDB8-7179D547B82D"
        let operation = try wire([
            "id": "operation", "committed_item_ids": ["done"], "failed_item_ids": ["failed", "newer"],
            "uncommitted_item_ids": ["unsent"], "selection": [
                selection("done"), selection("failed"), selection("newer"), selection("unsent")
            ], "chunk_results": [
                ["id": UUID().uuidString, "state": "committed", "command_id": UUID().uuidString],
                ["id": unsent, "state": "uncommitted", "command_id": command],
                ["id": UUID().uuidString, "state": "failed", "command_id": UUID().uuidString]
            ]
        ])
        let plan = MediaBulkPlan(operation: operation)
        let candidates = try [
            selection("done"), selection("failed", revision: 2), selection("newer", revision: 2, disposition: "accepted"),
            selection("unsent", target: "replacement")
        ].map(wire)
        let reviewed = try plan.retrySelection(from: candidates)
        XCTAssertEqual(reviewed.map { $0["item_id"].string }, ["failed"])
        let chunk = try XCTUnwrap(plan.unsent(in: "p").only)
        XCTAssertEqual(chunk.commandID, command)
        XCTAssertEqual(chunk.chunkID, unsent)
    }

    func testHistoricalOriginalRequiresTheSameTargetBasisAndWinner() throws {
        let item = try wire(["published": true, "decision": ["id": "decision", "disposition": "accepted", "winner_id": "win"],
                             "target": ["id": "sample", "review_basis_signature": "example-basis"]])
        var historical = try wire(["decision_id": "decision", "winner_id": "win", "target_id": "sample",
                                   "review_basis_signature": "example-basis"]).fields
        XCTAssertNoThrow(try MediaExampleEvidence.verify(item, matches: .object(historical)))
        historical["winner_id"] = .string("different")
        XCTAssertThrowsError(try MediaExampleEvidence.verify(item, matches: .object(historical)))
    }

    func testAnimationStarterAndFilenameMappingsRespectExactFieldIDs() throws {
        let schema = MediaStarter.animationVideo.schema(title: "Test animation")
        XCTAssertEqual(schema["layout"]["review_in_draft"].bool, true)
        XCTAssertEqual(schema["layout"]["reference_slot_ids"].array.compactMap(\.string),
                       ["model_sheet", "concept_art", "reference"])
        let result = MediaIntakeInput.files.mapping(declared: ["direction", "character"], filenames: true)
        XCTAssertEqual(result["assignments"].array.compactMap { $0["field_id"].string }, ["character", "direction"])
        XCTAssertEqual(result["assignments"].array.last?["source"]["index"].integer, 2)
    }

    private func selection(
        _ id: String, revision: Int = 1, disposition: String = "pending", target: String = "target"
    ) -> [String: Any] {
        ["item_id": id, "expected_revision": revision, "target_id": target,
         "review_basis_signature": "example-basis", "disposition": disposition]
    }
}

private extension Collection {
    var only: Element? { count == 1 ? first : nil }
}
