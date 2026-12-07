import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistOwner
@testable import ChecklistTransport

extension MediaActionTests {
    func testMissingPublicationReceiptResubmitsOnlyTheOriginalAdmission() async throws {
        struct PreviousConfirmation: Encodable { let item: String; let plan: MediaPublication }
        let model = MediaFixture([.dropBeforeCommit])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { scope in
            let client = fixture.client
            let review = try await MediaReview.read(client, entry: InboxEntry(wire(mediaEntry())))
            let plan = try await MediaPublication.read(client, project: "p", round: "round")
            let action = try plan.action(review: review, client: client, inspected: review.inspection)
            let target = MediaFeature.publication.scope(for: review.entry)
            let confirmation = PreviousConfirmation(item: review.entry.id.id, plan: plan)
            let feature = CommandFeature(scope: target, content: try JSONEncoder().encode(confirmation))
            fixture.device.permit()
            let initial = try await action.send(using: client, scope: scope, feature: feature)
            guard case .pending(let id) = initial else { return XCTFail("Expected uncertain publication") }
            var changed = try JSONDecoder().decode(WatchValue.self, from: action.intent.arguments).fields
            changed["expected_revision"] = .integer(plan.revision + 1)
            let different = try OwnerAction("media_round_publish", project: "p", subject: plan.round, fields: changed) {}
            do {
                _ = try await different.retry(id, using: client, scope: scope)
                XCTFail("Different confirmation replayed the prior admission")
            } catch { XCTAssertEqual(error as? ClientError, .stale) }
            do {
                _ = try await different.send(using: client, scope: scope, feature: feature)
                XCTFail("A changed preview acquired the prior command ID")
            } catch { XCTAssertEqual(error as? ClientError, .stale) }
            XCTAssertEqual(model.publicationAttempts.values, [id])
            let saved = try await client.featureCommand(for: target)
            let restored = try JSONDecoder().decode(MediaPublicationConfirmation.self, from: XCTUnwrap(saved?.content))
            let current = try await MediaPublication.read(client, project: "p", round: "round")
            let unchanged = try restored.retryPlan(from: current)
            let retryAction = try unchanged.action(review: review, client: client, inspected: review.inspection)
            fixture.device.permit()
            let retry = try await retryAction.retry(id, using: client, scope: scope, feature: target)
            guard case .committed(let original, _) = retry else { return XCTFail("Expected publication receipt") }
            XCTAssertEqual(original, id)
            XCTAssertEqual(model.publicationAttempts.values, [id, id])
            XCTAssertEqual(model.publicationIDs.values, [id])
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            let sends = fixture.requests("/v1/commands/media_round_publish")
            XCTAssertEqual(sends.count, 2)
            XCTAssertEqual(sends.first?.headers["checklist-command-admission"],
                           sends.last?.headers["checklist-command-admission"])
            XCTAssertNotEqual(sends.first?.headers["checklist-challenge-id"], sends.last?.headers["checklist-challenge-id"])
        }
    }

