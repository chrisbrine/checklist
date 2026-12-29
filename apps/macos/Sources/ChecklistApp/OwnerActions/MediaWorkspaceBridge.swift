import ChecklistTransport
import Foundation

package enum MediaRetainedInspection {
    nonisolated package static func originals(for item: WatchValue) throws -> [MediaOriginal] {
        let scope = try MediaOriginal.Target(project: item.requiredText("project_id").opaqueID,
            round: item.requiredText("round_id").opaqueID, item: item.requiredText("id").opaqueID,
            target: item["target"].requiredText("id").opaqueID)
        return try MediaReview.originals(for: item, scope: scope)
    }
}
