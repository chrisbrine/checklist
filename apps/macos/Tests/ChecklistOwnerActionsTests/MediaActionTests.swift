import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport

func mediaEntry(_ id: String = "selected", state: String = "draft", target: String? = nil) -> [String: Any] {
    var row = fixtureEntry("media", id)
    row["round_id"] = "round"
    row["target_id"] = target ?? "draft-\(id)"
    row["round_state"] = state
    row["review_in_draft"] = true
    row["publication_ready"] = true
    return row
}

private final class MediaFixture: @unchecked Sendable {
    static let attachmentReference = "b2338921-871b-4cb7-90ab-e874c59afb65"
    static let managedReference = "06a90bfc-9d15-4c99-8624-58ee5dea6eb1"
    static let original = Data("synthetic managed original".utf8)
    static let attached = Data("synthetic attachment".utf8)
    // The server media_intake/selected.rs and media_decisions/owner_context.rs vectors.
    static let retained = Data("Retained same-digest attachment bytes".utf8)
    static let inline = "Crème\0\r\n🧪"
    static let inlineDigest = "0647586f7414e40a8e5ac6ec1586714b028f610e294af2ccb89865f3922622ce"
    // The server canonical basis for candidate-1 with this exact slot, an empty material
    // metadata map, a*64/b*64 definition/context signatures, and the rubric "synthetic rubric".
    static let inlineBasis = "762dd5b44e33abfc9743bb89456c3beded671e98690168b6fa533c8da46c7220"
    let grantID = UUID().uuidString.lowercased()
    enum Flag: Sendable {
        case requireContext, showAttention, dropPublication, dropBeforeCommit, acceptedPublication, mixedOriginals, dropDecision
        case dropContextBeforeCommit, dropContextReply, retainedAttachment, inlineText
    }
    let flags: Set<Flag>
    let changes = Record<String>()
    let publicationIDs = Record<String>()
    let publicationAttempts = Record<String>()
    let decisionIDs = Record<String>()
    let contextAttempts = Record<String>()
    let contextReceipts = Record<String>()

    init(_ flags: Set<Flag>) { self.flags = flags }

    var contextApproved: Bool { changes.values.contains("context-approved") }
    var contextPending: Bool { flags.contains(.requireContext) && !contextApproved }
    var migrated: Bool { changes.values.contains("context-reconciled") }
    var attention: Bool { flags.contains(.showAttention) && !migrated }
    var published: Bool { !publicationIDs.values.isEmpty }
    var contextAdvanced: Bool { changes.values.contains("advanced-context") }
    var revision: Int {
        10 + (migrated ? 1 : 0) + (contextApproved ? 1 : 0) + (published ? 1 : 0) + (contextAdvanced ? 1 : 0)
    }
    var context: String { "context-\(migrated ? "new" : "old")-\(contextApproved ? "approved" : "base")" }
    var draftTarget: String { migrated ? "draft-selected-v2" : "draft-selected" }
    var basis: String {
        if flags.contains(.inlineText) { return Self.inlineBasis }
        return Data((migrated ? "basis-selected-v2" : "basis-selected").utf8).ownerDigest
    }
    var hasChangedTarget: Bool { changes.values.contains("different-published-target") }
    var changedSet: Bool { changes.values.contains("different-ready-set") }

    func round() -> [String: Any] {
        [
            "id": "round", "project_id": "p", "state": published ? "open" : "draft", "title": "Synthetic round",
            "revision": revision, "observed_context_token": context,
            "manifest": published ? ["id": "publication-manifest", "digest": fixtureDigest, "item_count": 2] : [:],
            "type_revision": ["schema": ["layout": ["review_in_draft": true]]],
            "project_context_approval_required": contextPending,
            "project_context_approval": ["id": "ctx-1", "project_id": "p", "sha256": fixtureDigest,
                                         "project_revision": 21, "body": "Exact synthetic context"],
            "attention": attention ? [["id": "attention-1", "source_id": "ctx-2"]] : [],
            "attention_sources": attention ? [["id": "ctx-2", "revision": contextAdvanced ? 23 : 22]] : [],
            "agent_rule_changes": "owner_only",
        ]
    }

