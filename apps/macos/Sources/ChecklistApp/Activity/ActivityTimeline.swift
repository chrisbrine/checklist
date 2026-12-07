import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct ActivityTimeline: View {
    let page: ActivityPage
    let search: String
    let projects: [WatchRow]
    let previous: (() -> Void)?
    let next: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            counts
            if page.recordHistoryOnly {
                Text("Project record history · oldest first. Search filters this page.")
                    .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            if rows.isEmpty {
                Text("No matching activity").foregroundStyle(Color.checklistSecondaryText)
            }
            ScrollView {
                LazyVStack(alignment: .leading, spacing: .zero) {
                    ForEach(rows, content: eventRow)
                }
            }
        }
    }

    private var rows: [WatchRow] { page.visibleEvents(matching: search) }

    private var counts: some View {
        HStack {
            Text(countText)
                .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            Spacer()
            DashboardPagination(previous: previous, next: next)
        }
    }

    private var countText: String {
        if let total = page.total { return "\(rows.count.formatted()) shown · \(total.formatted()) matching" }
        return "\(rows.count.formatted()) shown on this page"
    }

    private func eventRow(_ row: WatchRow) -> some View {
        let projectName = projects.first { $0.id.project.opaqueID == row.id.project.opaqueID }?.title
        return ActivityEventRow(row: row, projectName: projectName ?? row.id.project)
    }
}

private struct ActivityEventRow: View {
    let row: WatchRow
    let projectName: String

    var body: some View {
        HStack(alignment: .top, spacing: Spacing.control) {
            Circle().fill(Color.checklistAccentText).frame(width: 5, height: 5).padding(.top, Spacing.compact)
                .accessibilityHidden(true)
            details
            Spacer(minLength: .zero)
        }
        .padding(.vertical, Spacing.control)
        Divider()
    }

    private var details: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(dashboardLabel(row.value.text("type", "kind") ?? "Change")).checklistFont(.bodyStrong)
            context
            if let reason = row.value["data"].text("reason")?.trimmingCharacters(in: .whitespacesAndNewlines),
               !reason.isEmpty {
                Text(reason).checklistFont(.callout).textSelection(.enabled)
            }
        }
    }

    private var context: some View {
        HStack(spacing: Spacing.tight) {
            Text(projectName)
            if let occurred = dashboardDate(row.value.text("occurred_at", "created_at")) {
                Text("·")
                Text(occurred, style: .relative)
            }
        }
        .checklistFont(.caption)
        .foregroundStyle(Color.checklistSecondaryText)
    }
}
