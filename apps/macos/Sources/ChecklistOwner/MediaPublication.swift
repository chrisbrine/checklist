import ChecklistTransport
import CryptoKit
import Foundation

public struct MediaSelection: Codable, Equatable, Sendable {
    let id: String
    public let revision: Int64
    let target: String
    let basis: String
    public let title: String

    public static func == (lhs: Self, rhs: Self) -> Bool {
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

    public var wire: WatchValue {
        .object(["item_id": .string(id), "expected_revision": .integer(revision),
                 "target_id": .string(target), "review_basis_signature": .string(basis)])
    }
}

public struct MediaPublication: Codable, Equatable, Sendable {
    public struct Summary: Codable, Equatable, Sendable {
        let round: String
        let revision: Int64
        let contextToken: String
        let count: Int
        let digest: String

        public static func == (lhs: Self, rhs: Self) -> Bool {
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

    public let round: String
    public let revision: Int64
    public let contextToken: String
    public let items: [MediaSelection]
    public internal(set) var stagedSelection: String? = nil

    public static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.round.opaqueID == rhs.round.opaqueID && lhs.revision == rhs.revision &&
            lhs.contextToken.opaqueID == rhs.contextToken.opaqueID && lhs.items == rhs.items &&
            lhs.stagedSelection.opaqueID == rhs.stagedSelection.opaqueID
    }

    public static func read(_ client: ChecklistClient, project: String, round: String) async throws -> Self {
        var confirmed: [MediaSelection] = []
        let summary = try await scan(client, project: project, round: round) { confirmed.append($0) }
        return Self(round: round, revision: summary.revision, contextToken: summary.contextToken, items: confirmed)
    }
    private static func scan(
        _ client: ChecklistClient, project: String, round: String, visit: (MediaSelection) -> Void = { _ in }
    ) async throws -> Summary {
        var cursor: String?
        var lastItem: String?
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
            try appendReadyRows(rows, lastItem: &lastItem, ready: &ready, visit: visit)
            if page["has_more"].bool == false {
                try validateCommitment(page, readyCount: ready.count)
                return ready.summary(round: round, revision: revision, contextToken: token)
            }
            let next = try page.requiredText("next_cursor")
            guard page["has_more"].bool == true, next.opaqueID != cursor.opaqueID, !rows.isEmpty, page["selection"] == .null else {
                throw ClientError.invalidResponse
            }
            cursor = next
        }
    }

    private static func appendReadyRows(
        _ rows: [WatchValue], lastItem: inout String?, ready: inout SelectionDigest,
        visit: (MediaSelection) -> Void
    ) throws {
        for row in rows {
            let id = try row.requiredText("item_id")
            // The server pages in C-collated item ID order. Track only the boundary.
            guard lastItem.map({ $0.utf8.lexicographicallyPrecedes(id.utf8) }) != false,
                  let isReady = row["publication_ready"].bool else { throw ClientError.invalidResponse }
            lastItem = id
            if isReady {
                let selection = try MediaSelection(row)
                try ready.append(selection)
                visit(selection)
            }
        }
    }

    private static func validateCommitment(_ page: WatchValue, readyCount: Int) throws {
        let commitment = page["selection"]
        guard readyCount > 0, page["next_cursor"] == .null,
              commitment["item_count"].integer == Int64(readyCount),
              EvidenceTarget.isDigest(commitment["digest"].string),
              commitment["window"].string?.isEmpty == false else {
            throw ClientError.invalidResponse
        }
    }

    public func summary() throws -> Summary {
        var ready = SelectionDigest()
        for item in items { try ready.append(item) }
        return ready.summary(round: round, revision: revision, contextToken: contextToken)
    }

    public func staged(using client: ChecklistClient, project: String) async throws -> Self {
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

    package func verifySelection(review: MediaReview, inspected: MediaInspection?) throws {
        guard !review.hasUnversionedOriginal else { throw MediaInspectionIssue.heldVersionMissing }
        guard inspected == review.inspection, inspected != nil, review.state == "draft",
              !review.hasContextAttention, !review.needsProjectContext,
              round.opaqueID == review.roundID.opaqueID, revision == review.roundRevision,
              contextToken.opaqueID == review.contextToken.opaqueID,
              let selected = items.first(where: { $0.id.opaqueID == review.entry.id.id.opaqueID }),
              selected.target.opaqueID == review.targetID.opaqueID, selected.revision == review.itemRevision,
              selected.basis == review.basis else { throw WatchIssue.changed }
    }

    package func action(review: MediaReview, client: ChecklistClient, inspected: MediaInspection?) throws -> OwnerAction {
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

    package func published(
        from result: OwnerResult, client: ChecklistClient, entry: InboxEntry
    ) async throws -> MediaReview? {
        guard case .committed = result else { return nil }
        return try await MediaPublicationConfirmation(item: entry.id.id, plan: self)
            .published(from: result, client: client, entry: entry)
    }
}

package struct MediaPublicationConfirmation: Codable, Equatable, Sendable {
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
    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.summary == rhs.summary && lhs.selected == rhs.selected && lhs.stagedSelection.opaqueID == rhs.stagedSelection.opaqueID
    }

    package init(item: String, plan: MediaPublication) throws {
        guard let selected = plan.items.first(where: { $0.id.opaqueID == item.opaqueID }) else { throw WatchIssue.changed }
        self.selected = Target(item: item, id: selected.target, basis: selected.basis)
        summary = try plan.summary()
        stagedSelection = plan.stagedSelection
    }

    package init(from decoder: Decoder) throws {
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

    package func retryPlan(from current: MediaPublication) throws -> MediaPublication {
        guard try current.summary() == summary else { throw WatchIssue.changed }
        var plan = current
        plan.stagedSelection = stagedSelection
        return plan
    }

    package func published(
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
