@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

extension MediaActionTests {
    func testContextActionsPrecedePreviewOfMigratedReadySet() async throws {
        let model = MediaFixture([.showAttention, .requireContext])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { scope in
            let client = fixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            let old = try await MediaReview.read(client, entry: entry)
            let beforeContext = try await MediaPublication.read(client, project: "p", round: "round")
            XCTAssertThrowsError(try beforeContext.action(review: old, client: client, inspected: old.inspection))
            fixture.device.permit()
            let approval = try await old.approveContext(client: client).send(using: client, scope: scope)
            guard case .committed = approval else { return XCTFail("Expected separate approval receipt") }
            let approved = try await MediaReview.read(client, entry: entry)
            fixture.device.permit()
            let reconciliation = try await approved.reconcileContext(reason: "Apply the shown changes", client: client)
                .send(using: client, scope: scope)
            guard case .committed = reconciliation else { return XCTFail("Expected a reconciliation receipt") }
            let current = try await MediaReview.read(client, entry: entry, checkListedTarget: false)
            let preview = try await MediaPublication.read(client, project: "p", round: "round")
            XCTAssertTrue(preview.items.contains { $0.target == "draft-selected-v2" && $0.basis == model.basis })
            XCTAssertThrowsError(try preview.action(review: current, client: client, inspected: old.inspection))
            fixture.device.permit()
            let publication = try await preview.action(review: current, client: client, inspected: current.inspection)
                .send(using: client, scope: scope)
            let result = try await preview.published(from: publication, client: client, entry: entry)
            let published = try XCTUnwrap(result)
            fixture.device.permit()
            let decision = try await published.decision("needs_look", note: "", winner: nil,
                                                       inspected: published.inspection, client: client)
                .send(using: client, scope: scope)
            XCTAssertEqual(Set([approval.id, reconciliation.id, publication.id, decision.id]).count, 4)
            XCTAssertEqual(model.publicationIDs.values.count, 1)
        }
    }

    func testInterruptedContextActionRestoresExactConfirmationAfterMissingReceipt() async throws {
        let model = MediaFixture([.showAttention, .dropContextBeforeCommit, .dropContextReply])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { _ in
            let entry = try InboxEntry(wire(mediaEntry()))
            let review = try await MediaReview.read(fixture.client, entry: entry)
            fixture.device.permit()
            let sent = try MediaContextConfirmation(.reconcile, review: review, reason: "Apply the shown changes")
            let result = try await sent.send(review: review, using: fixture.client)
            guard case .pending(let id) = result else { return XCTFail("Expected an interrupted context action") }
            await fixture.client.close()
            let target = MediaFeature.context.scope(for: entry)
            let restored = try await retryRestoredContextAction(
                id, expected: sent, target: target, entry: entry, fixture: fixture
            )
            XCTAssertTrue(model.migrated)
            XCTAssertEqual(model.contextAttempts.values, [id, id])
            assertSameContextAdmission(fixture)
            try await assertRecoveredContextReceipt(id, restored: restored, target: target, entry: entry, fixture: fixture)
        }
    }

    private func retryRestoredContextAction(
        _ id: String, expected: MediaContextConfirmation, target: DraftScope, entry: InboxEntry, fixture: OwnerFixture
    ) async throws -> MediaContextConfirmation {
        let replacement = try await fixture.reopen()
        let record = try await replacement.featureCommand(for: target)
        let link = try XCTUnwrap(record)
        XCTAssertEqual(link.id, id)
        let restored = try JSONDecoder().decode(MediaContextConfirmation.self, from: XCTUnwrap(link.content))
        XCTAssertEqual(restored, expected)
        let stream = try await fixture.startStream(replacement)
        defer { stream.cancel() }
        let current = try await MediaReview.read(replacement, entry: entry)
        let missing = try await replacement.recoverCommand(id)
        XCTAssertNil(missing)
        let receipt = try await restored.recoverMissingReceipt(id, review: current, using: replacement)
        XCTAssertEqual(receipt, .pending(id))
        fixture.device.permit()
        let retry = try await restored.retry(id, review: current, using: replacement)
        XCTAssertEqual(retry, .pending(id))
        stream.cancel()
        _ = await stream.result
        await replacement.close()
        return restored
    }

    private func assertSameContextAdmission(_ fixture: OwnerFixture) {
        let attempts = fixture.requests("/v1/commands/media_context_reconcile")
        XCTAssertEqual(attempts.count, 2)
        XCTAssertEqual(attempts.first?.body, attempts.last?.body)
        XCTAssertEqual(attempts.first?.headers["checklist-command-admission"], attempts.last?.headers["checklist-command-admission"])
        XCTAssertNotEqual(attempts.first?.headers["checklist-challenge-id"], attempts.last?.headers["checklist-challenge-id"])
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
    }

