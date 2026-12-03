import ChecklistTransport
import Foundation

struct MediaInspection: Equatable, Sendable {
    let targetID: String
    let basis: String
    let evidence: [MediaOriginal]

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.targetID.opaqueID == rhs.targetID.opaqueID && lhs.basis == rhs.basis && lhs.evidence == rhs.evidence
    }
}

struct MediaReview: Sendable {
    let entry: InboxEntry
    let round: WatchValue
    let item: WatchValue
    let roundID: String
    let roundRevision: Int64
    let itemRevision: Int64
    let state: String
    let contextToken: String
    let targetID: String
    let basis: String
    let manifest: String?
    let manifestDigest: String?
    let evidence: [MediaOriginal]
    let fence: WatchValue

    var target: WatchValue { item["target"] }
    var candidates: [String] { target["candidate_ids"].array.compactMap(\.string) }
    var hasContextAttention: Bool { !round["attention"].array.isEmpty }
    var needsProjectContext: Bool { round["project_context_approval_required"].bool == true }
    var hasUnversionedOriginal: Bool { evidence.contains { !$0.canInspect } }
    var inspection: MediaInspection? {
        guard !evidence.isEmpty, !hasUnversionedOriginal else { return nil }
        return MediaInspection(targetID: targetID, basis: basis, evidence: evidence)
    }

    static func read(_ client: ChecklistClient, entry: InboxEntry, checkListedTarget: Bool = true) async throws -> Self {
        let project = try entry.requiredProject()
        let roundID = try entry.record.requiredText("round_id")
        async let header = client.ownerQuery("media_round_header", project: project, fields: ["round_id": roundID])
        async let selected = client.ownerQuery("media_item_get", project: project,
                                              fields: ["round_id": roundID, "item_id": entry.id.id])
        let (round, item) = try await (header, selected)
        guard round["id"].string.opaqueID == roundID.opaqueID, round["project_id"].string.opaqueID == project.opaqueID,
              item["id"].string.opaqueID == entry.id.id.opaqueID, item["project_id"].string.opaqueID == project.opaqueID,
              item["round_id"].string.opaqueID == roundID.opaqueID else { throw WatchIssue.changed }
        return try Self(entry: entry, project: project, roundID: roundID, round: round, item: item,
                        checkListedTarget: checkListedTarget)
    }

    private init(entry: InboxEntry, project: String, roundID: String, round: WatchValue, item: WatchValue,
                 checkListedTarget: Bool) throws {
        let target = item["target"]
        let attention = try round.requireArray("attention")
        if let reported = round["context_attention"].bool, reported == attention.isEmpty { throw WatchIssue.changed }
        self.entry = entry
        self.roundID = roundID
        self.round = round
        self.item = item
        roundRevision = try round.requiredRevision()
        itemRevision = try item.requiredRevision()
        state = try round.requiredText("state")
        contextToken = try round.requiredText("observed_context_token")
        targetID = try target.requiredText("id")
        basis = try target.requiredText("review_basis_signature")
        guard EvidenceTarget.isDigest(basis) else { throw ClientError.invalidResponse }
        if checkListedTarget, entry.record["target_id"].string.opaqueID != targetID.opaqueID ||
            entry.record["round_state"].string != state { throw WatchIssue.changed }
        let published = try Self.publishedManifest(state: state, round: round, item: item)
        manifest = published.id
        manifestDigest = published.digest
        let targetScope = MediaOriginal.Target(project: project.opaqueID, round: roundID.opaqueID,
                                               item: entry.id.id.opaqueID, target: targetID.opaqueID)
        evidence = try Self.originals(for: item, scope: targetScope)
        fence = .object([
            "round_id": .string(roundID), "expected_revision": .integer(roundRevision),
            "observed_context_token": .string(contextToken), "manifest_id": self.manifest.map(WatchValue.string) ?? .null,
            "manifest_digest": manifestDigest.map(WatchValue.string) ?? .null,
            "items": .array([.object(["item_id": .string(entry.id.id), "expected_revision": .integer(itemRevision),
                                      "target_id": .string(targetID), "review_basis_signature": .string(basis)])]),
        ])
    }