    func item() -> [String: Any] {
        var target: [String: Any] = [
            "id": published ? (hasChangedTarget ? "other-published-target" : "published-target") : draftTarget,
            "title": "Synthetic item", "review_basis_signature": basis, "candidate_ids": ["candidate-1"],
            "attachment_reference_ids": [Self.attachmentReference], "revision": 1,
        ]
        if published {
            target["manifest_id"] = "publication-manifest"
            target["published_from_target_id"] = draftTarget
        }
        var item: [String: Any] = [
            "id": "selected", "project_id": "p", "round_id": "round", "task_id": "t",
            "revision": published ? 6 : 5, "target": target, "publication_ready": true, "published": published,
            "owner_dispositions": ["accepted", "changes_requested", "needs_look"],
            "originals": [["reference_id": Self.attachmentReference, "attachment_id": "proof",
                           "name": "proof.txt", "size": Self.attached.count, "sha256": Self.attached.ownerDigest,
                           "object_version": 3,
                           "availability": "available"]],
            "inspection_targets": [["attachment_id": "proof", "attachment_revision": 5, "object_version": 3,
                                    "project_id": "p", "task_id": "t", "sha256": Self.attached.ownerDigest]],
        ]
        if flags.contains(.retainedAttachment) {
            item["inspection_targets"] = nil
            item["originals"] = [["reference_id": Self.attachmentReference, "attachment_id": "proof",
                "object_version": 1, "name": "Retained.txt", "size": Self.retained.count,
                "sha256": Self.retained.ownerDigest, "availability": "available"]]
        }
        if flags.contains(.inlineText) {
            let changed = changes.values.contains("changed-inline")
            let text = changed ? "Cre\u{0300}me\0\r\n🧪" : Self.inline
            let digest = changed ? Data(text.utf8).ownerDigest : Self.inlineDigest
            target["attachment_reference_ids"] = [] as [String]
            item["target"] = target
            item["inspection_targets"] = nil
            item["originals"] = [] as [[String: Any]]
            item["candidates"] = [["id": "candidate-1", "slots": [["slot_id": "text",
                "text": text, "sha256": digest, "encoding": "utf-8-exact-v1"]]]]
            if !changes.values.contains("missing-inline") {
                item["inline_evidence"] = [["kind": "inline", "candidate_id": "candidate-1",
                    "slot_id": "text", "target_id": target["id"]!, "target_revision": 1,
                    "size": text.utf8.count, "sha256": digest]]
            }
        }
        if flags.contains(.mixedOriginals) {
            item["candidates"] = [["id": "candidate-1", "slots": [["object_id": Self.managedReference,
                "object_version": 7, "sha256": Self.original.ownerDigest, "size": Self.original.count]]]]
            item["inspection_targets"] = nil
            if changes.values.contains("raw-originals") {
                item["inspection_targets"] = [["attachment_id": "proof", "attachment_revision": 5, "object_version": 4,
                    "project_id": "p", "task_id": "t", "sha256": Self.attached.ownerDigest]]
                var originals = item["originals"] as? [[String: Any]] ?? []
                originals[0]["object_version"] = nil
                item["originals"] = originals
            }
            if changes.values.contains("direct-only") {
                target["attachment_reference_ids"] = [] as [String]
                item["target"] = target
                item["inspection_targets"] = nil
                item["originals"] = [] as [[String: Any]]
            }
            if !changes.values.contains("missing-original") {
                var originals = item["originals"] as? [[String: Any]] ?? []
                originals.append(["reference_id": Self.managedReference, "object_id": Self.managedReference,
                    "object_version": 7, "name": "managed.txt", "size": Self.original.count,
                    "sha256": Self.original.ownerDigest, "availability": "available"])
                item["originals"] = originals
            }
        }
        return item
    }

    func preview() -> [String: Any] {
        let rows: [[String: Any]] = ["other", "selected", "unready"].map { item in
            let targetID = item == "selected" ? draftTarget : "draft-\(item)"
            let signature = item == "selected" ? basis : Data("basis-\(item)".utf8).ownerDigest
            let ready = item != "unready" && (item != "other" || !changedSet)
            return ["item_id": item, "title": item, "expected_revision": 5, "target_id": targetID,
                    "review_basis_signature": signature, "publication_ready": ready]
        }
        let compact = round().filter { ["id", "project_id", "state", "title", "revision", "observed_context_token"].contains($0.key) }
        let readyCount = rows.count { $0["publication_ready"] as? Bool == true }
        return ["round": compact, "items": rows, "has_more": false, "next_cursor": NSNull(),
                "selection": ["item_count": readyCount, "digest": fixtureDigest, "window": "fixture-window"]]
    }

