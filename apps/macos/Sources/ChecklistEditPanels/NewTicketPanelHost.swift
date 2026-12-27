import ChecklistCapture
import ChecklistOwner
import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import Foundation
import Observation
import SwiftUI

/// Loads authorized `CaptureProject` records for the native New Ticket sheet (rows 31-36).
/// Pure read on appear — signs nothing, emits zero command admissions.
@MainActor @Observable
package final class NewTicketPanelModel {
    package let client: ChecklistClient
    package let initialProject: String
    package let initialEpic: String?
    package let droppedFiles: [URL]
    package let draftID: String?

    private(set) var projects: [CaptureProject] = []
    package private(set) var hasLoaded = false
    package private(set) var loading = false
    package private(set) var issue: String?

    package init(
        client: ChecklistClient,
        project: TicketID,
        epic: TicketID? = nil,
        droppedFiles: [URL] = [],
        draftID: String? = nil
    ) {
        self.client = client
        self.initialProject = project.rawValue
        self.initialEpic = epic?.rawValue
        self.droppedFiles = droppedFiles
        self.draftID = draftID
    }

    package var projectIDs: [String] { projects.map(\.id) }

    var presentation: CapturePresentation {
        let inputs = droppedFiles.isEmpty ? [] : [CaptureInput(files: droppedFiles)]
        return CapturePresentation(
            initialProject: initialProject,
            initialEpic: initialEpic,
            inputs: inputs,
            draftID: draftID
        )
    }

    package func load() async {
        guard !loading else { return }
        loading = true
        issue = nil
        defer {
            loading = false
            hasLoaded = true
        }
        do {
            let value = try await client.ownerRead(["v1", "projects"])
            let rows = try value.requireArray("projects")
            projects = rows.compactMap(Self.parseProject)
        } catch {
            issue = WatchIssue(error).title
        }
    }

    private static func parseProject(_ row: WatchValue) -> CaptureProject? {
        guard let id = row["id"].string, !id.isEmpty else { return nil }
        let title = TicketPanelText.plain(row.text("name", "key") ?? id)
        return CaptureProject(
            id: id,
            title: title,
            archived: row["archived"].bool == true,
            captureDefaults: row["capture_defaults"]
        )
    }
}

/// Hosts the native `TicketCaptureView` for `new_ticket` intents with shared `StripGuard` protection on `.page` entry.
package struct NewTicketPanelHost: View {
    @State private var model: NewTicketPanelModel
    let entry: CommitEntry
    let onOpenTicket: (WatchID) -> Void
    let close: () -> Void

    package init(
        model: NewTicketPanelModel,
        entry: CommitEntry = .page,
        onOpenTicket: @escaping (WatchID) -> Void = { _ in },
        close: @escaping () -> Void
    ) {
        _model = State(initialValue: model)
        self.entry = entry
        self.onOpenTicket = onOpenTicket
        self.close = close
    }

    package var body: some View {
        hostContent
            .pageStripGuard(entry: entry, scrolls: true)
            .task { await model.load() }
    }

    @ViewBuilder
    private var hostContent: some View {
        if !model.hasLoaded || (model.loading && model.projects.isEmpty) {
            loadingPlaceholder
        } else if let issue = model.issue, model.projects.isEmpty {
            errorPlaceholder(issue)
        } else {
            TicketCaptureView(
                client: model.client,
                projects: model.projects,
                presentation: model.presentation,
                open: onOpenTicket,
                close: close
            )
        }
    }

    private var loadingPlaceholder: some View {
        EditPanelShell(key: "", title: "New ticket", entry: entry, close: close) {
            ProgressView("Loading projects…").controlSize(.small)
        }
    }

    private func errorPlaceholder(_ issue: String) -> some View {
        EditPanelShell(key: "", title: "New ticket", entry: entry, close: close) {
            errorContent(issue)
        }
    }

    private func errorContent(_ issue: String) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(verbatim: issue).checklistFont(.callout).foregroundStyle(.orange)
            Button("Retry", action: retryLoad)
        }
    }

    private func retryLoad() { Task { await model.load() } }
}