    private static func publishedManifest(
        state: String, round: WatchValue, item: WatchValue
    ) throws -> (id: String?, digest: String?) {
        let target = item["target"]
        let manifest = round["manifest"]
        switch state {
        case "draft":
            guard round["type_revision"]["schema"]["layout"]["review_in_draft"].bool == true,
                  (item["publication_ready"].bool ?? target["publication_ready"].bool) == true,
                  round["manifest"] == .null || round["manifest"].fields.isEmpty else { throw WatchIssue.changed }
            return (nil, nil)
        case "open":
            let id = try manifest.requiredText("id")
            let digest = try manifest.requiredText("digest")
            guard item["published"].bool == true, EvidenceTarget.isDigest(digest),
                  target["manifest_id"].string.opaqueID == id.opaqueID else {
                throw WatchIssue.changed
            }
            return (id, digest)
        default: throw WatchIssue.changed
        }
    }

    private static func originals(for item: WatchValue, scope targetScope: MediaOriginal.Target) throws -> [MediaOriginal] {
        let target = item["target"]
        let originals = try item.requireArray("originals")
        let references = try originals.map { try $0.requiredText("reference_id").opaqueID }
        guard Set(references).count == references.count else { throw ClientError.invalidResponse }
        let attachmentReferences = target["attachment_reference_ids"].array.compactMap { $0.string.opaqueID }
        let objectSlots = item["candidates"].array.flatMap { candidate in
            candidate["slots"].array.filter { $0["object_id"].string != nil }
        }
        let objectReferences = objectSlots.compactMap { $0["object_id"].string.opaqueID }
        guard Set(references) == Set(attachmentReferences + objectReferences) else { throw WatchIssue.changed }
        let attachmentMappings = item["inspection_targets"].array
        let fileEvidence: [MediaOriginal] = try originals.map { row in
            let ref = try row.requiredText("reference_id")
            guard row["availability"].string == "available" else { throw WatchIssue.missing }
            let name = try row.requiredText("name")
            let digest = try row.requiredText("sha256")
            guard UUID(uuidString: ref) != nil, EvidenceTarget.isDigest(digest),
                  let bytes = row["size"].integer, bytes >= 0 else { throw ClientError.invalidResponse }
            if let id = row["attachment_id"].string {
                guard row["object_version"] != .null else { return .unversionedAttachment(ref.opaqueID, name, digest) }
                let version = try row.requiredRevision("object_version")
                guard !id.isEmpty else { throw ClientError.invalidResponse }
                let task = attachmentMappings.first { $0["attachment_id"].string.opaqueID == id.opaqueID }?["task_id"]
                return .attachment(ref.opaqueID, RetainedAttachment(project: targetScope.project, attachment: id.opaqueID,
                    task: task?.string.opaqueID, name: name, version: version, bytes: bytes, sha256: digest))
            }
            guard row["object_id"].string.opaqueID == ref.opaqueID else { throw WatchIssue.changed }
            let version = try row.requiredRevision("object_version")
            guard objectSlots.filter({ $0["object_id"].string.opaqueID == ref.opaqueID }).allSatisfy({
                $0["object_version"].integer == version && $0["sha256"].string == digest && $0["size"].integer == bytes
            }) else { throw WatchIssue.changed }
            return .managed(ref.opaqueID, targetScope, name, version, digest, bytes)
        }
        return fileEvidence + (try MediaInlineOriginal.read(item, targetID: targetScope.target).map(MediaOriginal.inline))
    }

    func decision(
        _ disposition: String, note: String, winner: String?, inspected: MediaInspection?, client: ChecklistClient
    ) throws -> OwnerAction {
        guard !hasUnversionedOriginal else { throw MediaInspectionIssue.heldVersionMissing }
        let allowed = item["owner_dispositions"].array.compactMap(\.string)
        guard state == "open", !hasContextAttention,
              let inspection, inspected == inspection, allowed.contains(disposition),
              ["accepted", "changes_requested", "needs_look", "excluded"].contains(disposition)
        else { throw WatchIssue.changed }
        let body = note.trimmingCharacters(in: .whitespacesAndNewlines)
        if ["changes_requested", "excluded"].contains(disposition), body.isEmpty { throw ClientError.invalidRequest }
        guard body.utf8.count <= 16_000 else { throw ClientError.invalidRequest }
        var fields = fence.fields
        fields["disposition"] = .string(disposition)
        if !body.isEmpty { fields["note"] = .string(body) }
        if disposition == "accepted" {
            guard let candidate = winner ?? (candidates.count == 1 ? candidates.first : nil),
                  candidates.contains(where: { $0.opaqueID == candidate.opaqueID }) else { throw ClientError.invalidRequest }
            fields["winner_id"] = .string(candidate)
        }
        if disposition == "changes_requested", candidates.count > 1 { fields["none_fit"] = .boolean(true) }
        // The signed target and review basis bind the candidate slots the owner inspected.
        return try OwnerAction("media_decide", project: entry.id.project, subject: entry.id.id, fields: fields) {
            let current = try await Self.read(client, entry: entry, checkListedTarget: false)
            guard current.fence == fence, current.inspection == inspected,
                  !current.hasContextAttention,
                  current.item["owner_dispositions"].array.contains(.string(disposition)) else { throw WatchIssue.changed }
        }
    }

