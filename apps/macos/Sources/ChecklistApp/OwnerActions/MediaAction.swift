import ChecklistTransport
import CryptoKit
import Foundation

struct MediaSelection: Codable, Equatable, Sendable {
    let id: String
    let revision: Int64
    let target: String
    let basis: String
    let title: String

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.id.opaqueID == rhs.id.opaqueID && lhs.revision == rhs.revision &&
            lhs.target.opaqueID == rhs.target.opaqueID && lhs.basis == rhs.basis && lhs.title == rhs.title
    }

    init(_ row: WatchValue) throws {
        id = try row.requiredText("item_id")
        revision = try row.requiredRevision("expected_revision")
        target = try row.requiredText("target_id")
        basis = try row.requiredText("review_basis_signature")
        guard EvidenceTarget.isDigest(basis) else { throw ClientError.invalidResponse }
        title = row.text("title") ?? id
    }

    var wire: WatchValue {
        .object(["item_id": .string(id), "expected_revision": .integer(revision),
                 "target_id": .string(target), "review_basis_signature": .string(basis)])
    }
}

struct MediaPublication: Codable, Equatable, Sendable {
    struct Summary: Codable, Equatable, Sendable {
        let round: String
        let revision: Int64
        let contextToken: String
        let count: Int
        let digest: String

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.round.opaqueID == rhs.round.opaqueID && lhs.revision == rhs.revision &&
                lhs.contextToken.opaqueID == rhs.contextToken.opaqueID && lhs.count == rhs.count && lhs.digest == rhs.digest
        }
    }

    private struct SelectionDigest {
        private var hash = SHA256()
        private let encoder: JSONEncoder = {
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys]
            return encoder
        }()
        private(set) var count = 0

        mutating func append(_ selection: MediaSelection) throws {
            hash.update(data: try encoder.encode(selection))
            hash.update(data: Data([10]))
            count += 1
        }

        func summary(round: String, revision: Int64, contextToken: String) -> Summary {
            Summary(round: round, revision: revision, contextToken: contextToken, count: count,
                    digest: hash.finalize().map { String(format: "%02x", $0) }.joined())
        }
    }

    let round: String
    let revision: Int64
    let contextToken: String
    let items: [MediaSelection]
    var stagedSelection: String? = nil

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.round.opaqueID == rhs.round.opaqueID && lhs.revision == rhs.revision &&
            lhs.contextToken.opaqueID == rhs.contextToken.opaqueID && lhs.items == rhs.items &&
            lhs.stagedSelection.opaqueID == rhs.stagedSelection.opaqueID
    }

    static func read(_ client: ChecklistClient, project: String, round: String) async throws -> Self {
        var confirmed: [MediaSelection] = []
        let summary = try await scan(client, project: project, round: round) { confirmed.append($0) }
        return Self(round: round, revision: summary.revision, contextToken: summary.contextToken, items: confirmed)
    }

    private static func scan(
        _ client: ChecklistClient, project: String, round: String, visit: (MediaSelection) -> Void = { _ in }
    ) async throws -> Summary {
        var cursor: String?
        var lastItem: String?
        var rowCount = 0
        var ready = SelectionDigest()
        var observedRevision: Int64?
        var observedToken: String?
        while true {
            try Task.checkCancellation()
            var query: [String: WatchValue] = ["round_id": .string(round), "limit": .integer(50)]
            query["cursor"] = cursor.map(WatchValue.string)
            let page = try await client.ownerMediaRead(.publicationPreview, project: project, fields: query)
            let header = page["round"]
            let revision = try header.requiredRevision()
            let token = try header.requiredText("observed_context_token")
            guard header["id"].string.opaqueID == round.opaqueID, header["project_id"].string.opaqueID == project.opaqueID,
                  header["state"].string == "draft",
                  observedRevision == nil || observedRevision == revision,
                  observedToken == nil || observedToken.opaqueID == token.opaqueID else { throw WatchIssue.changed }
            observedRevision = revision
            observedToken = token
            let rows = try page.requireArray("items")
            guard rows.count <= 50 else { throw ClientError.invalidResponse }
            for row in rows {
                let id = try row.requiredText("item_id")
                // The server pages in C-collated item ID order. Track only the boundary.
                guard lastItem.map({ $0.utf8.lexicographicallyPrecedes(id.utf8) }) != false,
                      let isReady = row["publication_ready"].bool else { throw ClientError.invalidResponse }
                lastItem = id
                rowCount += 1
                if isReady {
                    let selection = try MediaSelection(row)
                    try ready.append(selection)
                    visit(selection)
                }
            }
            if page["has_more"].bool == false {
                let commitment = page["selection"]
                guard ready.count > 0, page["next_cursor"] == .null,
                      commitment["item_count"].integer == Int64(rowCount),
                      EvidenceTarget.isDigest(commitment["digest"].string),
                      commitment["window"].string?.isEmpty == false else {
                    throw ClientError.invalidResponse
                }
                return ready.summary(round: round, revision: revision, contextToken: token)
            }
            let next = try page.requiredText("next_cursor")
            guard page["has_more"].bool == true, next.opaqueID != cursor.opaqueID, !rows.isEmpty, page["selection"] == .null else {
                throw ClientError.invalidResponse
            }
            cursor = next
        }
    }

    func summary() throws -> Summary {
        var ready = SelectionDigest()
        for item in items { try ready.append(item) }
        return ready.summary(round: round, revision: revision, contextToken: contextToken)
    }

    func staged(using client: ChecklistClient, project: String) async throws -> Self {
        guard items.count > 200, stagedSelection == nil else { return self }
        var cursor: String?
        for start in stride(from: 0, to: items.count, by: 25) {
            let batch = items[start..<min(start + 25, items.count)]
            var fields: [String: WatchValue] = ["round_id": .string(round), "selection_items": .array(batch.map(\.wire))]
            fields["selection_cursor"] = cursor.map(WatchValue.string)
            let data = try await client.ownerMediaRead(.publicationPreview, project: project, fields: fields)
            let header = data["round"]
            guard header["id"].string.opaqueID == round.opaqueID, header["project_id"].string.opaqueID == project.opaqueID,
                  header["state"].string == "draft", header["revision"].integer == revision,
                  header["observed_context_token"].string.opaqueID == contextToken.opaqueID else { throw WatchIssue.changed }
            cursor = try data["selection"].requiredText("staged")
        }
        var staged = self
        staged.stagedSelection = cursor
        return staged
    }

    func verifySelection(review: MediaReview, inspected: MediaInspection?) throws {
        guard !review.hasUnversionedOriginal else { throw MediaInspectionIssue.heldVersionMissing }
        guard inspected == review.inspection, inspected != nil, review.state == "draft",
              !review.hasContextAttention, !review.needsProjectContext,
              round.opaqueID == review.roundID.opaqueID, revision == review.roundRevision,
              contextToken.opaqueID == review.contextToken.opaqueID,
              let selected = items.first(where: { $0.id.opaqueID == review.entry.id.id.opaqueID }),
              selected.target.opaqueID == review.targetID.opaqueID, selected.revision == review.itemRevision,
              selected.basis == review.basis else { throw WatchIssue.changed }
    }

    func action(review: MediaReview, client: ChecklistClient, inspected: MediaInspection?) throws -> OwnerAction {
        try verifySelection(review: review, inspected: inspected)
        let project = try review.entry.requiredProject()
        var fields: [String: WatchValue] = [
            "round_id": .string(round), "expected_revision": .integer(revision),
            "observed_context_token": .string(contextToken),
        ]
        if let stagedSelection { fields["selection"] = .object(["staged": .string(stagedSelection)]) }
        else {
            guard items.count <= 200 else { throw ClientError.invalidRequest }
            fields["items"] = .array(items.map(\.wire))
        }
        // The signed selections (or the staged selection) bind the server's review bases,
        // which include the exact candidate slots. Recheck the inspected evidence as well.
        let exactPreview = try summary()
        return try OwnerAction("media_round_publish", project: project, subject: round, fields: fields) {
            // Verify both sides of the shown confirmation after presence as well.
            let current = try await MediaReview.read(client, entry: review.entry, checkListedTarget: false)
            guard current.inspection == inspected, current.fence == review.fence,
                  !current.hasContextAttention, !current.needsProjectContext,
                  try await Self.scan(client, project: project, round: round) == exactPreview else { throw WatchIssue.changed }
        }
    }

    func published(
        from result: OwnerResult, client: ChecklistClient, entry: InboxEntry
    ) async throws -> MediaReview? {
        guard case .committed = result else { return nil }
        return try await MediaPublicationConfirmation(item: entry.id.id, plan: self)
            .published(from: result, client: client, entry: entry)
    }
}

