@testable import ChecklistTestFixtures
@testable import ChecklistNeedsYou
import XCTest
@testable import ChecklistApp
@testable import ChecklistOwner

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
            let (publicationID, recovered, published) = try await recoverPublishedTarget(
                replacement: replacement, entry: entry, confirmation: confirmation, review: review
            )
            let stream = try await fixture.startStream(replacement)
            defer { stream.cancel() }
            fixture.device.permit()
            let confirmedDecision = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
            _ = try await confirmedDecision.send(review: published, inspected: published.inspection, using: replacement)
            stream.cancel()
            _ = await stream.result
            await replacement.close()
            let check = RecoveredDecisionCheck(
                entry: entry, confirmed: confirmedDecision,
                publicationID: publicationID, recoveredPublicationID: recovered.id
            )
            try await assertRecoveredDecision(fixture: fixture, model: model, check: check)
        }
    }

    private func recoverPublishedTarget(
        replacement: ChecklistClient, entry: InboxEntry,
        confirmation: MediaPublicationConfirmation, review: MediaReview
    ) async throws -> (String, OwnerResult, MediaReview) {
        let targetScope = MediaFeature.publication.scope(for: entry)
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
        return (publicationID, recovered, published)
    }

    private struct RecoveredDecisionCheck {
        let entry: InboxEntry
        let confirmed: MediaDecisionConfirmation
        let publicationID: String
        let recoveredPublicationID: String
    }

    private func assertRecoveredDecision(
        fixture: OwnerFixture, model: MediaFixture, check: RecoveredDecisionCheck
    ) async throws {
        let decisionScope = MediaFeature.decision.scope(for: check.entry)
        let targetScope = MediaFeature.publication.scope(for: check.entry)
        let resumed = try await fixture.reopen()
        let decisionID = try XCTUnwrap(model.decisionIDs.values.first)
        let startup = try await resumed.recoverCommand(decisionID)
        XCTAssertEqual(startup?.id, decisionID)
        let inbox = await OwnerInboxModel()
        try await inbox.read(using: resumed)
        let openRows = try await OwnerInboxPage.read(resumed, status: .open).entries
        let openCount = await inbox.count
        XCTAssertTrue(openRows.isEmpty)
        XCTAssertEqual(openCount, 0)
        await inbox.showReceipts(true)
        try await inbox.read(using: resumed)
        let history = await inbox.mediaHistory
        let recoveryRow = try XCTUnwrap(history.first)
        XCTAssertEqual(history.count, 1)
        XCTAssertEqual(recoveryRow.id, check.entry.id)
        let recovery = try await recoverDecision(for: recoveryRow, using: resumed)
        let (decision, savedDecision) = try XCTUnwrap(recovery)
        XCTAssertEqual(savedDecision, check.confirmed)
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
        XCTAssertNotEqual(decision.id, check.recoveredPublicationID)
        try assertRecoveredDecisionRequests(fixture: fixture, model: model, publicationID: check.publicationID)
    }

    private func assertRecoveredDecisionRequests(
        fixture: OwnerFixture, model: MediaFixture, publicationID: String
    ) throws {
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
}

extension MediaActionTests {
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
            try await assertStartupReconcileKeepsDecisionPending(fixture: fixture, id: id)
            try await assertResumedDecisionAcknowledgement(fixture: fixture, id: id)
        }
    }

    private func assertStartupReconcileKeepsDecisionPending(fixture: OwnerFixture, id: String) async throws {
        let relaunched = try await fixture.reopen()
        let connection = await ConnectionModel(windowSmoke: true, client: relaunched)
        let receiptPath = "/v1/commands/" + id
        await connection.reconcilePending(relaunched)
        XCTAssertEqual(fixture.requests(receiptPath).map(\.method), ["GET"])
        let afterStartup = try await relaunched.pendingCommandIDs()
        XCTAssertEqual(afterStartup, [id])
        await relaunched.close()
    }

    private func assertResumedDecisionAcknowledgement(fixture: OwnerFixture, id: String) async throws {
        let resumed = try await fixture.reopen()
        let resumedConnection = await ConnectionModel(windowSmoke: true, client: resumed)
        await resumedConnection.reconcilePending(resumed)
        XCTAssertEqual(fixture.requests("/v1/commands/" + id).map(\.method), ["GET"])
        let inbox = await OwnerInboxModel()
        try await inbox.read(using: resumed)
        let openEntries = try await OwnerInboxPage.read(resumed, status: .open).entries
        XCTAssertTrue(openEntries.isEmpty)
        await inbox.showReceipts(true)
        try await inbox.read(using: resumed)
        let history = await inbox.mediaHistory
        let row = try XCTUnwrap(history.first)
        let recovered = try await recoverDecision(for: row, using: resumed)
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
}
