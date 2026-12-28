import ChecklistOwner
import ChecklistStyle
import ChecklistWatchCore
import SwiftUI

struct OverviewProjectCards: View {
    let projects: [WatchRow]
    let counts: DashboardWorkspacePage?
    let open: (WatchID?) -> Void
    var showAll: (() -> Void)?

    var body: some View {
        section("Projects") {
            if visibleProjects.isEmpty {
                Text("No projects").foregroundStyle(Color.checklistSecondaryText)
            }
            cardGrid
            if counts?.next != nil, let showAll {
                Button("Show all projects", action: showAll).buttonStyle(.link)
            }
        }
    }

    var visibleProjects: [WatchRow] {
        guard let counts else { return projects }
        // The server ranks the page. Only the current roster supplies cards and open targets.
        let permitted = Dictionary(projects.lazy.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        return counts.rows.compactMap { permitted[$0.id] }
    }

    private var cardGrid: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 174), spacing: Spacing.small)], spacing: Spacing.small) {
            ForEach(visibleProjects) { project in
                Button { open(project.id) } label: { card(project) }.buttonStyle(.plain)
            }
        }
    }

    private func card(_ project: WatchRow) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Label(project.title, systemImage: "folder").checklistFont(.bodyStrong).lineLimit(2)
            if let count = counts?.rows.first(where: { $0.id == project.id })?.value["ticket_count"].integer {
                Text("\(count.formatted()) tickets").checklistFont(.caption)
                    .foregroundStyle(Color.checklistSecondaryText)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard(padding: Spacing.control)
        .contentShape(Rectangle())
    }
}

struct OverviewSummaryLinks {
    let openTicket: (WatchID) -> Void
    let openAll: () -> Void
    let openNeedsYou: () -> Void
    let openRequest: (WatchID) -> Void
}

struct OverviewSummarySections: View {
    let summary: OverviewSummary
    let exactAttention: Bool
    let links: OverviewSummaryLinks
    let searchPage: DashboardPagination?

    var body: some View {
        requestSection
        if !exactAttention { ticketPreview }
        if let searchPage { searchPage }
    }

    private var requestSection: some View {
        section("Owner requests · \(summary.requestCount.formatted())") {
            if summary.requestCount == 0 {
                Text("No open requests").foregroundStyle(Color.checklistSecondaryText)
            }
            ForEach(summary.requests, content: requestRow)
            if summary.requestCount > 0 {
                Button("Open Needs You", action: links.openNeedsYou).buttonStyle(.link)
            }
        }
    }

    private func requestRow(_ row: WatchRow) -> some View {
        Button { links.openRequest(row.id) } label: {
            Label {
                requestLabel(row)
            } icon: {
                Image(systemName: "bubble.left.and.bubble.right").foregroundStyle(Color.checklistAccentText)
            }
        }
        .buttonStyle(.plain)
    }

    private func requestLabel(_ row: WatchRow) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(row.title).checklistFont(.bodyStrong)
            let context = [row.value.text("project_name"), row.value.text("task_key")].compactMap { $0 }
            if !context.isEmpty {
                Text(context.joined(separator: " · ")).checklistFont(.caption)
                    .foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    private var ticketPreview: some View {
        section("Tickets · \(summary.tickets.matched.formatted())") {
            ForEach(statusOrder, id: \.self) { status in
                OverviewTicketStatusGroup(name: status, rows: summary.tickets.tasks.filter { $0.status == status },
                                          open: links.openTicket)
            }
            if summary.tickets.tasks.isEmpty {
                Text("No tickets in this view").foregroundStyle(Color.checklistSecondaryText)
            }
            if searchPage == nil, summary.tickets.next != nil {
                Button("Browse tickets", action: links.openAll).buttonStyle(.link)
            }
        }
    }

    private var statusOrder: [String] {
        var seen = Set<String>()
        return summary.tickets.tasks.map(\.status).filter { seen.insert($0).inserted }
    }
}

private struct OverviewTicketStatusGroup: View {
    let name: String
    let rows: [WatchRow]
    let open: (WatchID) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(name).checklistFont(.captionStrong).foregroundStyle(Color.checklistSecondaryText)
            ForEach(rows) { OverviewTicketLink(row: $0, open: open) }
        }
    }
}

struct OverviewTicketLink: View {
    let row: WatchRow
    let open: (WatchID) -> Void

    var body: some View {
        Button { open(row.id) } label: {
            HStack(spacing: Spacing.small) {
                title
                Spacer(minLength: Spacing.small)
                StatusPill(name: row.status, category: row.category)
            }
            .padding(.vertical, Spacing.tight)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private var title: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(row.title).checklistFont(.bodyStrong)
            if let key = row.value.text("key") {
                Text(key).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }
}
