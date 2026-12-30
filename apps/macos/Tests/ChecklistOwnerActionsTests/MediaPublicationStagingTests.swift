@testable import ChecklistTestFixtures
@testable import ChecklistNeedsYou
import XCTest
@testable import ChecklistApp
@testable import ChecklistOwner

private struct MixedDraftSpec: Sendable {
    let project: String
    let round: String
    let revision: Int64
    let context: String
    let cursor: String
    let first: WatchValue
    let last: WatchValue
    let ready: MediaSelection
    let reviewHeader: [String: WatchValue]
    let item: WatchValue
}

private struct LargeReadySpec: Sendable {
    let model: MediaFixture
    let compact: [String: WatchValue]
    let rows: [[String: WatchValue]]
    let expected: [WatchValue]
    let parts: Record<[WatchValue]>
}

extension MediaActionTests {
    func testMixedDraftTerminalSelectionSignsOnlyReadyItem() async throws {
        // Nalgrove service-gates run 0758481b-d2b7-4464-8e46-3fdefd334a5d.
        // media_intake::mixed_draft_terminal_selection_publishes_only_ready_items.
        let spec = try makeMixedDraftSpec()
        let fixture = try OwnerFixture { request, reply, service in
            Self.routeMixedDraft(request, reply, service, spec: spec)
        }
        try await assertOnlyReadyItemPublishes(fixture: fixture, project: spec.project, round: spec.round, ready: spec.ready)
    }

    private func makeMixedDraftSpec() throws -> MixedDraftSpec {
        let (first, last, ready, cursor) = try mixedDraftPages()
        let header = first["round"]
        let project = try header.requiredText("project_id")
        let round = try header.requiredText("id")
        let revision = try header.requiredRevision()
        let context = try header.requiredText("observed_context_token")
        let reviewHeader = header.fields.merging([
            "attention": .array([]), "type_revision": try wire(["schema": ["layout": ["review_in_draft": true]]]),
        ]) { _, value in value }
        let inline = "Ready inline A"
        let item = try wire([
            "id": ready.id, "round_id": round, "project_id": project, "revision": ready.revision,
            "publication_ready": true, "originals": [],
            "target": ["id": ready.target, "revision": 1, "review_basis_signature": ready.basis, "candidate_ids": ["a-candidate"]],
            "candidates": [["id": "a-candidate", "slots": [["slot_id": "text", "text": inline]]]],
            "inline_evidence": [["kind": "inline", "candidate_id": "a-candidate", "slot_id": "text",
                                 "target_id": ready.target, "target_revision": 1, "size": inline.utf8.count,
                                 "sha256": Data(inline.utf8).ownerDigest]],
        ])
        return MixedDraftSpec(project: project, round: round, revision: revision, context: context, cursor: cursor,
                              first: first, last: last, ready: ready, reviewHeader: reviewHeader, item: item)
    }

    private static func routeMixedDraft(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService, spec: MixedDraftSpec
    ) -> Bool {
        switch request.path {
        case "/v1/queries/media_round_header": respondMedia(reply, spec.reviewHeader)
        case "/v1/queries/media_item_get": respondMedia(reply, spec.item.fields)
        case "/v1/commands/media_publication_preview":
            return routeMixedDraftPreview(request, reply, spec: spec)
        case "/v1/commands/media_round_publish":
            return routeMixedDraftPublish(request, reply, service, spec: spec)
        default: return false
        }
        return true
    }

    private static func routeMixedDraftPreview(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, spec: MixedDraftSpec
    ) -> Bool {
        guard request.fields["project_id"] as? String == spec.project,
              request.fields["round_id"] as? String == spec.round,
              request.fields["limit"] as? Int == 50,
              request.headers["checklist-command-admission"] == nil else { return false }
        switch request.fields["cursor"] as? String {
        case nil: respondMedia(reply, spec.first.fields)
        case spec.cursor: respondMedia(reply, spec.last.fields)
        default: return false
        }
        return true
    }

    private static func routeMixedDraftPublish(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService, spec: MixedDraftSpec
    ) -> Bool {
        guard service.verifiesCommand(request, projectIDInBody: true),
              request.fields["round_id"] as? String == spec.round,
              request.fields["expected_revision"] as? Int64 == spec.revision,
              request.fields["observed_context_token"] as? String == spec.context,
              request.fields["selection"] == nil,
              let items = request.fields["items"] as? [[String: Any]],
              let signed = try? items.map(wire), signed == [spec.ready.wire],
              let id = request.headers["checklist-command-id"] else { return false }
        reply.json(OwnerFixture.receipt(id, data: ["state": "open"]))
        return true
    }

