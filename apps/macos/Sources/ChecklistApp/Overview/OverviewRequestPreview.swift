import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

struct OverviewRequestPreview: View {
    let request: WatchID
    let scope: DashboardScope
    let openNeedsYou: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var detail: WatchLoad<OverviewRequestDetail> = .loading
    @State private var refreshID = UUID()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            content.frame(maxWidth: .infinity, alignment: .topLeading)
            Divider()
            HStack {
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Open Needs You", action: needsYou)
            }
        }
        .padding(Spacing.page)
        .frame(minWidth: 400, idealWidth: 480)
        .task(id: refreshID) { await load() }
    }

    @ViewBuilder private var content: some View {
        switch detail {
        case .loading: ProgressView("Loading request…")
        case .failed(let issue): DashboardReadFailure(issue: issue, retry: { refreshID = UUID() })
        case .loaded(let request): overview(request)
        }
    }

    private func overview(_ request: OverviewRequestDetail) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(request.title).checklistFont(.title).accessibilityAddTraits(.isHeader)
            if let instructions = request.instructions {
                Text(instructions).checklistFont(.body).textSelection(.enabled)
            }
            if let state = request.status {
                Text(dashboardLabel(state)).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    private func load() async {
        do {
            let query = ProjectionQuery(["v1", "projects", request.project, "requests", request.id],
                                        projectID: request.project, reusable: false)
            let response = try await scope.read(query).decode(WatchValue.self)
            try Task.checkCancellation()
            detail = .loaded(try OverviewRequestDetail(response, matching: request))
        } catch {
            if !Task.isCancelled { detail = .failed(WatchIssue(error)) }
        }
    }

    private func needsYou() {
        dismiss()
        openNeedsYou()
    }
}

package struct OverviewRequestDetail {
    package let title: String
    package let instructions: String?
    package let status: String?

    package init(_ response: WatchValue, matching target: WatchID) throws {
        let row = response["request"] == .null ? response : response["request"]
        guard WatchRow(row)?.id == target else { throw WatchIssue.changed }
        title = row.text("title") ?? "Owner request"
        instructions = row.text("instructions", "body", "description") ?? row["spec"].text("explanation") ??
            row.text("explanation")
        status = row.text("state", "status")
    }
}

