import ChecklistTransport
import Foundation

/// The active attempt's resource wait and progress preview on a ticket row (CL-734).
/// The server sends them only while an attempt holds the ticket, so an idle, queued or
/// closed row has none, and an explicit status reason is separate text the row keeps.
package struct ActiveAttemptText: Equatable, Sendable {
    package let wait: String?
    package let progress: String?

    package init?(_ value: WatchValue) {
        let wait = Self.trimmed(value["waiting_for_resource"].string)
        let preview = Self.trimmed(value["active_progress"].string)
        guard wait != nil || preview != nil else { return nil }
        let truncated = value["active_progress_truncated"].bool == true
        self.wait = wait
        self.progress = preview.map { truncated ? $0 + "…" : $0 }
    }

    /// One spoken summary; the row reads it after the status reason.
    package var accessibilityLabel: String {
        [wait.map { "Waiting for \($0)" }, progress.map { "Progress: \($0)" }]
            .compactMap { $0 }.joined(separator: ". ")
    }

    private static func trimmed(_ text: String?) -> String? {
        let value = text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return value.isEmpty ? nil : value
    }
}

extension WatchRow {
    package var activeAttempt: ActiveAttemptText? { ActiveAttemptText(value) }
}
