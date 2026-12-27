import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import Foundation
import SwiftUI

/// A bulk Triage apply refused because selected rows changed membership after the preview.
package struct TicketBulkMembershipConflict: Error, Equatable, Sendable {
    package let keys: [String]

    /// Read `MEMBERSHIP_CONFLICT` rows from a rejected `BULK_CONFLICT` command result.
    package init?(rejection body: Data) {
        guard let reply = try? JSONDecoder().decode(WatchValue.self, from: body),
              reply["error"]["code"].string == "BULK_CONFLICT" else { return nil }
        let changed = reply["error"]["details"]["rows"].array.filter { $0["code"].string == "MEMBERSHIP_CONFLICT" }
        guard !changed.isEmpty else { return nil }
        keys = changed.map { $0.text("key", "task_id") ?? "A selected ticket" }
    }

    package var detail: String {
        let shown = keys.prefix(5).joined(separator: ", ")
        let more = keys.count > 5 ? " and \(keys.count - 5) more" : ""
        return "Triage membership changed for \(shown)\(more). Nothing was changed. "
            + "Preview again to see which tickets are eligible now."
    }
}

/// The sheet's message for a failed bulk apply, Undo or recovery.
package func bulkFailureMessage(_ error: Error, isReadiness: Bool = false) -> String {
    if isReadiness, case ClientError.refused(_, "INVALID_INPUT") = error {
        return "This server cannot do that for several tickets yet."
    }
    if case ClientError.refused(_, "BULK_CONFLICT") = error {
        return "The tickets changed after preview. Preview again to see which changes are still eligible."
    }
    if case ClientError.refused(_, "UNDO_UNAVAILABLE") = error {
        return "The original command receipt is no longer available for Undo."
    }
    return WatchIssue(error).title
}

/// A preview the sheet can apply, with the plan that produced it.
struct TicketBulkConfirmation {
    let plan: TicketBulkPlan
    let preview: TicketBulkPreview
}

struct TicketBulkConflictNotice: View {
    let conflict: TicketBulkMembershipConflict
    let previewAgain: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            Text("The selection changed after the preview").checklistFont(.bodyStrong).foregroundStyle(.orange)
            Text(conflict.detail).foregroundStyle(.secondary)
            CommitButton("Preview again", key: "bulk-preview-again", style: (false, false, true), action: previewAgain)
        }
    }
}