    func approveContext(client: ChecklistClient) throws -> OwnerAction {
        let approval = round["project_context_approval"]
        guard needsProjectContext,
              approval["project_id"].string.opaqueID == entry.id.project.opaqueID else { throw WatchIssue.changed }
        let digest = try approval.requiredText("sha256")
        guard EvidenceTarget.isDigest(digest) else { throw ClientError.invalidResponse }
        let fields: [String: WatchValue] = [
            "kind": .string("project"), "expected_project_revision": .integer(try approval.requiredRevision("project_revision")),
            "context_id": .string(try approval.requiredText("id")), "context_sha256": .string(digest),
            "round_id": .string(roundID), "expected_round_revision": .integer(roundRevision),
            "observed_context_token": .string(contextToken),
        ]
        return try OwnerAction("media_context_approve", project: entry.id.project, subject: roundID, fields: fields) {
            let current = try await Self.read(client, entry: entry, checkListedTarget: false)
            guard current.fence == fence, current.needsProjectContext,
                  current.round["project_context_approval"] == approval else { throw WatchIssue.changed }
        }
    }

    func reconcileContext(reason: String, client: ChecklistClient) throws -> OwnerAction {
        let attention = try round.requireArray("attention")
        let ids = try attention.map { try $0.requiredText("id") }
        let reason = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        guard state == "draft", !ids.isEmpty,
              Set(ids.map(\.opaqueID)).count == ids.count, !reason.isEmpty, reason.utf8.count <= 4_000 else {
            throw ClientError.invalidRequest
        }
        return try OwnerAction("media_context_reconcile", project: entry.id.project, subject: roundID, fields: [
            "round_id": .string(roundID), "expected_revision": .integer(roundRevision),
            "observed_context_token": .string(contextToken), "action": .string("migrate"),
            "reason": .string(reason), "attention_ids": .array(ids.map(WatchValue.string)),
        ]) {
            let current = try await Self.read(client, entry: entry, checkListedTarget: false)
            guard current.fence == fence, current.round["attention"] == .array(attention),
                  current.round["attention_sources"] == round["attention_sources"] else { throw WatchIssue.changed }
        }
    }
}

enum MediaInspectionIssue: Error {
    case heldVersionMissing, inlineEvidenceMissing
}

struct MediaInlineOriginal: Hashable, Sendable {
    private struct Slot: Hashable {
        let candidate: OpaqueID
        let id: OpaqueID
    }

    private let slot: Slot
    let target: OpaqueID
    let revision: Int64
    let bytes: Data
    let sha256: String

    var name: String { "\(slot.id.rawValue) · \(slot.candidate.rawValue)" }

    static func read(_ item: WatchValue, targetID: OpaqueID) throws -> [Self] {
        let target = item["target"]
        let candidates = Set(target["candidate_ids"].array.compactMap { $0.string.opaqueID })
        var slots: [Slot: Data] = [:]
        for candidate in item["candidates"].array {
            for row in candidate["slots"].array {
                guard let text = row["text"].string else { continue }
                let id = try candidate.requiredText("id").opaqueID
                let slot = Slot(candidate: id, id: try row.requiredText("slot_id").opaqueID)
                guard candidates.contains(id), slots.updateValue(Data(text.utf8), forKey: slot) == nil else {
                    throw WatchIssue.changed
                }
            }
        }
        let rows = item["inline_evidence"] == .null ? [] : try item.requireArray("inline_evidence")
        if rows.isEmpty && slots.isEmpty { return [] }
        if rows.count < slots.count { throw MediaInspectionIssue.inlineEvidenceMissing }
        let revision = try target.requiredRevision()
        return try rows.map { row in
            let slot = Slot(candidate: try row.requiredText("candidate_id").opaqueID,
                            id: try row.requiredText("slot_id").opaqueID)
            guard row["kind"].string == "inline", row["target_id"].string.opaqueID == targetID,
                  row["target_revision"].integer == revision, let bytes = slots.removeValue(forKey: slot),
                  row["size"].integer == Int64(bytes.count),
                  let digest = row["sha256"].string, digest == bytes.ownerDigest else { throw WatchIssue.changed }
            return Self(slot: slot, target: targetID, revision: revision, bytes: bytes, sha256: digest)
        }
    }
}

