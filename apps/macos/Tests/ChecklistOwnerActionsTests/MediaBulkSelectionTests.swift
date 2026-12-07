import Foundation
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

final class MediaBulkSelectionTests: XCTestCase, @unchecked Sendable {
    func testBulkSelectionUsesExactCompoundFilterAndServerOrder() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == bulkReadPath else { return false }
            let decoded = bulkQuery(request)
            XCTAssertEqual(decoded.arguments["project_id"], "p")
            XCTAssertEqual(decoded.arguments["round_id"], "round")
            XCTAssertEqual(decoded.body?["list"], .object(["group_by": .array([.string("character")])]))
            XCTAssertEqual(decoded.body?["filter"], .object(["metadata": .object(["character": .string("Gina")])]))
            XCTAssertEqual(decoded.body?["item_ids"], .null)
            OwnerFixture.respond(reply, data: bulkSnapshot())
            return true
        }
        try await fixture.withSession { _ in
            let query = selection(fixture)
            let shown = try await query.read()
            let preview = try MediaBulkPreview(snapshot: XCTUnwrap(shown), query: query,
                                               choice: .init(disposition: .accepted, note: "", undecidedOnly: true))
            XCTAssertEqual(preview.rows.map(\.id), ["z", "a"])
            XCTAssertEqual(preview.items.map { $0["winner_id"].string }, ["z-take", "a-take"])
            XCTAssertEqual(preview.omitted, 2)
            XCTAssertEqual(try preview.arguments["manifest_id"], .string("manifest"))
        }
    }

    func testBulkSelectionRefusalAndUnavailableRoutesKeepDistinctOutcomes() async throws {
        for status in [404, 501, 403] {
            let fixture = try OwnerFixture { request, reply, _ in
                guard request.path == bulkReadPath else { return false }
                if status == 403 { reply.json(status, ["error": ["code": "SCOPE_DENIED"]]) }
                else { reply.send(status) }
                return true
            }
            try await fixture.withSession { _ in
                do {
                    let data = try await selection(fixture).read()
                    XCTAssertNil(data)
                    XCTAssertNotEqual(status, 403)
                } catch ClientError.refused(403, "SCOPE_DENIED") { XCTAssertEqual(status, 403) }
                XCTAssertEqual(fixture.requests(bulkReadPath).count, 1)
            }
        }
    }

    func testBulkExplicitIDsStayExactInsteadOfFallingBackOnNotFound() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == bulkReadPath else { return false }
            let decoded = bulkQuery(request)
            XCTAssertEqual(decoded.body?["item_ids"], .array([.string("foreign")]))
            XCTAssertEqual(decoded.body?["filter"], .null)
            reply.json(404, ["error": ["code": "NOT_FOUND"]])
            return true
        }
        try await fixture.withSession { _ in
            do {
                _ = try await selection(fixture, ids: ["foreign"]).read()
                XCTFail("Missing exact selection was not refused")
            } catch ClientError.refused(404, "NOT_FOUND") {}
            XCTAssertTrue(fixture.requests("/v1/queries/media_item_get").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/queries/media_round_header").isEmpty)
        }
    }

    func testChangedBulkSnapshotDoesNotPrepareSignedDecision() async throws {
        let presence = Record<Bool>()
        let fixture = try OwnerFixture(onPresence: { presence.add(true) }) { request, reply, _ in
            guard request.path == bulkReadPath else { return false }
            OwnerFixture.respond(reply, data: bulkSnapshot(revision: presence.values.isEmpty ? 9 : 10))
            return true
        }
        try await fixture.withSession { scope in
            let query = selection(fixture)
            let read = try await query.read()
            let shown = try XCTUnwrap(read)
            let plan = try MediaBulkPreview(snapshot: shown, query: query,
                                            choice: .init(disposition: .accepted, note: "", undecidedOnly: true))
            let action = try OwnerAction("media_bulk_prepare", project: "p", subject: "round", fields: plan.arguments) {
                try await query.revalidate(shown)
            }
            fixture.device.permit()
            do {
                _ = try await action.send(using: fixture.client, scope: scope)
                XCTFail("Prepared stale preview")
            } catch WatchIssue.changed {}
            XCTAssertFalse(presence.values.isEmpty)
            XCTAssertTrue(fixture.requests("/v1/commands/media_bulk_prepare").isEmpty)
        }
    }

    func testBulkPreviewPreservesDraftNotesAndExactMultiTakeChoice() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == bulkReadPath else { return false }
            var snapshot = bulkSnapshot()
            let rows = ["noted", "chosen", "stale"].map { id in
                bulkRow(id, disposition: "pending").merging(["candidate_ids": ["take-a", "take-b"]]) { _, candidates in candidates }
            }
            snapshot["entries"] = rows
            OwnerFixture.respond(reply, data: snapshot)
            return true
        }
        try await fixture.withSession { _ in
            let query = selection(fixture)
            let shown = try await query.read()
            let drafts = try ["noted": wire(["note": "Still editing"]),
                              "chosen": wire(["target_id": "chosen-target", "review_basis_signature": fixtureDigest,
                                              "winner_id": "take-b"]),
                              "stale": wire(["target_id": "stale-target", "review_basis_signature": "old",
                                             "winner_id": "take-b"])]
            let plan = try MediaBulkPreview(snapshot: XCTUnwrap(shown), query: query,
                                            choice: .init(disposition: .accepted, note: "", undecidedOnly: true),
                                            drafts: Dictionary(uniqueKeysWithValues: drafts.map { ($0.key.opaqueID, $0.value) }))
            XCTAssertEqual(plan.rows.map(\.id), ["chosen"])
            XCTAssertEqual(plan.items.first?["winner_id"].string, "take-b")
            XCTAssertEqual(plan.omissions, [.unpublished: 1, .unsentNote: 1, .needsTake: 1])
        }
    }

    func testBulkDraftEditDuringOwnerPresencePreventsPreparing() async throws {
        let presence = Record<Bool>()
        let fixture = try OwnerFixture(onPresence: { presence.add(true) }) { request, reply, _ in
            guard request.path == bulkReadPath else { return false }
            OwnerFixture.respond(reply, data: bulkSnapshot())
            return true
        }
        try await fixture.withSession { scope in
            let query = selection(fixture)
            let result = try await query.read()
            let shown = try XCTUnwrap(result)
            let plan = try MediaBulkPreview(snapshot: shown, query: query,
                                            choice: .init(disposition: .accepted, note: "", undecidedOnly: true))
            let action = try OwnerAction("media_bulk_prepare", project: "p", subject: "round", fields: plan.arguments) {
                try await query.revalidate(shown, drafts: { _, _ in
                    presence.values.isEmpty ? [:] : ["z".opaqueID: .object(["note": .string("Unsaved change")])]
                })
            }
            fixture.device.permit()
            do {
                _ = try await action.send(using: fixture.client, scope: scope)
                XCTFail("A new per-item draft must supersede the preview")
            } catch WatchIssue.changed {}
            XCTAssertFalse(presence.values.isEmpty)
            XCTAssertTrue(fixture.requests("/v1/commands/media_bulk_prepare").isEmpty)
        }
    }

    func testSuggestionAndNoteFilterSharesExactWireWithBulk() throws {
        var options = MediaListOptions()
        options.hasNote = true
        options.suggestions = .noChanges
        let local = ["note-item".opaqueID: WatchValue.object(["note": .string("draft")]),
                     "only-winner".opaqueID: .object(["winner_id": .string("take")])]
        let filter = options.filter(noteItems: MediaListOptions.notedItems(local))
        XCTAssertEqual(filter["note_item_ids"], .array([.string("note-item")]))
        XCTAssertEqual(filter["agent_suggestion_excludes"], .array([.string("changes_requested")]))
        let args = try MediaQueryWire.arguments(for: "media_bulk_selection", fields: ["filter": filter, "list": options.list])
        XCTAssertEqual(args.map(\.name), ["filter"])
        XCTAssertEqual(decodedBulkFilter(args.first?.value)?["filter"], filter)
        options.suggestions = MediaSuggestionFilter.none
        XCTAssertEqual(options.filter["has_agent_suggestion"], .boolean(false))
    }

    func testDirectionGroupDoesNotReuseCursorAfterScopedDraftNotesChange() async throws {
        let noteIDs = Record<String>()
        noteIDs.add("first-note")
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/queries/media_item_page" else { return false }
            let decoded = bulkQuery(request)
            XCTAssertNil(decoded.arguments["cursor"])
            XCTAssertEqual(decoded.body?["metadata"], .object(["character": .string("Gina")]))
            let noted = noteIDs.values.last ?? ""
            XCTAssertEqual(decoded.body?["note_item_ids"], .array([.string(noted)]))
            OwnerFixture.respond(reply, data: ["round_id": "round", "rows": [["id": noted]],
                                              "has_more": true, "next_cursor": "page-" + noted])
            return true
        }
        try await fixture.withSession { _ in
            let api = MediaClient(client: fixture.client, project: "p")
            let reader: MediaDecisionDraftRead = { _, scope in
                XCTAssertEqual(scope, .init("p", "round"))
                return [(noteIDs.values.last ?? "").opaqueID: .object(["note": .string("Editing")])]
            }
            var options = MediaListOptions()
            options.hasNote = true
            let meta: [String: WatchValue] = ["character": .string("Gina")]
            let before = try await options.scopedFilter(api: api, round: "round", drafts: reader, metadata: meta)
            let first = try await api.query("media_item_page", ["round_id": .string("round"), "filter": before])
            var pager = MediaGroupPager()
            try pager.install(MediaPage(first, round: "round"), append: false, filter: before)
            XCTAssertEqual(pager.cursor(for: before), "page-first-note")
            noteIDs.add("second-note")
            let after = try await options.scopedFilter(api: api, round: "round", drafts: reader, metadata: meta)
            let second = try await api.query("media_item_page", ["round_id": .string("round"), "filter": after])
            XCTAssertNil(pager.cursor(for: after))
            try pager.install(MediaPage(second, round: "round"), append: false, filter: after)
            XCTAssertEqual(pager.rows.map(\.id), ["second-note"])
        }
    }

    private func selection(_ fixture: OwnerFixture, ids: [String]? = nil) -> MediaBulkSelection {
        .init(api: MediaClient(client: fixture.client, project: "p"), round: "round",
              list: .object(["group_by": .array([.string("character")])]),
              explicit: ids, filter: .object(["metadata": .object(["character": .string("Gina")])]))
    }
}