    private func assertRecoveredContextReceipt(
        _ id: String, restored: MediaContextConfirmation, target: DraftScope, entry: InboxEntry, fixture: OwnerFixture
    ) async throws {
        let relaunched = try await fixture.reopen()
        let migrated = try await MediaReview.read(relaunched, entry: entry, checkListedTarget: false)
        let recovered = try await restored.recoverMissingReceipt(id, review: migrated, using: relaunched)
        guard case .committed(let original, _) = recovered else { return XCTFail("Expected the original context receipt") }
        XCTAssertEqual(original, id)
        try await relaunched.retireFeature(target, commandID: original)
        let retired = try await relaunched.featureCommand(for: target)
        XCTAssertNil(retired)
        XCTAssertFalse(migrated.hasContextAttention)
        XCTAssertEqual(migrated.targetID, "draft-selected-v2")
        await relaunched.close()
    }

    func testInterruptedContextActionRetiresAfterRoundAdvances() async throws {
        let model = MediaFixture([.showAttention, .dropContextBeforeCommit])
        let advanceOnPresence = Record<Bool>()
        let fixture = try OwnerFixture(onPresence: {
            if advanceOnPresence.values.last == true { model.changes.add("advanced-context") }
        }, route: model.route)
        try await fixture.withSession { _ in
            let entry = try InboxEntry(wire(mediaEntry()))
            let original = try await MediaReview.read(fixture.client, entry: entry)
            let sent = try MediaContextConfirmation(.reconcile, review: original, reason: "Apply the earlier changes")
            fixture.device.permit()
            let result = try await sent.send(review: original, using: fixture.client)
            guard case .pending(let id) = result else { return XCTFail("Expected an interrupted context action") }
            await fixture.client.close()
            let replacement = try await fixture.reopen()
            let stream = try await fixture.startStream(replacement)
            defer { stream.cancel() }
            let target = MediaFeature.context.scope(for: entry)
            let record = try await replacement.featureCommand(for: target)
            let link = try XCTUnwrap(record)
            XCTAssertEqual(link.id, id)
            let restored = try JSONDecoder().decode(MediaContextConfirmation.self, from: XCTUnwrap(link.content))
            try await assertMissingReceiptKeepsContextPending(id, target: target, using: replacement)
            advanceOnPresence.add(true)
            fixture.device.permit()
            do {
                _ = try await restored.retry(id, review: original, using: replacement)
                XCTFail("The round advanced while owner presence was requested")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            advanceOnPresence.add(false)
            XCTAssertEqual(model.contextAttempts.values, [id])
            XCTAssertTrue(model.contextReceipts.values.isEmpty)
            try await assertRetiredContextAllowsFreshCommit(
                id, original: original, restored: restored, entry: entry, context: (model, fixture, replacement)
            )
            stream.cancel()
            _ = await stream.result
            await replacement.close()
        }
    }

    private func assertRetiredContextAllowsFreshCommit(
        _ id: String, original: MediaReview, restored: MediaContextConfirmation, entry: InboxEntry,
        context: (model: MediaFixture, fixture: OwnerFixture, client: ChecklistClient)
    ) async throws {
        let (model, fixture, replacement) = context
        let target = MediaFeature.context.scope(for: entry)
        let current = try await MediaReview.read(replacement, entry: entry, checkListedTarget: false)
        XCTAssertEqual(current.roundRevision, original.roundRevision + 1)
        XCTAssertTrue(current.hasContextAttention)
        let recovered = try await restored.recoverMissingReceipt(id, review: current, using: replacement)
        XCTAssertNil(recovered)
        let retired = try await replacement.featureCommand(for: target)
        XCTAssertNil(retired)
        let confirmed = try MediaContextConfirmation(.reconcile, review: current, reason: "Apply the current changes")
        fixture.device.permit()
        let fresh = try await confirmed.send(review: current, using: replacement)
        guard case .committed(let newID, _) = fresh else { return XCTFail("Expected the fresh context action to commit") }
        XCTAssertNotEqual(newID, id)
        XCTAssertEqual(model.contextAttempts.values, [id, newID])
        XCTAssertEqual(model.contextReceipts.values, [newID])
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 2)
        let attempts = fixture.requests("/v1/commands/media_context_reconcile")
        XCTAssertEqual(attempts.map { $0.fields["expected_revision"] as? Int64 }, [original.roundRevision, current.roundRevision])
        let reconciled = try await MediaReview.read(replacement, entry: entry, checkListedTarget: false)
        XCTAssertFalse(reconciled.hasContextAttention)
    }

    private func assertMissingReceiptKeepsContextPending(_ id: String, target: DraftScope,
                                                         using replacement: ChecklistClient) async throws {
        let missing = try await replacement.recoverCommand(id)
        XCTAssertNil(missing)
        do {
            try await replacement.retireFeature(target, commandID: id)
            XCTFail("A missing receipt alone must leave the link pending")
        } catch { XCTAssertEqual(error as? ClientError, .stale) }
    }
}
