import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct OverviewInsightsSections: View {
    let groups: OverviewGroups
    let openTicket: (WatchID) -> Void
    let focus: (OverviewGroup) -> Void
    let clearDigest: () -> Void
    let projectName: (String) -> String?

    var body: some View {
        OverviewWorkingNow(groups: groups, openTicket: openTicket, focus: focus)
        ForEach(OverviewGroup.allCases.filter { $0 != .projectCounts }) { group in
            if let page = groups.pages[group] {
                OverviewGroupSection(group: group, page: page, openTicket: openTicket,
                                     action: action(group, page: page), projectName: projectName)
            } else {
                section(group.title) {
                    Text(group.emptyMessage).foregroundStyle(Color.checklistSecondaryText)
                }
            }
        }
    }

    private func action(_ group: OverviewGroup, page: DashboardWorkspacePage) -> OverviewGroupAction? {
        guard page.total > 0 else { return nil }
        if group == .completion, page.next == nil, page.rows.count == page.total {
            return .init(title: "Clear", run: clearDigest)
        }
        if group == .recentReviews, page.next == nil { return nil }
        return .init(title: "Show all", run: { focus(group) })
    }
}

private struct OverviewWorkingNow: View {
    let groups: OverviewGroups
    let openTicket: (WatchID) -> Void
    let focus: (OverviewGroup) -> Void

    var body: some View {
        section("Working now") {
            if rows.isEmpty {
                Text("No work to show")
                    .foregroundStyle(Color.checklistSecondaryText)
            } else {
                workerStrip
            }
        }
    }

    private var workerStrip: some View {
        ScrollView(.horizontal) {
            HStack(spacing: Spacing.small) {
                ForEach(rows, content: workCard)
                ForEach(OverviewGroup.work, content: more)
            }
        }
    }

    private var rows: [WatchRow] {
        var seen = Set<WatchID>()
        return OverviewGroup.work.flatMap { groups.pages[$0]?.rows ?? [] }
            .filter { !$0.value["active_work"].fields.isEmpty && seen.insert($0.id).inserted }
    }

    private func workCard(_ row: WatchRow) -> some View {
        Button { openTicket(row.id) } label: {
            VStack(alignment: .leading, spacing: Spacing.tight) {
                Text(row.title).checklistFont(.bodyStrong).lineLimit(2)
                OverviewWorkDescription(row: row)
            }
            .frame(width: 174, alignment: .leading)
            .checklistCard(padding: Spacing.control)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    @ViewBuilder private func more(_ group: OverviewGroup) -> some View {
        if let page = groups.pages[group], page.next != nil {
            Button(group.title) { focus(group) }.buttonStyle(.link)
        }
    }
}

struct OverviewGroupSection: View {
    let group: OverviewGroup
    let page: DashboardWorkspacePage
    let openTicket: (WatchID) -> Void
    let action: OverviewGroupAction?
    let projectName: (String) -> String?

    var body: some View {
        section("\(group.title) · \(page.total.formatted())") {
            OverviewGroupRows(group: group, rows: page.rows, openTicket: openTicket, projectName: projectName)
            if let action {
                Button(action.title, action: action.run).buttonStyle(.link)
                    .accessibilityLabel("\(action.title) \(group.title)")
            }
        }
    }
}

struct OverviewGroupAction {
    let title: String
    let run: () -> Void
}

struct OverviewGroupRows: View {
    let group: OverviewGroup
    let rows: [WatchRow]
    let openTicket: (WatchID) -> Void
    let projectName: (String) -> String?

    var body: some View {
        if rows.isEmpty {
            Text(group.emptyMessage).foregroundStyle(Color.checklistSecondaryText)
        }
        if group == .recentReviews {
            ForEach(reviewsByProject, id: \.first?.id) { projectReviews($0) }
        } else {
            ForEach(rows, content: groupedTicket)
        }
    }

    private var reviewsByProject: [[WatchRow]] {
        let byProject = Dictionary(grouping: rows, by: { $0.id.project.opaqueID })
        var seen = Set<OpaqueID>()
        return rows.compactMap {
            let project = $0.id.project.opaqueID
            return seen.insert(project).inserted ? byProject[project] : nil
        }
    }

    private func projectReviews(_ rows: [WatchRow]) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            if let project = rows.first.flatMap({ projectName($0.id.project) }) {
                Text(project).checklistFont(.captionStrong).foregroundStyle(Color.checklistSecondaryText)
            }
            ForEach(rows) { OverviewReviewLink(row: $0, openTicket: openTicket) }
        }
        .checklistCard(padding: Spacing.control)
    }

    private func groupedTicket(_ row: WatchRow) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            OverviewTicketLink(row: row, open: openTicket)
            if !row.value["active_work"].fields.isEmpty { OverviewWorkDescription(row: row) }
            if group == .completion, let completed = dashboardDate(row.value.text("completed_at", "closed_at")) {
                Text(completed, style: .relative)
                    .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }
}

private struct OverviewReviewLink: View {
    let row: WatchRow
    let openTicket: (WatchID) -> Void

    var body: some View {
        HStack(spacing: Spacing.small) {
            StatusPill(name: dashboardLabel(row.value.text("verdict") ?? "Review"), category: category)
            VStack(alignment: .leading, spacing: Spacing.tight) {
                Text(row.value.text("task_title", "task_key") ?? "Ticket").checklistFont(.bodyStrong)
                reviewer
            }
            Spacer(minLength: Spacing.small)
            if let task = row.value.text("task_id") {
                Button("Open") { openTicket(WatchID(row.id.project, task)) }.buttonStyle(.link)
            }
        }
    }

    private var category: String { row.value["verdict"].string == "pass" ? "done" : "review" }

    private var reviewer: some View {
        HStack(spacing: Spacing.small) {
            Text(row.value.text("reviewer", "actor") ?? "Reviewer")
            if let time = dashboardDate(row.value.text("created_at")) {
                Text(time, style: .relative)
            }
        }
        .checklistFont(.caption)
        .foregroundStyle(Color.checklistSecondaryText)
    }
}

private struct OverviewWorkDescription: View {
    let row: WatchRow

    var body: some View {
        label.checklistFont(.caption)
            .foregroundStyle(needsRecovery ? Color.orange : Color.checklistSecondaryText)
    }

    private var label: Text {
        guard !needsRecovery, wait == nil, let checkpoint = dashboardDate(work.text("last_checkpoint"))
        else { return Text(text) }
        return Text("\(text) · checkpoint \(Text(checkpoint, style: .relative))")
    }

    private var work: WatchValue { row.value["active_work"] }
    private var agent: String {
        if work["session_state"].string == "owner" { return "You" }
        return work.text("session_label") ?? work.text("provider").map(dashboardLabel) ?? "Agent"
    }
    private var needsRecovery: Bool {
        ["ended", "revoked", "unknown"].contains(work["session_state"].string ?? "")
    }
    private var wait: String? { work.text("waiting_for_resource") }

    private var text: String {
        if needsRecovery { return "\(agent) · recovery needed" }
        let phase = work["phase"].string == "review" ? "review" : "implementation"
        if let wait { return "\(agent) · \(phase) · waiting for \(wait)" }
        if dashboardDate(work.text("last_checkpoint")) == nil {
            return "\(agent) · \(phase) · no checkpoint recorded"
        }
        return "\(agent) · \(phase)"
    }
}
