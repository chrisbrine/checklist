import ChecklistTransport
import SwiftUI
public struct MediaSelectedReview: View {
    private let entry: InboxEntry?
    private let client: ChecklistClient
    private let changed: () -> Void
    private let preferredDisposition: String
    public init(item: WatchValue, round: WatchValue, client: ChecklistClient,
                preferredDisposition: String = "", changed: @escaping () -> Void) {
        let layout = round["type_revision"]["schema"]["layout"]
        let ready = item["publication_ready"].bool ?? item["target"]["publication_ready"].bool ?? false
        entry = try? InboxEntry(.object([
            "id": item["id"], "project_id": round["project_id"], "project_name": .string("Media"),
            "title": .string(item["target"].text("title") ?? "Review item"), "kind": .string("media"),
            "status": .string("open"), "target_id": item["target"]["id"], "round_id": round["id"],
            "round_state": round["state"], "review_in_draft": layout["review_in_draft"], "publication_ready": .boolean(ready)
        ]))
        self.client = client
        self.changed = changed
        self.preferredDisposition = preferredDisposition
    }
    public var body: some View {
        if let entry {
            OwnerMediaView(entry: entry, client: client, didSend: changed, preferredDisposition: preferredDisposition)
                .id(entry.record["target_id"].string.opaqueID)
        }
    }
}
public struct MediaRetainedInspection: View {
    private let originals: [MediaOriginal]?
    private let client: ChecklistClient
    @State private var inspected = Set<MediaOriginal>()
    public init(item: WatchValue, client: ChecklistClient) {
        self.client = client
        originals = try? Self.originals(for: item)
    }
    package static func playbackOriginals(for item: WatchValue) throws -> [MediaPlaybackOriginal] {
        try originals(for: item).filter(\.canInspect).map(MediaPlaybackOriginal.init)
    }
    private static func originals(for item: WatchValue) throws -> [MediaOriginal] {
        let scope = try MediaOriginal.Target(project: item.requiredText("project_id").opaqueID,
            round: item.requiredText("round_id").opaqueID, item: item.requiredText("id").opaqueID,
            target: item["target"].requiredText("id").opaqueID)
        return try MediaReview.originals(for: item, scope: scope)
    }
    public var body: some View {
        if let originals {
            OwnerInspectionView(targets: originals.filter(\.canInspect), client: client, inspected: $inspected)
                .id(originals)
            if originals.contains(where: { !$0.canInspect }) {
                Text(ownerIssue(MediaInspectionIssue.heldVersionMissing)).foregroundStyle(.secondary)
            }
        } else {
            Text("The original references could not be verified.").foregroundStyle(.secondary)
        }
    }
}

package struct MediaPlaybackOriginal: Hashable, Identifiable, Sendable {
    private let original: MediaOriginal

    fileprivate init(_ original: MediaOriginal) { self.original = original }

    package var id: Self { self }
    package var name: String { original.name }

    package func read(using client: ChecklistClient) async throws -> EvidenceFile {
        try await original.readOriginal(using: client)
    }
}
@ViewBuilder func mediaContextFacts(_ kind: MediaContextConfirmation.Action, review: MediaReview) -> some View {
    switch kind {
    case .approve:
        Text("Project context approval required").font(.headline)
        facts(review.round["project_context_approval"], fields: ["id", "project_revision", "sha256", "summary", "body"])
    case .reconcile:
        Text("Review context changes").font(.headline)
        ForEach(Array(review.round["attention"].array.enumerated()), id: \.offset) { _, change in
            facts(change, fields: ["id", "reason", "source_id", "proposed_type_revision_id"])
        }
        ForEach(Array(review.round["attention_sources"].array.enumerated()), id: \.offset) { _, source in
            facts(source, fields: ["id", "revision", "kind", "title", "summary", "body"])
        }
    }
}