    private func assertOnlyReadyItemPublishes(fixture: OwnerFixture, project: String, round: String,
                                              ready: MediaSelection) async throws {
        try await fixture.withSession { scope in
            let client = fixture.client
            let plan = try await MediaPublication.read(client, project: project, round: round)
            XCTAssertEqual(plan.items, [ready])
            var row = mediaEntry(ready.id, target: ready.target)
            row["project_id"] = project
            row["round_id"] = round
            let review = try await MediaReview.read(client, entry: InboxEntry(wire(row)))
            let inspected = try XCTUnwrap(review.inspection)
            let action = try plan.action(review: review, client: client, inspected: inspected)
            fixture.device.permit()
            let result = try await action.send(using: client, scope: scope)
            XCTAssertEqual(result, .committed(result.id, .object(["state": .string("open")])))
            XCTAssertEqual(fixture.requests("/v1/commands/media_round_publish").count, 1)
        }
    }

    private func mixedDraftPages() throws -> (WatchValue, WatchValue, MediaSelection, String) {
        let url = try XCTUnwrap(Bundle.module.url(forResource: "mixed-draft-publication", withExtension: "json"))
        let bytes = try Data(contentsOf: url)
        XCTAssertEqual(bytes.ownerDigest, "8acb2b41e232931a8d9a85d8f8bcfd23b7961a4471fb32f9a8ce4f6b343d1d79")
        let pages = try JSONDecoder().decode([WatchValue].self, from: bytes)
        XCTAssertEqual(pages.count, 2)
        let first = try XCTUnwrap(pages.first)
        let last = try XCTUnwrap(pages.last)
        let cursor = try XCTUnwrap(first["next_cursor"].string)
        XCTAssertEqual(first["items"].array.count, 1)
        XCTAssertEqual(last["items"].array.count, 1)
        let rows = first["items"].array + last["items"].array
        let readyRows = rows.filter { $0["publication_ready"].bool == true }
        XCTAssertEqual(readyRows.map { $0["title"].string }, ["A"])
        XCTAssertEqual(rows.filter { $0["publication_ready"].bool == false }.map { $0["title"].string }, ["An unrelated Draft"])
        let ready = try MediaSelection(XCTUnwrap(readyRows.first))
        XCTAssertEqual(last["selection"]["item_count"].integer, 1)
        return (first, last, ready, cursor)
    }

    func testLargeReadySetStagesOnlyTheConfirmedTuplesThroughPreview() async throws {
        let model = MediaFixture([])
        let compact: [String: WatchValue] = ["id": .string("round"), "project_id": .string("p"), "state": .string("draft"),
                                            "revision": .integer(10), "observed_context_token": .string(model.context)]
        let filler: [[String: WatchValue]] = (0..<2_048).map { index in
            ["item_id": .string(String(format: "item-%04d", index)), "expected_revision": .integer(1),
             "target_id": .string("target-\(index)"), "review_basis_signature": .string(fixtureDigest),
             "publication_ready": .boolean(index % 7 != 0)]
        }
        let rows = filler + [["item_id": .string("selected"), "expected_revision": .integer(5),
                             "target_id": .string(model.draftTarget), "review_basis_signature": .string(model.basis),
                             "publication_ready": .boolean(true)]]
        let expected = try rows.filter { $0["publication_ready"] == .boolean(true) }.map { try MediaSelection(.object($0)).wire }
        let parts = Record<[WatchValue]>()
        let spec = LargeReadySpec(model: model, compact: compact, rows: rows, expected: expected, parts: parts)
        let fixture = try OwnerFixture { Self.routeLargeReadySet($0, $1, $2, spec: spec) }
        try await fixture.withSession { scope in
            let plan = try await MediaPublication.read(fixture.client, project: "p", round: "round")
            XCTAssertEqual(plan.items.count, 1_756)
            let staged = try await plan.staged(using: fixture.client, project: "p")
            XCTAssertEqual(staged.stagedSelection, "staged-71")
            XCTAssertEqual(parts.values.flatMap { $0 }, expected)
            let entry = try InboxEntry(wire(mediaEntry()))
            let review = try await MediaReview.read(fixture.client, entry: entry)
            let confirmation = try MediaPublicationConfirmation(item: entry.id.id, plan: staged)
            let content = try JSONEncoder().encode(confirmation)
            XCTAssertLessThan(content.count, 1_024)
            let feature = MediaFeature.publication.scope(for: entry)
            fixture.device.permit()
            let action = try staged.action(review: review, client: fixture.client, inspected: review.inspection)
            let result = try await action.send(using: fixture.client, scope: scope, feature: .init(scope: feature, content: content))
            XCTAssertEqual(model.publicationIDs.values, [result.id])
            let recovered = try await fixture.client.featureCommand(for: feature)
            let saved = try JSONDecoder().decode(MediaPublicationConfirmation.self, from: XCTUnwrap(recovered?.content))
            XCTAssertEqual(saved, confirmation)
            XCTAssertEqual(try saved.retryPlan(from: plan), staged)
            let target = try await saved.published(from: result, client: fixture.client, entry: entry)
            XCTAssertEqual(target?.targetID, "published-target")
            let previews = fixture.requests("/v1/commands/media_publication_preview").filter { $0.fields["limit"] != nil }
            XCTAssertEqual(previews.count, 123, "41 pages for display and each of the two target checks")
        }
    }

