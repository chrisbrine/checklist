import Foundation
import XCTest
@testable import ChecklistOwner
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

final class MediaFixture: @unchecked Sendable {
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
        if flags.contains(.inlineText) { addInlineText(to: &item, target: target) }
        if flags.contains(.mixedOriginals) { addMixedOriginals(to: &item, target: target) }
        return item
    }

    private func addInlineText(to item: inout [String: Any], target: [String: Any]) {
        var target = target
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

    private func addMixedOriginals(to item: inout [String: Any], target: [String: Any]) {
        var target = target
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
            replyWorkspace(request, reply)
        case "/v1/queries/media_round_header": OwnerFixture.respond(reply, data: round())
        case "/v1/queries/media_item_get": OwnerFixture.respond(reply, data: item())
        case "/v1/commands/media_publication_preview":
            return replyPreview(request, reply)
        case "/v1/commands/media_original_read":
            return replyOriginalLease(request, reply, service)
        case "/v1/queries/attachment_read":
            replyAttachmentMetadata(reply)
        case "/v1/commands/attachment_read":
            return replyAttachmentLease(request, reply, service)
        case "/v1/commands/attachment_read_release":
            return replyAttachmentRelease(request, reply, service)
        case "/checklist-managed/projects/p/original", "/checklist-managed/projects/p/attachment",
             "/checklist-managed/projects/p/attachment-v1", "/checklist-managed/projects/p/attachment-v2":
            return replyManagedTransfer(request, reply)
        case "/v1/commands/media_context_approve":
            return replyContextApproval(request, reply, service)
        case "/v1/commands/media_context_reconcile":
            return replyContextReconciliation(request, reply, service)
        case "/v1/commands/media_round_publish":
            return replyPublication(request, reply, service)
        case "/v1/commands/media_decide":
            return replyDecision(request, reply, service)
        default:
            return replyReceipt(request, reply)
        }
        return true
    }

    private func replyWorkspace(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        let answered = request.query?.contains("owner_inbox_status=answered") == true
        let pending = decisionIDs.values.isEmpty
        let rows = pending && !answered ? [mediaEntry(state: published ? "open" : "draft",
                                                     target: published ? "published-target" : draftTarget)] : []
        OwnerFixture.respond(reply, data: ["owner_inbox": ["version": 1, "status": answered ? "answered" : "open",
            "actionable_count": pending ? 1 : 0, "has_more": false, "next_cursor": NSNull(), "rows": rows]])
    }

    private func replyPreview(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.method == "POST", request.fields["project_id"] as? String == "p",
              request.fields["round_id"] as? String == "round", request.fields["limit"] as? Int == 50,
              request.headers["checklist-command-admission"] == nil else { return false }
        OwnerFixture.respond(reply, data: preview())
        return true
    }

    private func replyOriginalLease(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                                    _ service: ScriptedService) -> Bool {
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
        return true
    }

    private func replyAttachmentMetadata(_ reply: LoopbackHTTPS.Reply) {
        var metadata = attachment()
        if flags.contains(.retainedAttachment) {
            metadata["size"] = Self.retained.count
            metadata["sha256"] = Self.retained.ownerDigest
            metadata["revision"] = 2
            metadata["object_version"] = 2
        } else { metadata["object_version"] = changes.values.last == "raw-originals" ? 4 : nil }
        OwnerFixture.respond(reply, data: metadata)
    }

    private func replyAttachmentLease(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                                      _ service: ScriptedService) -> Bool {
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
        return true
    }

    private func replyAttachmentRelease(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                                        _ service: ScriptedService) -> Bool {
        guard let hold = request.fields["read_hold_id"] as? String else { return false }
        OwnerFixture.accept(request, using: service, reply, data: ["read_hold_id": hold])
        return true
    }

    private func replyManagedTransfer(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.method == "GET", request.headers["authorization"] == nil,
              request.headers["x-checklist-grant"] == grantID else { return false }
        let bytes: Data
        switch request.path {
        case "/checklist-managed/projects/p/original": bytes = Self.original
        case "/checklist-managed/projects/p/attachment": bytes = Self.attached
        default: bytes = Self.retained
        }
        reply.send(200, bytes: bytes, headers: ["Cache-Control": "no-store"])
        return true
    }

    private func replyContextApproval(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                                      _ service: ScriptedService) -> Bool {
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
        return true
    }

    private func replyContextReconciliation(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                                            _ service: ScriptedService) -> Bool {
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
        return true
    }

    private func replyPublication(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                                  _ service: ScriptedService) -> Bool {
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
        return true
    }

    private func replyDecision(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                               _ service: ScriptedService) -> Bool {
        if flags.contains(.dropDecision) {
            guard published, !hasChangedTarget, service.verifiesCommand(request, projectIDInBody: true),
                  let id = request.headers["checklist-command-id"] else { return false }
            decisionIDs.add(id)
            reply.drop()
        } else {
            OwnerFixture.accept(request, using: service, reply, data: decisionData,
                                allowed: published && !hasChangedTarget)
        }
        return true
    }

    private func replyReceipt(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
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

/// The decision that this Mac's journal still keeps for an item, with its reply.
func recoverDecision(for entry: InboxEntry, using client: ChecklistClient) async throws -> (result: OwnerResult, confirmation: MediaDecisionConfirmation?)? {
    let port = await MediaClientPort(client, .init(entry.id.project ?? "", entry.record["round_id"].string ?? ""))
    guard let sent = try await port.sent(entry) else { return nil }
    return (try await port.receipt(sent, entry), sent.choice)
}