private let bulkReadPath = "/v1/queries/media_bulk_selection"

private func bulkSnapshot(revision: Int = 9) -> [String: Any] {
    ["round_id": "round", "expected_revision": revision, "observed_context_token": "observed",
     "state": "open", "context_attention": false, "manifest_id": "manifest", "manifest_digest": fixtureDigest,
     "selected_count": 3, "unpublished": 1, "entries": [
        bulkRow("z", disposition: "pending"), bulkRow("a", disposition: "stale"), bulkRow("c", disposition: "needs_look"),
     ]]
}

private func bulkRow(_ item: String, disposition: String) -> [String: Any] {
    ["item_id": item, "title": item, "target_id": item + "-target", "expected_revision": 2,
     "review_basis_signature": fixtureDigest, "disposition": disposition, "candidate_ids": [item + "-take"]]
}

private func bulkQuery(_ request: LoopbackHTTPS.Request) -> (arguments: [String: String], body: WatchValue?) {
    let url = URLComponents(string: "https://example.test/?" + (request.query ?? ""))
    let arguments = Dictionary(uniqueKeysWithValues: (url?.queryItems ?? []).map { ($0.name, $0.value ?? "") })
    return (arguments, decodedBulkFilter(arguments["filter"]))
}

private func decodedBulkFilter(_ value: String?) -> WatchValue? {
    var b64 = value?.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/") ?? ""
    b64 += String(repeating: "=", count: (4 - b64.count % 4) % 4)
    return Data(base64Encoded: b64).flatMap { try? JSONDecoder().decode(WatchValue.self, from: $0) }
}
