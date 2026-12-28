import ChecklistStyle
import ChecklistTransport
import SwiftUI

package enum MediaRetainedInspection {
    nonisolated package static func originals(for item: WatchValue) throws -> [MediaOriginal] {
        let scope = try MediaOriginal.Target(project: item.requiredText("project_id").opaqueID,
            round: item.requiredText("round_id").opaqueID, item: item.requiredText("id").opaqueID,
            target: item["target"].requiredText("id").opaqueID)
        return try MediaReview.originals(for: item, scope: scope)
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
