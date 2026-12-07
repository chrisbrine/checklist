import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct StatusRetirementSheet: View {
    let status: ProjectTaxonomyRow
    let replacements: [ProjectTaxonomyRow]
    let access: ProjectPanelAccess
    @Environment(\.dismiss) private var dismiss
    @State private var preview: StatusRetirement?
    @State private var issue: String?
    @State private var replacement = ""

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            heading("Retire " + status.name)
            if let preview {
                summary(preview)
                actions(preview)
            } else if let issue {
                Text(issue).foregroundStyle(.secondary)
                Button("Retry", action: retry)
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
            } else {
                ProgressView("Loading affected tickets…")
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
            }
        }
        .padding(Spacing.page)
        .frame(width: 520)
        .task { await load() }
    }

    private func summary(_ preview: StatusRetirement) -> some View {
        Group {
            Text("\(preview.tickets.count) visible affected tickets")
                .checklistFont(.bodyStrong)
            if !preview.tickets.isEmpty {
                affectedTickets(preview.tickets)
                ProjectStringPicker(title: "Replacement", value: $replacement, options: replacementOptions)
            }
        }
    }

    private func affectedTickets(_ tickets: [StatusRetirementTicket]) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.row) {
                ForEach(tickets) { ticket in LabeledContent(ticket.key, value: ticket.title) }
            }
        }
        .frame(maxHeight: 280)
    }

    private func retry() { Task { await load() } }

    private var replacementOptions: [(String, String)] {
        [("Choose a status", "")] + replacements.map { ($0.name, $0.recordID) }
    }

    private func actions(_ preview: StatusRetirement) -> some View {
        HStack {
            Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
            Spacer()
            Button("Retire status", role: .destructive) { submit(preview) }
                .disabled(!access.writable || (!preview.tickets.isEmpty && replacement.isEmpty))
        }
    }

    private func load() async {
        guard let client = access.client else { issue = "Connect to load affected tickets."; return }
        do {
            let channel = try await access.operation.channel(for: client)
            preview = try await StatusRetirement.load(status, over: channel)
            issue = nil
        } catch {
            if !Task.isCancelled { issue = WatchIssue(error).title }
        }
    }

    private func submit(_ preview: StatusRetirement) {
        guard access.writable, let client = access.client else { return }
        let target = replacements.first { $0.recordID.opaqueID == replacement.opaqueID }
        access.operation.run(client, start: { channel in
            try await ProjectStep.send(preview.command(target: target, over: channel), through: channel)
        }, finished: access.complete)
        dismiss()
    }
}