enum MediaOriginal: OwnerInspectionTarget {
    struct Target: Hashable, Sendable {
        let project: OpaqueID
        let round: OpaqueID
        let item: OpaqueID
        let target: OpaqueID
    }

    case attachment(OpaqueID, RetainedAttachment)
    case unversionedAttachment(OpaqueID, String, String)
    case managed(OpaqueID, Target, String, Int64, String, Int64)
    case inline(MediaInlineOriginal)

    var canInspect: Bool {
        if case .unversionedAttachment = self { return false }
        return true
    }

    var name: String {
        switch self {
        case .attachment(_, let target): target.name
        case .unversionedAttachment(_, let name, _), .managed(_, _, let name, _, _, _): name
        case .inline(let original): original.name
        }
    }

    var objectVersion: Int64? {
        switch self {
        case .attachment(_, let target): target.version
        case .unversionedAttachment, .inline: nil
        case .managed(_, _, _, let version, _, _): version
        }
    }

    var sha256: String? {
        switch self {
        case .attachment(_, let target): target.sha256
        case .unversionedAttachment(_, _, let digest), .managed(_, _, _, _, let digest, _): digest
        case .inline(let original): original.sha256
        }
    }

    var inlineText: String? {
        guard case .inline(let original) = self else { return nil }
        return String(decoding: original.bytes, as: UTF8.self)
    }

    func readOriginal(using client: ChecklistClient) async throws -> EvidenceFile {
        let reader = EvidenceReader(client: client)
        switch self {
        case .unversionedAttachment:
            throw MediaInspectionIssue.heldVersionMissing
        case .inline:
            throw WatchIssue.unsupported
        case .attachment(_, let target):
            return try await reader.readRetained(target)
        case .managed(let ref, let target, let name, let version, let digest, let bytes):
            let scope = try await client.currentScope()
            let lease = try await client.ownerMediaRead(.originalLease, project: target.project.rawValue, fields: [
                "round_id": .string(target.round.rawValue), "item_id": .string(target.item.rawValue),
                "target_id": .string(target.target.rawValue),
                "reference_id": .string(ref.rawValue), "representation": .string("lease"), "seconds": .integer(180),
            ])
            let file = lease["attachment"]
            guard lease["lease_id"].string.flatMap(UUID.init(uuidString:)) != nil,
                  lease["expires_at"].string == lease["transfer"]["expires_at"].string,
                  lease["reference_id"].string.opaqueID == ref, file["id"].string.opaqueID == ref,
                  file["object_version"].integer == version, file["sha256"].string == digest,
                  file["size"].integer == bytes else { throw WatchIssue.changed }
            let grant = try EvidenceReader.transferGrant(lease["transfer"], project: target.project.rawValue, scope: scope,
                                                         bytes: bytes, digest: digest, representation: .original)
            let url = try await reader.verifiedFile(grant, name: name, type: nil)
            return EvidenceFile(url: url, representation: .original, version: version, sha256: digest, released: false)
        }
    }
}