struct MediaPublicationConfirmation: Codable, Equatable, Sendable {
    struct Target: Codable, Equatable, Sendable {
        let item: String
        let id: String
        let basis: String

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.item.opaqueID == rhs.item.opaqueID && lhs.id.opaqueID == rhs.id.opaqueID && lhs.basis == rhs.basis
        }
    }

    let summary: MediaPublication.Summary
    let selected: Target
    let stagedSelection: String?
    var item: String { selected.item }

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.summary == rhs.summary && lhs.selected == rhs.selected && lhs.stagedSelection.opaqueID == rhs.stagedSelection.opaqueID
    }

    init(item: String, plan: MediaPublication) throws {
        guard let selected = plan.items.first(where: { $0.id.opaqueID == item.opaqueID }) else { throw WatchIssue.changed }
        self.selected = Target(item: item, id: selected.target, basis: selected.basis)
        summary = try plan.summary()
        stagedSelection = plan.stagedSelection
    }

    init(from decoder: Decoder) throws {
        // Earlier journals kept the full preview. Keep their saved admission usable.
        struct PreviousConfirmation: Decodable { let item: String; let plan: MediaPublication }
        if let previous = try? PreviousConfirmation(from: decoder) {
            try self.init(item: previous.item, plan: previous.plan)
        } else {
            let data = try decoder.container(keyedBy: CodingKeys.self)
            self.init(summary: try data.decode(MediaPublication.Summary.self, forKey: .summary),
                      selected: try data.decode(Target.self, forKey: .selected),
                      stagedSelection: try data.decodeIfPresent(String.self, forKey: .stagedSelection))
        }
    }

    private init(summary: MediaPublication.Summary, selected: Target, stagedSelection: String?) {
        self.summary = summary
        self.selected = selected
        self.stagedSelection = stagedSelection
    }

    func retryPlan(from current: MediaPublication) throws -> MediaPublication {
        guard try current.summary() == summary else { throw WatchIssue.changed }
        var plan = current
        plan.stagedSelection = stagedSelection
        return plan
    }

    func published(
        from result: OwnerResult, client: ChecklistClient, entry: InboxEntry
    ) async throws -> MediaReview? {
        guard case .committed(_, let data) = result else { return nil }
        let manifest = data["manifest"]
        guard data["id"].string.opaqueID == summary.round.opaqueID,
              data["project_id"].string.opaqueID == entry.id.project.opaqueID,
              data["state"].string == "open", manifest["item_count"].integer == Int64(summary.count),
              item.opaqueID == entry.id.id.opaqueID else { throw WatchIssue.changed }
        let published = try await MediaReview.read(client, entry: entry, checkListedTarget: false)
        guard published.state == "open", published.roundRevision == data["revision"].integer,
              published.contextToken.opaqueID == data["observed_context_token"].string.opaqueID,
              published.manifest.opaqueID == manifest["id"].string.opaqueID, published.manifestDigest == manifest["digest"].string,
              published.target["manifest_id"].string.opaqueID == published.manifest.opaqueID,
              published.target["published_from_target_id"].string.opaqueID == selected.id.opaqueID,
              published.basis == selected.basis else { throw WatchIssue.changed }
        return published
    }
}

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
        let manifest = round["manifest"]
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
        switch state {
        case "draft":
            guard round["type_revision"]["schema"]["layout"]["review_in_draft"].bool == true,
                  (item["publication_ready"].bool ?? target["publication_ready"].bool) == true,
                  round["manifest"] == .null || round["manifest"].fields.isEmpty else { throw WatchIssue.changed }
            self.manifest = nil
            manifestDigest = nil
        case "open":
            self.manifest = try manifest.requiredText("id")
            manifestDigest = try manifest.requiredText("digest")
            guard item["published"].bool == true, EvidenceTarget.isDigest(manifestDigest),
                  target["manifest_id"].string.opaqueID == self.manifest.opaqueID else {
                throw WatchIssue.changed
            }
        default: throw WatchIssue.changed
        }
        let originals = try item.requireArray("originals")
        let references = try originals.map { try $0.requiredText("reference_id").opaqueID }
        guard Set(references).count == references.count else { throw ClientError.invalidResponse }
        let attachmentReferences = target["attachment_reference_ids"].array.compactMap { $0.string.opaqueID }
        let objectSlots = item["candidates"].array.flatMap { candidate in
            candidate["slots"].array.filter { $0["object_id"].string != nil }
        }
        let objectReferences = objectSlots.compactMap { $0["object_id"].string.opaqueID }
        guard Set(references) == Set(attachmentReferences + objectReferences) else { throw WatchIssue.changed }
        let targetScope = MediaOriginal.Target(project: project.opaqueID, round: roundID.opaqueID,
                                               item: entry.id.id.opaqueID, target: targetID.opaqueID)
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
        evidence = fileEvidence + (try MediaInlineOriginal.read(item, targetID: targetScope.target).map(MediaOriginal.inline))
        fence = .object([
            "round_id": .string(roundID), "expected_revision": .integer(roundRevision),
            "observed_context_token": .string(contextToken), "manifest_id": self.manifest.map(WatchValue.string) ?? .null,
            "manifest_digest": manifestDigest.map(WatchValue.string) ?? .null,
            "items": .array([.object(["item_id": .string(entry.id.id), "expected_revision": .integer(itemRevision),
                                      "target_id": .string(targetID), "review_basis_signature": .string(basis)])]),
        ])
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