    func route(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/workspace":
            let answered = request.query?.contains("owner_inbox_status=answered") == true
            let pending = decisionIDs.values.isEmpty
            let rows = pending && !answered ? [mediaEntry(state: published ? "open" : "draft",
                                                         target: published ? "published-target" : draftTarget)] : []
            OwnerFixture.respond(reply, data: ["owner_inbox": ["version": 1, "status": answered ? "answered" : "open",
                "actionable_count": pending ? 1 : 0, "has_more": false, "next_cursor": NSNull(), "rows": rows]])
        case "/v1/queries/media_round_header": OwnerFixture.respond(reply, data: round())
        case "/v1/queries/media_item_get": OwnerFixture.respond(reply, data: item())
        case "/v1/commands/media_publication_preview":
            guard request.method == "POST", request.fields["project_id"] as? String == "p",
                  request.fields["round_id"] as? String == "round", request.fields["limit"] as? Int == 50,
                  request.headers["checklist-command-admission"] == nil else { return false }
            OwnerFixture.respond(reply, data: preview())
        case "/v1/commands/media_original_read":
            let expected = ["project_id": "p", "round_id": "round", "item_id": "selected",
                            "target_id": draftTarget, "reference_id": Self.managedReference, "representation": "lease"]
            guard request.method == "POST", request.fields["seconds"] as? Int == 180,
                  expected.allSatisfy({ request.fields[$0.key] as? String == $0.value }),
                  request.headers["authorization"]?.hasPrefix("Bearer ") == true,
                  request.headers["checklist-command-admission"] == nil else { return false }
            let grant = transfer(service, file: "original")
            let data: [String: Any] = ["lease_id": UUID().uuidString.lowercased(), "expires_at": grant["expires_at"]!,
                "reference_id": Self.managedReference,
                "verified_original": false, "attachment": ["id": Self.managedReference, "name": "managed.txt",
                    "object_version": changes.values.contains("wrong-lease-version") ? 8 : 7,
                    "size": Self.original.count, "sha256": Self.original.ownerDigest],
                "transfer": grant]
            if changes.values.last == "cacheable-lease" { reply.json(["data": data]) }
            else { OwnerFixture.respond(reply, data: data) }
        case "/v1/queries/attachment_read":
            var metadata = attachment()
            if flags.contains(.retainedAttachment) {
                metadata["size"] = Self.retained.count
                metadata["sha256"] = Self.retained.ownerDigest
                metadata["revision"] = 2
                metadata["object_version"] = 2
            } else { metadata["object_version"] = changes.values.last == "raw-originals" ? 4 : nil }
            OwnerFixture.respond(reply, data: metadata)
        case "/v1/commands/attachment_read":
            var lease = attachment()
            let bytes = flags.contains(.retainedAttachment) ? Self.retained : Self.attached
            let file: String
            if flags.contains(.retainedAttachment) {
                let version = request.fields["object_version"] as? Int ?? 2
                guard [1, 2].contains(version) else { return false }
                lease["object_version"] = version
                lease["revision"] = 2
                file = "attachment-v\(version)"
            } else { file = "attachment" }
            if changes.values.last == "same-bytes-replacement" { lease["object_version"] = 4 }
            OwnerFixture.accept(request, using: service, reply, data: readLease(lease, bytes: bytes, service: service, file: file))
        case "/v1/commands/attachment_read_release":
            guard let hold = request.fields["read_hold_id"] as? String else { return false }
            OwnerFixture.accept(request, using: service, reply, data: ["read_hold_id": hold])
        case "/checklist-managed/projects/p/original", "/checklist-managed/projects/p/attachment":
            guard request.method == "GET", request.headers["authorization"] == nil,
                  request.headers["x-checklist-grant"] == grantID else { return false }
            let bytes = request.path.hasSuffix("/original") ? Self.original : Self.attached
            reply.send(200, bytes: bytes, headers: ["Cache-Control": "no-store"])
        case "/checklist-managed/projects/p/attachment-v1", "/checklist-managed/projects/p/attachment-v2":
            guard request.method == "GET", request.headers["authorization"] == nil,
                  request.headers["x-checklist-grant"] == grantID else { return false }
            reply.send(200, bytes: Self.retained, headers: ["Cache-Control": "no-store"])
        case "/v1/commands/media_context_approve":
            guard service.verifiesCommand(request, projectIDInBody: true) else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            let fields = request.fields
            let valid = contextPending && fields["context_id"] as? String == "ctx-1" &&
                fields["context_sha256"] as? String == fixtureDigest &&
                fields["expected_project_revision"] as? Int == 21 &&
                fields["observed_context_token"] as? String == context
            if valid { changes.add("context-approved") }
            reply.json(valid ? 200 : 412, OwnerFixture.receipt(request.headers["checklist-command-id"] ?? "",
                                                              data: ["id": "ctx-1"], code: valid ? nil : "TARGET_CHANGED"))
        case "/v1/commands/media_context_reconcile":
            guard service.verifiesCommand(request, projectIDInBody: true) else {
                OwnerFixture.refuseOwnerProof(reply)
                return true
            }
            let fields = request.fields
            let valid = attention && fields["attention_ids"] as? [String] == ["attention-1"] &&
                fields["expected_revision"] as? Int == revision &&
                fields["action"] as? String == "migrate" && fields["observed_context_token"] as? String == context
            let id = request.headers["checklist-command-id"] ?? ""
            let attempt = contextAttempts.add(id)
            if valid, flags.contains(.dropContextBeforeCommit), attempt == 1 { reply.drop(); return true }
            if valid {
                changes.add("context-reconciled")
                contextReceipts.add(id)
                if flags.contains(.dropContextReply) { reply.drop(); return true }
            }
            reply.json(valid ? 200 : 412, OwnerFixture.receipt(id, data: ["id": "ctx-2"],
                                                              code: valid ? nil : "TARGET_CHANGED"))
        case "/v1/commands/media_round_publish":
            let id = request.headers["checklist-command-id"] ?? ""
            let selections = request.fields["items"] as? [[String: Any]] ?? []
            guard service.verifiesCommand(request, projectIDInBody: true),
                  request.fields["expected_revision"] as? Int == revision,
                  request.fields["observed_context_token"] as? String == context,
                  selections.map({ $0["item_id"] as? String }) == ["other", "selected"],
                  selections.last?["target_id"] as? String == draftTarget,
                  selections.last?["review_basis_signature"] as? String == basis, !attention, !contextPending,
                  !published else {
                reply.json(412, OwnerFixture.receipt(id, data: [:], code: "MEDIA_BASIS_CHANGED"))
                return true
            }
            let attempt = publicationAttempts.add(id)
            if flags.contains(.dropBeforeCommit), attempt == 1 {
                reply.drop()
                return true
            }
            publicationIDs.add(id)
            if flags.contains(.dropPublication) { reply.drop() }
            else if flags.contains(.acceptedPublication) {
                reply.json(202, ["command_id": id, "command_outcome": "accepted",
                                 "operation_id": UUID().uuidString.lowercased()])
            } else { reply.json(OwnerFixture.receipt(id, data: round())) }
        case "/v1/commands/media_decide":
            if flags.contains(.dropDecision) {
                guard published, !hasChangedTarget, service.verifiesCommand(request, projectIDInBody: true),
                      let id = request.headers["checklist-command-id"] else { return false }
                decisionIDs.add(id)
                reply.drop()
            } else {
                OwnerFixture.accept(request, using: service, reply, data: decisionData,
                                    allowed: published && !hasChangedTarget)
            }
        default:
            if request.method == "GET", let id = contextReceipts.values.first, request.path == "/v1/commands/" + id {
                reply.json(OwnerFixture.receipt(id, data: ["id": "ctx-2"]))
                return true
            }
            if request.method == "GET", let id = decisionIDs.values.first, request.path == "/v1/commands/" + id {
                reply.json(OwnerFixture.receipt(id, data: decisionData))
                return true
            }
            guard request.method == "GET", let id = publicationIDs.values.first,
                  request.path == "/v1/commands/" + id else { return false }
            let committed = round().merging(["revision": 11]) { latest, _ in latest }
            reply.json(OwnerFixture.receipt(id, data: committed))
        }
        return true
    }

    private func transfer(_ service: ScriptedService, file: String) -> [String: Any] {
        ["url": service.origin.description + "/checklist-managed/projects/p/" + file + "?shape=fixture",
         "headers": ["x-checklist-grant": grantID],
         "expires_at": ISO8601DateFormatter().string(from: Date().addingTimeInterval(180))]
    }

    func readLease(_ attachment: [String: Any], bytes: Data, service: ScriptedService, file: String) -> [String: Any] {
        attachment.merging([
            "size": bytes.count, "sha256": bytes.ownerDigest, "offset": 0, "length": bytes.count,
            "next_offset": bytes.count, "chunk_sha256": bytes.ownerDigest, "eof": true, "mode": "managed",
            "unlinked": false, "representation": "original", "object_id": UUID().uuidString.lowercased(),
            "read_hold_id": UUID().uuidString.lowercased(),
            "read_hold_expires_at": ISO8601DateFormatter().string(from: Date().addingTimeInterval(300)),
            "transfer": transfer(service, file: file),
        ]) { _, leased in leased }
    }

    private var decisionData: [String: Any] { ["target_id": "published-target", "origin": "human_ui"] }

    private func attachment() -> [String: Any] {
        ["id": "proof", "project_id": "p", "task_id": "t", "name": "proof.txt", "mode": "managed",
         "availability": "available", "revision": 5, "object_version": 3,
         "size": Self.attached.count, "sha256": Self.attached.ownerDigest]
    }
}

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

    func testMediaReadsTwoByteDistinctLegacyAttachments() async throws {
        let media = MediaFixture([])
        let ids = ["health-é", "health-e\u{301}"]
        let versions = [3, 7]
        let references = [MediaFixture.attachmentReference, MediaFixture.managedReference]
        let content = [MediaFixture.attached, MediaFixture.original]
        let fixture = try OwnerFixture { request, reply, service in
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
            let decisionScope = MediaFeature.decision.scope(for: entry)
            let confirmedDecision = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
            _ = try await confirmedDecision.send(review: published, inspected: published.inspection, using: replacement)
            stream.cancel()
            _ = await stream.result
            await replacement.close()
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
            XCTAssertEqual(savedDecision, confirmedDecision)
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
            XCTAssertNotEqual(decision.id, recovered.id)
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
            let connection = await ConnectionModel(group: "", client: relaunched)
            let receiptPath = "/v1/commands/" + id
            await connection.reconcilePending(relaunched)
            XCTAssertEqual(fixture.requests(receiptPath).map(\.method), ["GET"])
            let afterStartup = try await relaunched.pendingCommandIDs()
            XCTAssertEqual(afterStartup, [id])
            await relaunched.close()

            let resumed = try await fixture.reopen()
            let resumedConnection = await ConnectionModel(group: "", client: resumed)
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
        let fixture = try OwnerFixture { request, reply, service in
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

    private static func respondMedia(_ reply: LoopbackHTTPS.Reply, _ data: [String: WatchValue]) {
        guard let bytes = try? JSONEncoder().encode(["data": WatchValue.object(data)]) else { return reply.json(500, [:]) }
        reply.send(200, bytes: bytes, headers: ["Cache-Control": "no-store", "Content-Type": "application/json"])
    }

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
            let replacement = try await fixture.reopen()
            let target = MediaFeature.context.scope(for: entry)
            let stored = try await replacement.featureCommand(for: target)
            let link = try XCTUnwrap(stored)
            XCTAssertEqual(link.id, id)
            let restored = try JSONDecoder().decode(MediaContextConfirmation.self, from: XCTUnwrap(link.content))
            XCTAssertEqual(restored, sent)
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
            XCTAssertTrue(model.migrated)
            XCTAssertEqual(model.contextAttempts.values, [id, id])
            let attempts = fixture.requests("/v1/commands/media_context_reconcile")
            XCTAssertEqual(attempts.count, 2)
            XCTAssertEqual(attempts.first?.body, attempts.last?.body)
            XCTAssertEqual(attempts.first?.headers["checklist-command-admission"], attempts.last?.headers["checklist-command-admission"])
            XCTAssertNotEqual(attempts.first?.headers["checklist-challenge-id"], attempts.last?.headers["checklist-challenge-id"])
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
            stream.cancel()
            _ = await stream.result
            await replacement.close()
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
            let stored = try await replacement.featureCommand(for: target)
            let link = try XCTUnwrap(stored)
            XCTAssertEqual(link.id, id)
            let restored = try JSONDecoder().decode(MediaContextConfirmation.self, from: XCTUnwrap(link.content))
            let missing = try await replacement.recoverCommand(id)
            XCTAssertNil(missing)
            do {
                try await replacement.retireFeature(target, commandID: id)
                XCTFail("A missing receipt alone must leave the link pending")
            } catch { XCTAssertEqual(error as? ClientError, .stale) }

            advanceOnPresence.add(true)
            fixture.device.permit()
            do {
                _ = try await restored.retry(id, review: original, using: replacement)
                XCTFail("The round advanced while owner presence was requested")
            } catch { XCTAssertEqual(error as? WatchIssue, .changed) }
            advanceOnPresence.add(false)
            XCTAssertEqual(model.contextAttempts.values, [id])
            XCTAssertTrue(model.contextReceipts.values.isEmpty)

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
            stream.cancel()
            _ = await stream.result
            await replacement.close()
        }
    }
}