    private static func routeLargeReadySet(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
        _ service: ScriptedService, spec: LargeReadySpec
    ) -> Bool {
        if request.path == "/v1/commands/media_round_publish" {
            return routeLargeReadyPublish(request, reply, service, spec: spec)
        }
        guard request.method == "POST", request.path == "/v1/commands/media_publication_preview",
              request.fields["project_id"] as? String == "p", request.fields["round_id"] as? String == "round"
        else { return spec.model.route(request, reply, service) }
        return routeLargeReadyPreview(request, reply, spec: spec)
    }

    private static func routeLargeReadyPublish(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
        _ service: ScriptedService, spec: LargeReadySpec
    ) -> Bool {
        guard service.verifiesCommand(request, projectIDInBody: true),
              request.fields["items"] == nil, request.fields["expected_revision"] as? Int == 10,
              request.fields["observed_context_token"] as? String == spec.model.context,
              (request.fields["selection"] as? [String: String])?["staged"] == "staged-71",
              spec.parts.values.flatMap({ $0 }) == spec.expected,
              let id = request.headers["checklist-command-id"] else { return false }
        spec.model.publicationIDs.add(id)
        var published = spec.model.round()
        published["manifest"] = ["id": "publication-manifest", "digest": fixtureDigest, "item_count": spec.expected.count]
        reply.json(OwnerFixture.receipt(id, data: published))
        return true
    }

    private static func routeLargeReadyPreview(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, spec: LargeReadySpec
    ) -> Bool {
        if let staged = request.fields["selection_items"] as? [[String: Any]] {
            let page = spec.parts.values.count
            let prior = request.fields["selection_cursor"] as? String
            guard prior == (page == 0 ? nil : "staged-\(page)"), !staged.isEmpty, staged.count <= 25,
                  let tuples = try? staged.map(wire) else { return false }
            spec.parts.add(tuples)
            respondMedia(reply, ["round": .object(spec.compact), "selection": .object(["staged": .string("staged-\(page + 1)")])])
        } else {
            let start = (request.fields["cursor"] as? String).flatMap(Int.init) ?? 0
            let end = min(start + 50, spec.rows.count)
            let more = end < spec.rows.count
            respondMedia(reply, ["round": .object(spec.compact), "items": .array(spec.rows[start..<end].map(WatchValue.object)),
                "has_more": .boolean(more), "next_cursor": more ? .string(String(end)) : .null,
                "selection": more ? .null : .object(["item_count": .integer(Int64(spec.expected.count)),
                    "digest": .string(fixtureDigest), "window": .string("window")])])
        }
        return true
    }

    private static func respondMedia(_ reply: LoopbackHTTPS.Reply, _ data: [String: WatchValue]) {
        guard let bytes = try? JSONEncoder().encode(["data": WatchValue.object(data)]) else { return reply.json(500, [:]) }
        reply.send(200, bytes: bytes, headers: ["Cache-Control": "no-store", "Content-Type": "application/json"])
    }
}
