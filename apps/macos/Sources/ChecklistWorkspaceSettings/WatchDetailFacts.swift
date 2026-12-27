import ChecklistEvidence
import ChecklistStyle
import ChecklistTransport
import SwiftUI

/// Row-list `facts` overload moved from `ChecklistApp/Tickets/WatchDetailView.swift`
/// so `ProjectInfoView` and `WatchDetailView` share one implementation via `@_exported import`.
@MainActor @ViewBuilder
package func facts(_ title: String, rows: [WatchValue], fields: [String]) -> some View {
    if !rows.isEmpty {
        section(title) {
            ForEach(Array(rows.enumerated()), id: \.offset) { _, value in facts(value, fields: fields) }
        }
    }
}
