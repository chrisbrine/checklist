@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

final class MediaActionTests: XCTestCase, @unchecked Sendable {
    func testRetainedV1IsReadAfterSameDigestV2BecomesCurrent() async throws {
        let model = MediaFixture([.retainedAttachment])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { _ in
            let client = fixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            let review = try await MediaReview.read(client, entry: entry)
            let retained = try XCTUnwrap(review.evidence.first)
            fixture.device.permit(2)
            let file = try await retained.readOriginal(using: client)
            defer { file.discard() }
            XCTAssertEqual(file.version, 1)
            XCTAssertEqual(try Data(contentsOf: file.url), MediaFixture.retained)
            XCTAssertTrue(file.released)
            let leases = fixture.requests("/v1/commands/attachment_read")
            XCTAssertEqual(leases.map { $0.fields["object_version"] as? Int }, [1])
            XCTAssertEqual(leases.map { $0.fields["representation"] as? String }, ["original"])
            XCTAssertEqual(fixture.requests("/v1/commands/attachment_read_release").count, 1)
            XCTAssertEqual(fixture.requests("/checklist-managed/projects/p/attachment-v1").count, 1)
            XCTAssertTrue(fixture.requests("/checklist-managed/projects/p/attachment-v2").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/queries/attachment_read").isEmpty)
        }
    }

    func testInlineTextInspectionBindsSignedPublicationAndDecision() async throws {
        let model = MediaFixture([.inlineText])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { scope in
            let client = fixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            let draft = try await MediaReview.read(client, entry: entry)
            let inspected = try XCTUnwrap(draft.inspection)
            XCTAssertEqual(inspected.evidence.map(\.sha256), [MediaFixture.inlineDigest])
            let text = try XCTUnwrap(inspected.evidence.first?.inlineText)
            XCTAssertEqual(Data(text.utf8), Data(MediaFixture.inline.utf8))
            XCTAssertEqual(text.utf8.count, 13)
            let plan = try await MediaPublication.read(client, project: "p", round: "round")
            fixture.device.permit()
            let sent = try await plan.action(review: draft, client: client, inspected: inspected)
                .send(using: client, scope: scope)
            guard case .committed = sent else { return XCTFail("Expected signed publication receipt") }
            let opened = try await plan.published(from: sent, client: client, entry: entry)
            let published = try XCTUnwrap(opened)
            XCTAssertThrowsError(try published.decision("accepted", note: "", winner: nil,
                                                       inspected: inspected, client: client))
            let publishedInspection = try XCTUnwrap(published.inspection)
            XCTAssertEqual(publishedInspection.evidence.map(\.sha256), [MediaFixture.inlineDigest])
            fixture.device.permit()
            let decision = try await published.decision("accepted", note: "", winner: nil,
                                                        inspected: publishedInspection, client: client)
                .send(using: client, scope: scope)
            guard case .committed = decision else { return XCTFail("Expected decision receipt") }

            let publications = fixture.requests("/v1/commands/media_round_publish")
            let decisions = fixture.requests("/v1/commands/media_decide")
            XCTAssertEqual(publications.count, 1)
            XCTAssertEqual(decisions.count, 1)
            let publication = try XCTUnwrap(publications.first)
            let signed = try XCTUnwrap(decisions.first)
            // Both fixture routes verify and consume their challenge before returning a commit.
            XCTAssertNotEqual(publication.headers["checklist-challenge-id"], signed.headers["checklist-challenge-id"])
            let selections = try XCTUnwrap(publication.fields["items"] as? [[String: Any]])
            XCTAssertEqual(selections.last?["review_basis_signature"] as? String, MediaFixture.inlineBasis)
            let items = try XCTUnwrap(signed.fields["items"] as? [[String: Any]])
            XCTAssertEqual(items.first?["review_basis_signature"] as? String, MediaFixture.inlineBasis)
            XCTAssertEqual(items.first?["target_id"] as? String, published.targetID)
            XCTAssertEqual(signed.fields["winner_id"] as? String, "candidate-1")
            XCTAssertTrue(fixture.requests("/v1/commands/attachment_read").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/commands/media_original_read").isEmpty)
        }
    }

    func testMissingInlineEvidenceRefusesPublication() async throws {
        let model = MediaFixture([.inlineText])
        model.changes.add("missing-inline")
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { _ in
            let client = fixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            do {
                _ = try await MediaReview.read(client, entry: entry)
                XCTFail("Text alone satisfied the required server evidence")
            } catch {
                XCTAssertEqual(error as? MediaInspectionIssue, .inlineEvidenceMissing)
            }
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testChangedInlineBytesDuringPresenceRefuseSigning() async throws {
        for published in [false, true] {
            let model = MediaFixture([.inlineText])
            if published { model.publicationIDs.add("fixture-publication") }
            let fixture = try OwnerFixture(onPresence: { model.changes.add("changed-inline") }, route: model.route)
            try await fixture.withSession { scope in
                let client = fixture.client
                let entry = try InboxEntry(wire(published ? mediaEntry(state: "open", target: "published-target") : mediaEntry()))
                let review = try await MediaReview.read(client, entry: entry)
                let inspected = try XCTUnwrap(review.inspection)
                let action: OwnerAction
                if published {
                    action = try review.decision("accepted", note: "", winner: nil, inspected: inspected, client: client)
                } else {
                    let plan = try await MediaPublication.read(client, project: "p", round: "round")
                    action = try plan.action(review: review, client: client, inspected: inspected)
                }
                let signaturesBefore = fixture.device.signaturesProduced
                fixture.device.permit()
                do {
                    _ = try await action.send(using: client, scope: scope)
                    XCTFail("Byte-distinct inline text replaced the reviewed evidence")
                } catch {
                    XCTAssertEqual(error as? WatchIssue, .changed)
                }
                let current = try await MediaReview.read(client, entry: entry)
                XCTAssertEqual(current.basis, review.basis)
                XCTAssertEqual(current.evidence.first?.inlineText, review.evidence.first?.inlineText)
                XCTAssertNotEqual(current.inspection, inspected)
                XCTAssertEqual(fixture.requests("/v1/auth/owner/challenges").count, 1)
                XCTAssertEqual(fixture.device.signaturesProduced - signaturesBefore, 0, action.intent.method)
                XCTAssertTrue(fixture.vault.readAllJournals().isEmpty)
                XCTAssertTrue(fixture.requests("/v1/commands/\(action.intent.method)").isEmpty)
            }
        }
    }
}

extension MediaActionTests {
    func testMediaReadsTwoByteDistinctLegacyAttachments() async throws {
        let versions = [3, 7]
        let content = [MediaFixture.attached, MediaFixture.original]
        let fixture = try distinctLegacyAttachmentFixture(versions: versions, content: content)
        try await fixture.withSession { _ in
            let entry = try XCTUnwrap(InboxEntry(wire(mediaEntry())))
            let result = try await MediaReview.read(fixture.client, entry: entry)
            XCTAssertEqual(result.evidence.map(\.objectVersion), versions.map { Int64($0) })
            XCTAssertEqual(result.evidence.map(\.sha256), content.map(\.ownerDigest))
            fixture.device.permit(4)
            for (target, bytes) in zip(result.evidence, content) {
                let file = try await target.readOriginal(using: fixture.client)
                defer { file.discard() }
                XCTAssertEqual(try Data(contentsOf: file.url), bytes)
                XCTAssertTrue(file.released)
            }
            XCTAssertEqual(fixture.requests("/v1/commands/attachment_read").count, 2)
            XCTAssertTrue(fixture.requests("/v1/queries/attachment_read").isEmpty)
        }
    }

    private func distinctLegacyAttachmentFixture(versions: [Int], content: [Data]) throws -> OwnerFixture {
        let media = MediaFixture([])
        let ids = ["health-é", "health-e\u{301}"]
        let references = [MediaFixture.attachmentReference, MediaFixture.managedReference]
        return try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/queries/media_round_header":
                OwnerFixture.respond(reply, data: media.round())
            case "/v1/queries/media_item_get":
                var item = media.item()
                var target = item["target"] as? [String: Any] ?? [:]
                target["attachment_reference_ids"] = references
                item["target"] = target
                item["originals"] = ids.indices.map { i in [
                    "reference_id": references[i], "attachment_id": ids[i], "name": "file-\(i)",
                    "size": content[i].count, "sha256": content[i].ownerDigest,
                    "object_version": versions[i], "availability": "available",
                ] }
                item["inspection_targets"] = ids.indices.map { i in [
                    "attachment_id": ids[i], "attachment_revision": i + 1, "task_id": "t",
                    "sha256": content[i].ownerDigest,
                ] }
                OwnerFixture.respond(reply, data: item)
            case "/v1/commands/attachment_read":
                guard let id = request.fields["attachment_id"] as? String,
                      let i = ids.firstIndex(where: { $0.opaqueID == id.opaqueID }),
                      request.fields["object_version"] as? Int == versions[i] else { return false }
                let attachment: [String: Any] = ["id": ids[i], "project_id": "p", "task_id": "t",
                    "revision": i + 1, "object_version": versions[i], "name": "file-\(i)"]
                let lease = media.readLease(attachment, bytes: content[i], service: service, file: "distinct-\(i)")
                OwnerFixture.accept(request, using: service, reply, data: lease)
            case "/checklist-managed/projects/p/distinct-0", "/checklist-managed/projects/p/distinct-1":
                guard request.method == "GET", request.headers["x-checklist-grant"] == media.grantID,
                      let i = request.path.last?.wholeNumberValue else { return false }
                reply.send(200, bytes: content[i], headers: ["Cache-Control": "no-store"])
            default: return media.route(request, reply, service)
            }
            return true
        }
    }

    func testMixedAndDirectOriginalsRequireVerifiedBytesAndExactLeaseVersion() async throws {
        // media_authoring/reads.rs returns hold-backed and direct rows in `originals`.
        // media_intake/selected.rs qualifies the direct no-store lease and object version.
        let model = MediaFixture([.mixedOriginals])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { _ in
            let client = fixture.client
            let entry = try InboxEntry(wire(mediaEntry()))
            let review = try await MediaReview.read(client, entry: entry)
            XCTAssertEqual(review.evidence.count, 2)
            let plan = try await MediaPublication.read(client, project: "p", round: "round")
            let attached = try XCTUnwrap(review.evidence.first)
            let direct = try XCTUnwrap(review.evidence.last)
            fixture.device.permit(2)
            let first = try await attached.readOriginal(using: client)
            defer { first.discard() }
            XCTAssertEqual(try Data(contentsOf: first.url), MediaFixture.attached)
            XCTAssertThrowsError(try plan.action(review: review, client: client,
                inspected: MediaInspection(targetID: review.targetID, basis: review.basis, evidence: [attached])))
            let second = try await direct.readOriginal(using: client)
            defer { second.discard() }
            XCTAssertEqual(try Data(contentsOf: second.url), MediaFixture.original)
            XCTAssertEqual(second.version, 7)
            XCTAssertEqual(second.sha256, MediaFixture.original.ownerDigest)
            XCTAssertNoThrow(try plan.action(review: review, client: client, inspected: review.inspection))

            model.changes.add("same-bytes-replacement")
            fixture.device.permit(2)
            do {
                let replacement = try await attached.readOriginal(using: client)
                replacement.discard()
                XCTFail("A same-digest replacement satisfied the held version")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            XCTAssertEqual(fixture.requests("/checklist-managed/projects/p/attachment").count, 1)

            try await assertRawOriginalsRequireHeldVersion(model: model, fixture: fixture, entry: entry, plan: plan)
            try await assertDirectOriginalLease(model: model, fixture: fixture, entry: entry, direct: direct)
        }
    }

    private func assertRawOriginalsRequireHeldVersion(
        model: MediaFixture, fixture: OwnerFixture, entry: InboxEntry, plan: MediaPublication
    ) async throws {
        let client = fixture.client
        let metadataReads = fixture.requests("/v1/queries/attachment_read").count
        model.changes.add("raw-originals")
        let raw = try await MediaReview.read(client, entry: entry)
        let held = try XCTUnwrap(raw.evidence.first)
        XCTAssertNil(held.objectVersion)
        XCTAssertNil(raw.inspection)
        XCTAssertEqual(fixture.requests("/v1/queries/attachment_read").count, metadataReads)
        XCTAssertThrowsError(try plan.action(review: raw, client: client, inspected: raw.inspection)) {
            XCTAssertEqual($0 as? MediaInspectionIssue, .heldVersionMissing)
        }
        XCTAssertThrowsError(try raw.decision("needs_look", note: "", winner: nil, inspected: nil, client: client)) {
            XCTAssertEqual($0 as? MediaInspectionIssue, .heldVersionMissing)
        }
        let leases = fixture.requests("/v1/commands/attachment_read").count
        do {
            let unpinned = try await held.readOriginal(using: client)
            unpinned.discard()
            XCTFail("An original without a held version received a lease")
        } catch { XCTAssertEqual(error as? MediaInspectionIssue, .heldVersionMissing) }
        XCTAssertEqual(fixture.requests("/v1/commands/attachment_read").count, leases)
    }

    private func assertDirectOriginalLease(model: MediaFixture, fixture: OwnerFixture, entry: InboxEntry,
                                           direct: MediaOriginal) async throws {
        let client = fixture.client
        model.changes.add("direct-only")
        let directOnly = try await MediaReview.read(client, entry: entry)
        XCTAssertEqual(directOnly.evidence, [direct])
        model.changes.add("cacheable-lease")
        do {
            let invalid = try await direct.readOriginal(using: client)
            invalid.discard()
            XCTFail("A cacheable lease response exposed a transfer grant")
        } catch { XCTAssertEqual(error as? ClientError, .invalidResponse) }
        model.changes.add("wrong-lease-version")
        do {
            let invalid = try await direct.readOriginal(using: client)
            invalid.discard()
            XCTFail("An older reference accepted a different lease version")
        } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
        XCTAssertEqual(fixture.requests("/checklist-managed/projects/p/original").count, 1)
        model.changes.add("missing-original")
        do {
            _ = try await MediaReview.read(client, entry: entry)
            XCTFail("A missing required reference still offered inspection")
        } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
        XCTAssertTrue(fixture.requests("/v1/queries/media_round_get").isEmpty)
    }
}