    func testDroppedPublicationUsesOriginalReceiptAndSeparateDecision() async throws {
        let model = MediaFixture([.dropPublication, .dropDecision])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { scope in
            let client = fixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            let review = try await MediaReview.read(client, entry: entry)
            let plan = try await MediaPublication.read(client, project: "p", round: "round")
            XCTAssertEqual(plan.items.map(\.id), ["other", "selected"])
            XCTAssertEqual(review.round["agent_rule_changes"].string, "owner_only")
            XCTAssertThrowsError(try plan.action(review: review, client: client, inspected: nil))
            fixture.device.permit()
            let targetScope = MediaFeature.publication.scope(for: entry)
            let confirmation = try MediaPublicationConfirmation(item: entry.id.id, plan: plan)
            let action = try plan.action(review: review, client: client, inspected: review.inspection)
            _ = try await action.send(using: client, scope: scope,
                                      feature: .init(scope: targetScope, content: JSONEncoder().encode(confirmation)))
            // A new client opens the same private vault. The feature has never saved or observed the ID.
            await client.close()
            let replacement = try await fixture.reopen()
            let pending = try await replacement.pendingCommandIDs()
            let publicationID = try XCTUnwrap(pending.first)
            let alreadyChecked = try await replacement.recoverCommand(publicationID)
            XCTAssertEqual(alreadyChecked?.id, publicationID)
            let remaining = try await replacement.pendingCommandIDs()
            XCTAssertTrue(remaining.isEmpty)
            let record = try await replacement.featureCommand(for: targetScope)
            let link = try XCTUnwrap(record)
            XCTAssertEqual(link.id, publicationID)
            let saved = try JSONDecoder().decode(MediaPublicationConfirmation.self, from: XCTUnwrap(link.content))
            XCTAssertEqual(saved, confirmation)
            let recovered = try await OwnerResult.recoverFeature(link.id, target: targetScope, using: replacement)
            let target = try await saved.published(from: recovered, client: replacement, entry: entry)
            let published = try XCTUnwrap(target)
            XCTAssertEqual(published.targetID, "published-target")
            XCTAssertEqual(published.target["published_from_target_id"].string, "draft-selected")
            XCTAssertThrowsError(try published.decision("accepted", note: "", winner: nil,
                                                        inspected: review.inspection, client: replacement))
            let stream = try await fixture.startStream(replacement)
            defer { stream.cancel() }
            fixture.device.permit()
            let confirmedDecision = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
            _ = try await confirmedDecision.send(review: published, inspected: published.inspection, using: replacement)
            stream.cancel()
            _ = await stream.result
            await replacement.close()
            try await assertRecoveredDecision(fixture: fixture, model: model, entry: entry, confirmed: confirmedDecision,
                                              publicationID: publicationID, recoveredPublicationID: recovered.id)
        }
    }