struct MediaDecisionConfirmation: Codable, Equatable, Sendable {
    let disposition: String
    let note: String
    let winner: String?

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.disposition == rhs.disposition && lhs.note == rhs.note && lhs.winner.opaqueID == rhs.winner.opaqueID
    }

    func action(review: MediaReview, inspected: MediaInspection?, client: ChecklistClient) throws -> OwnerAction {
        try review.decision(disposition, note: note, winner: winner, inspected: inspected, client: client)
    }

    @MainActor func send(review: MediaReview, inspected: MediaInspection?, using client: ChecklistClient) async throws -> OwnerResult {
        let action = try action(review: review, inspected: inspected, client: client)
        let scope = try await client.currentScope()
        return try await MediaDecisionHistory.record(review, scope: scope, using: client) {
            try await action.send(using: client, scope: scope, feature: .init(
                scope: MediaFeature.decision.scope(for: review.entry), content: JSONEncoder().encode(self)))
        }
    }

    static func recover(for entry: InboxEntry, using client: ChecklistClient) async throws
        -> (result: OwnerResult, confirmation: Self?)? {
        let scope = MediaFeature.decision.scope(for: entry)
        guard let link = try await client.featureCommand(for: scope) else { return nil }
        let result = try await OwnerResult.recoverFeature(link.id, target: scope, using: client)
        let confirmation = try link.content.map { try JSONDecoder().decode(Self.self, from: $0) }
        return (result, confirmation)
    }

    static func consume(_ result: OwnerResult, for entry: InboxEntry, using client: ChecklistClient) async throws {
        guard case .committed = result else { throw ClientError.stale }
        let publication = MediaFeature.publication.scope(for: entry)
        if let link = try await client.featureCommand(for: publication), let content = link.content,
           try JSONDecoder().decode(MediaPublicationConfirmation.self, from: content).item.opaqueID == entry.id.id.opaqueID {
            try await client.retireFeature(publication, commandID: link.id)
        }
        try await client.retireFeature(MediaFeature.decision.scope(for: entry), commandID: result.id)
    }
}

struct MediaContextConfirmation: Codable, Equatable, Sendable {
    enum Action: String, Codable, Sendable {
        case approve = "media_context_approve"
        case reconcile = "media_context_reconcile"
    }

    let kind: Action
    let reason: String?
    private let digest: String

    init(_ kind: Action, review: MediaReview, reason: String? = nil) throws {
        self.kind = kind
        self.reason = reason?.trimmingCharacters(in: .whitespacesAndNewlines)
        digest = try Self.digest(kind, review: review)
    }

    private static func digest(_ kind: Action, review: MediaReview) throws -> String {
        let scope = kind == .approve ? [review.round["project_context_approval"]] :
            [review.round["attention"], review.round["attention_sources"]]
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let roundFields = review.fence.ownerFields(["round_id", "expected_revision", "observed_context_token"])
        return try encoder.encode([.object(roundFields)] + scope).ownerDigest
    }

    func action(review: MediaReview, client: ChecklistClient) throws -> OwnerAction {
        guard try matches(review) else { throw WatchIssue.changed }
        switch kind {
        case .approve: return try review.approveContext(client: client)
        case .reconcile: return try review.reconcileContext(reason: reason ?? "", client: client)
        }
    }

    func send(review: MediaReview, using client: ChecklistClient) async throws -> OwnerResult {
        let target = MediaFeature.context.scope(for: review.entry)
        return try await action(review: review, client: client).send(using: client, scope: client.currentScope(),
                                        feature: .init(scope: target, content: JSONEncoder().encode(self)))
    }

    func retry(_ id: String, review: MediaReview, using client: ChecklistClient) async throws -> OwnerResult {
        try await action(review: review, client: client).retry(id, using: client, scope: client.currentScope(),
                                                             feature: MediaFeature.context.scope(for: review.entry))
    }

    private func matches(_ review: MediaReview) throws -> Bool {
        try Self.digest(kind, review: review) == digest
    }

    func recoverMissingReceipt(_ id: String, review: MediaReview, using client: ChecklistClient) async throws -> OwnerResult? {
        guard try !matches(review) else { return .pending(id) }
        let scope = MediaFeature.context.scope(for: review.entry)
        // Look again after reading the changed round in case the old action produced that change.
        guard let receipt = try await client.recoverCommand(id, retiringSupersededContext: scope) else { return nil }
        return try await OwnerResult.observe(receipt, feature: scope, using: client)
    }
}

enum MediaFeature: String {
    case publication, decision, context

    func scope(for entry: InboxEntry) -> DraftScope {
        let subject = self == .decision ? entry.id.id : entry.record["round_id"].string ?? ""
        return scope(project: entry.id.project, subject: subject)
    }

    func scope(project: String?, subject: String) -> DraftScope {
        .init(projectID: project, form: "media:\(rawValue):" + Data(subject.utf8).ownerDigest)
    }
}
