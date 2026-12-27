import AppKit
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

struct TriageOrchestrationControls: View {
    let group: GroupRecord
    let gateway: GroupGateway
    @State private var request: TriageNativeRequest?

    var body: some View {
        if let orchestration = TriageOrchestration(group) {
            VStack(alignment: .leading, spacing: Spacing.control) {
                heading(orchestration)
                if orchestration.binding != nil, let progress = group.value["orchestration"].text("progress") {
                    Text(progress).checklistFont(.body).textSelection(.enabled)
                }
            }
            .sheet(item: $request) { request in
                TriageOrchestrationSheet(request: request, gateway: gateway, title: group.title)
            }
        }
    }

    private func heading(_ orchestration: TriageOrchestration) -> some View {
        HStack {
            Label(orchestration.stateLabel, systemImage: "person.crop.circle")
                .checklistFont(.bodyStrong)
            if !group.archived { actions(orchestration.actions) }
        }
    }

    private func actions(_ actions: [TriageNativeAction]) -> some View {
        Menu("Orchestration") {
            ForEach(actions) { action in
                Button(action.title + "…") { request = try? TriageNativeRequest(group, action: action) }
            }
        }
        .fixedSize()
    }
}

package struct TriageOrchestrationSheet: View {
    let request: TriageNativeRequest
    let gateway: GroupGateway
    let title: String

    @Environment(\.dismiss) private var dismiss
    @State private var scope: InstallationScope?
    @State private var text = ""
    @State private var issue: String?
    @State private var running = false
    @State private var copied = false
    @State private var unavailable = false

    package init(request: TriageNativeRequest, gateway: GroupGateway, title: String) {
        (self.request, self.gateway, self.title) = (request, gateway, title)
    }

    package var body: some View {
        GroupDialog(title: request.action.title, running: running) {
            Text(title).checklistFont(.bodyStrong)
            Text("Copy this instruction into the eligible enrolled conversation. Copying starts no session or claim; that conversation performs the action in Checklist.")
                .checklistFont(.callout).foregroundStyle(.secondary)
            if !unavailable { fields }
            if let issue { Text(issue).foregroundStyle(.secondary) }
            if unavailable { Text("Orchestration instructions unavailable").foregroundStyle(.secondary) }
            controls
        }
        .task {
            do { scope = try await gateway.client.currentProjectScope(request.id.project) }
            catch { issue = GroupOperationError.message(error) }
        }
    }

    private var fields: some View {
        TextField(request.action.requiresReason ? "Reason" : "Progress (optional)", text: $text, axis: .vertical)
            .lineLimit(2...5).textFieldStyle(.roundedBorder)
            .disabled(running)
            .onChange(of: text) { _, _ in copied = false }
    }

    private var controls: some View {
        HStack {
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
            Spacer()
            if !unavailable { copyButton }
        }
        .disabled(running)
    }

    private var copyButton: some View {
        CommitButton(
            copied ? "Copied" : "Copy instruction",
            key: "triage-copy-instruction",
            style: (true, false, scope != nil && !copied && (try? request.arguments(text)) != nil)
        ) { Task { await copy() } }
    }

    private func copy() async {
        guard let scope, !running else { return }
        running = true
        issue = nil
        defer { running = false }
        do {
            guard let instruction = try await request.prepare(using: gateway, scope: scope, text: text) else {
                unavailable = true
                return
            }
            try Task.checkCancellation()
            NSPasteboard.general.clearContents()
            copied = NSPasteboard.general.setString(instruction, forType: .string)
            if !copied { issue = "The instruction could not be copied." }
        } catch is CancellationError {
            return
        } catch { issue = GroupOperationError.message(error) }
    }
}