    private func assertRecoveredDecision(fixture: OwnerFixture, model: MediaFixture, entry: InboxEntry,
                                         confirmed: MediaDecisionConfirmation, publicationID: String,
                                         recoveredPublicationID: String) async throws {
        let decisionScope = MediaFeature.decision.scope(for: entry)
        let targetScope = MediaFeature.publication.scope(for: entry)
        let resumed = try await fixture.reopen()
        let decisionID = try XCTUnwrap(model.decisionIDs.values.first)
        let startup = try await resumed.recoverCommand(decisionID)
        XCTAssertEqual(startup?.id, decisionID)
        let inbox = await OwnerInboxModel()
        await inbox.setOpen(true)
        try await inbox.read(using: resumed)
        let openRows = await inbox.entries
        let openCount = await inbox.count
        XCTAssertTrue(openRows.isEmpty)
        XCTAssertEqual(openCount, 0)
        await inbox.select(.answered)
        try await inbox.read(using: resumed)
        let history = await inbox.mediaHistory
        let recoveryRow = try XCTUnwrap(history.first)
        XCTAssertEqual(history.count, 1)
        XCTAssertEqual(recoveryRow.id, entry.id)
        let recovery = try await MediaDecisionConfirmation.recover(for: recoveryRow, using: resumed)
        let (decision, savedDecision) = try XCTUnwrap(recovery)
        XCTAssertEqual(savedDecision, confirmed)
        guard case .committed(let receiptID, let data) = decision else { return XCTFail("Expected the original decision receipt") }
        XCTAssertEqual(receiptID, decisionID)
        XCTAssertEqual(data["target_id"].string, "published-target")
        let unconsumed = try await resumed.featureCommand(for: decisionScope)
        XCTAssertEqual(unconsumed?.id, decision.id)
        try await MediaDecisionConfirmation.consume(decision, for: recoveryRow, using: resumed)
        try await inbox.read(using: resumed)
        let consumed = await inbox.mediaHistory
        XCTAssertTrue(consumed.isEmpty)
        let decisionLink = try await resumed.featureCommand(for: decisionScope)
        XCTAssertNil(decisionLink)
        let retired = try await resumed.featureCommand(for: targetScope)
        XCTAssertNil(retired)
        await resumed.close()
        XCTAssertNotEqual(decision.id, recoveredPublicationID)
        XCTAssertEqual(model.publicationIDs.values, [publicationID])
        XCTAssertEqual(fixture.requests("/v1/commands/media_round_publish").count, 1)
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 2)
        let challenges = fixture.requests("/v1/auth/owner/challenges")
        XCTAssertEqual(challenges.compactMap { $0.fields["method"] as? String }, ["media_round_publish", "media_decide"])
        let fields = try XCTUnwrap(fixture.requests("/v1/commands/media_decide").first?.fields)
        XCTAssertEqual(fields["manifest_id"] as? String, "publication-manifest")
        XCTAssertEqual(fields["manifest_digest"] as? String, fixtureDigest)
        XCTAssertEqual(fields["expected_revision"] as? Int, 11)
        XCTAssertEqual(fields["observed_context_token"] as? String, "context-old-base")
        XCTAssertEqual(fields["winner_id"] as? String, "candidate-1")
        XCTAssertEqual((fields["items"] as? [[String: Any]])?.first?["target_id"] as? String, "published-target")
        XCTAssertNil(fields["origin"])
    }

    func testStartupReceiptWaitsForMediaDecisionAcknowledgement() async throws {
        let model = MediaFixture([.dropDecision])
        model.publicationIDs.add("already-published")
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { _ in
            let entry = try InboxEntry(wire(mediaEntry(state: "open", target: "published-target")))
            let review = try await MediaReview.read(fixture.client, entry: entry)
            let confirmation = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
            fixture.device.permit()
            let sent = try await confirmation.send(review: review, inspected: review.inspection, using: fixture.client)
            guard case .pending(let id) = sent else { return XCTFail("Expected the committed reply to be lost") }
            await fixture.client.close()

            let relaunched = try await fixture.reopen()
            let connection = await ConnectionModel(windowSmoke: true, client: relaunched)
            let receiptPath = "/v1/commands/" + id
            await connection.reconcilePending(relaunched)
            XCTAssertEqual(fixture.requests(receiptPath).map(\.method), ["GET"])
            let afterStartup = try await relaunched.pendingCommandIDs()
            XCTAssertEqual(afterStartup, [id])
            await relaunched.close()

            let resumed = try await fixture.reopen()
            let resumedConnection = await ConnectionModel(windowSmoke: true, client: resumed)
            await resumedConnection.reconcilePending(resumed)
            XCTAssertEqual(fixture.requests(receiptPath).map(\.method), ["GET"])
            let inbox = await OwnerInboxModel()
            await inbox.setOpen(true)
            try await inbox.read(using: resumed)
            let openEntries = await inbox.entries
            XCTAssertTrue(openEntries.isEmpty)
            await inbox.select(.answered)
            try await inbox.read(using: resumed)
            let history = await inbox.mediaHistory
            let row = try XCTUnwrap(history.first)
            let recovered = try await MediaDecisionConfirmation.recover(for: row, using: resumed)
            let result = try XCTUnwrap(recovered?.result)
            guard case .committed(let receiptID, let data) = result else {
                return XCTFail("Expected the original decision receipt")
            }
            XCTAssertEqual(receiptID, id)
            XCTAssertEqual(data["target_id"].string, "published-target")
            let beforeAcknowledgement = try await resumed.pendingCommandIDs()
            XCTAssertEqual(beforeAcknowledgement, [id])

            try await MediaDecisionConfirmation.consume(result, for: row, using: resumed)
            let remaining = try await resumed.pendingCommandIDs()
            let link = try await resumed.featureCommand(for: MediaFeature.decision.scope(for: row))
            XCTAssertTrue(remaining.isEmpty)
            XCTAssertNil(link)
            try await inbox.read(using: resumed)
            let updatedHistory = await inbox.mediaHistory
            XCTAssertTrue(updatedHistory.isEmpty)
            XCTAssertEqual(fixture.requests("/v1/commands/media_decide").count, 1)
            await resumed.close()
        }
    }

    func testChangedReadySetAndPublishedTargetRefuseWithoutFurtherWrites() async throws {
        let model = MediaFixture([.acceptedPublication])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { scope in
            let client = fixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            let review = try await MediaReview.read(client, entry: entry)
            let plan = try await MediaPublication.read(client, project: "p", round: "round")
            model.changes.add("different-ready-set")
            do {
                _ = try await plan.action(review: review, client: client, inspected: review.inspection)
                    .send(using: client, scope: scope)
                XCTFail("The changed set was sent")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            XCTAssertTrue(fixture.requests("/v1/commands/media_round_publish").isEmpty)
        }
        let unchanged = MediaFixture([.acceptedPublication])
        let publishedFixture = try OwnerFixture(route: unchanged.route)
        try await publishedFixture.withSession { scope in
            let client = publishedFixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            let draft = try await MediaReview.read(client, entry: entry)
            let plan = try await MediaPublication.read(client, project: "p", round: "round")
            publishedFixture.device.permit()
            let admitted = try await plan.action(review: draft, client: client, inspected: draft.inspection)
                .send(using: client, scope: scope)
            guard case .pending = admitted else { return XCTFail("Expected an accepted operation") }
            let recovered = try await OwnerResult.recover(admitted.id, project: "p", using: client, scope: scope)
            let result = try await plan.published(from: recovered, client: client, entry: entry)
            let target = try XCTUnwrap(result)
            unchanged.changes.add("different-published-target")
            do {
                _ = try await target.decision("needs_look", note: "", winner: nil, inspected: target.inspection, client: client)
                    .send(using: client, scope: scope)
                XCTFail("Changed published target was sent")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            XCTAssertTrue(publishedFixture.requests("/v1/commands/media_decide").isEmpty)
            XCTAssertEqual(publishedFixture.requests("/v1/commands/media_round_publish").count, 1)
        }
    }

    func testReadySetAndDecisionBasisChangingDuringPresenceRefuseExecution() async throws {
        let model = MediaFixture([])
        let duringPresence = Record<String>()
        let fixture = try OwnerFixture(onPresence: {
            if let change = duringPresence.values.last { model.changes.add(change) }
        }, route: model.route)
        try await fixture.withSession { scope in
            let client = fixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            let draft = try await MediaReview.read(client, entry: entry)
            let plan = try await MediaPublication.read(client, project: "p", round: "round")
            let action = try plan.action(review: draft, client: client, inspected: draft.inspection)
            duringPresence.add("different-ready-set")
            fixture.device.permit()
            do {
                _ = try await action.send(using: client, scope: scope)
                XCTFail("The preview changed while the owner was signing")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            XCTAssertEqual(fixture.requests("/v1/auth/owner/challenges").count, 1)
            XCTAssertTrue(fixture.requests("/v1/commands/media_round_publish").isEmpty)
        }
        let decisionModel = MediaFixture([])
        let armed = Record<Bool>()
        let decisionFixture = try OwnerFixture(onPresence: {
            if !armed.values.isEmpty { decisionModel.changes.add("different-published-target") }
        }, route: decisionModel.route)
        try await decisionFixture.withSession { scope in
            let client = decisionFixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            let draft = try await MediaReview.read(client, entry: entry)
            let plan = try await MediaPublication.read(client, project: "p", round: "round")
            decisionFixture.device.permit()
            let sent = try await plan.action(review: draft, client: client, inspected: draft.inspection)
                .send(using: client, scope: scope)
            let opened = try await plan.published(from: sent, client: client, entry: entry)
            let published = try XCTUnwrap(opened)
            let decision = try published.decision("accepted", note: "", winner: nil, inspected: published.inspection, client: client)
            armed.add(true)
            decisionFixture.device.permit()
            do {
                _ = try await decision.send(using: client, scope: scope)
                XCTFail("The published target changed while the owner was signing")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            XCTAssertEqual(decisionFixture.requests("/v1/auth/owner/challenges").count, 2)
            XCTAssertTrue(decisionFixture.requests("/v1/commands/media_decide").isEmpty)
        }
    }

    func testMixedDraftTerminalSelectionSignsOnlyReadyItem() async throws {
        // Nalgrove service-gates run 0758481b-d2b7-4464-8e46-3fdefd334a5d.
        // media_intake::mixed_draft_terminal_selection_publishes_only_ready_items.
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
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/queries/media_round_header": Self.respondMedia(reply, reviewHeader)
            case "/v1/queries/media_item_get": Self.respondMedia(reply, item.fields)
            case "/v1/commands/media_publication_preview":
                guard request.fields["project_id"] as? String == project, request.fields["round_id"] as? String == round,
                      request.fields["limit"] as? Int == 50, request.headers["checklist-command-admission"] == nil
                else { return false }
                switch request.fields["cursor"] as? String {
                case nil: Self.respondMedia(reply, first.fields)
                case cursor: Self.respondMedia(reply, last.fields)
                default: return false
                }
            case "/v1/commands/media_round_publish":
                guard service.verifiesCommand(request, projectIDInBody: true),
                      request.fields["round_id"] as? String == round,
                      request.fields["expected_revision"] as? Int64 == revision,
                      request.fields["observed_context_token"] as? String == context,
                      request.fields["selection"] == nil,
                      let items = request.fields["items"] as? [[String: Any]],
                      let signed = try? items.map(wire), signed == [ready.wire],
                      let id = request.headers["checklist-command-id"] else { return false }
                reply.json(OwnerFixture.receipt(id, data: ["state": "open"]))
            default: return false
            }
            return true
        }
        try await assertOnlyReadyItemPublishes(fixture: fixture, project: project, round: round, ready: ready)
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
        let fixture = try largeReadySetFixture(model: model, compact: compact, rows: rows, expected: expected, parts: parts)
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

    private func largeReadySetFixture(model: MediaFixture, compact: [String: WatchValue], rows: [[String: WatchValue]],
                                      expected: [WatchValue], parts: Record<[WatchValue]>) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            if request.path == "/v1/commands/media_round_publish" {
                guard service.verifiesCommand(request, projectIDInBody: true),
                      request.fields["items"] == nil, request.fields["expected_revision"] as? Int == 10,
                      request.fields["observed_context_token"] as? String == model.context,
                      (request.fields["selection"] as? [String: String])?["staged"] == "staged-71",
                      parts.values.flatMap({ $0 }) == expected,
                      let id = request.headers["checklist-command-id"] else { return false }
                model.publicationIDs.add(id)
                var published = model.round()
                published["manifest"] = ["id": "publication-manifest", "digest": fixtureDigest, "item_count": expected.count]
                reply.json(OwnerFixture.receipt(id, data: published))
                return true
            }
            guard request.method == "POST", request.path == "/v1/commands/media_publication_preview",
                  request.fields["project_id"] as? String == "p", request.fields["round_id"] as? String == "round"
            else { return model.route(request, reply, service) }
            if let staged = request.fields["selection_items"] as? [[String: Any]] {
                let page = parts.values.count
                let prior = request.fields["selection_cursor"] as? String
                guard prior == (page == 0 ? nil : "staged-\(page)"), !staged.isEmpty, staged.count <= 25,
                      let tuples = try? staged.map(wire) else { return false }
                parts.add(tuples)
                Self.respondMedia(reply, ["round": .object(compact), "selection": .object(["staged": .string("staged-\(page + 1)")])])
            } else {
                let start = (request.fields["cursor"] as? String).flatMap(Int.init) ?? 0
                let end = min(start + 50, rows.count)
                let more = end < rows.count
                Self.respondMedia(reply, ["round": .object(compact), "items": .array(rows[start..<end].map(WatchValue.object)),
                    "has_more": .boolean(more), "next_cursor": more ? .string(String(end)) : .null,
                    "selection": more ? .null : .object(["item_count": .integer(Int64(expected.count)),
                        "digest": .string(fixtureDigest), "window": .string("window")])])
            }
            return true
        }
    }

    private static func respondMedia(_ reply: LoopbackHTTPS.Reply, _ data: [String: WatchValue]) {
        guard let bytes = try? JSONEncoder().encode(["data": WatchValue.object(data)]) else { return reply.json(500, [:]) }
        reply.send(200, bytes: bytes, headers: ["Cache-Control": "no-store", "Content-Type": "application/json"])
    }
}
