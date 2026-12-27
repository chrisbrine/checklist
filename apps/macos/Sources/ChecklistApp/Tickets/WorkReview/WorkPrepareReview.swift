import AppKit
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

package struct WorkPrepareReview: View {
    let read: WorkReviewRead
    let request: WorkReviewRequest
    let onClose: (() -> Void)?
    @Environment(\.dismiss) private var dismiss

    package init(read: WorkReviewRead, request: WorkReviewRequest, onClose: (() -> Void)? = nil) {
        self.read = read
        self.request = request
        self.onClose = onClose
    }
    @State private var scope: InstallationScope?
    @State private var providers: [String] = []
    @State private var provider: String?
    @State private var preparation: WorkReviewPreparation?
    @State private var issue: String?
    @State private var copied = false
    @State private var visible = true
    @State private var loadingProviders = true
    @State private var preparing = false
    @State private var copying = false

    private var current: WorkReviewPreparation? {
        preparation.flatMap { $0.provider == provider ? $0 : nil }
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Prepare independent review").checklistFont(.title)
            LabeledContent("Gate", value: request.label)
            LabeledContent("Submission", value: request.manifest.rawValue).textSelection(.enabled)
            reviewerPicker
            if let issue { Text(issue).foregroundStyle(.secondary).checklistFont(.caption) }
            if let current { instructionPreview(current) }
            if loadingProviders || preparing || copying { ProgressView().controlSize(.small) }
            actions
        }
        .padding(Spacing.page).frame(width: 600)
        .task { await loadProviders() }
        .task(id: provider) { if let provider { await prepare(provider) } }
        .onDisappear { visible = false }
    }

    @ViewBuilder private var reviewerPicker: some View {
        if !providers.isEmpty && issue != unavailable {
            Picker("Reviewer provider", selection: $provider) {
                ForEach(providers, id: \.self) { value in
                    Text(WorkReviewPreparation.providerTitle(value)).tag(Optional(value))
                }
            }.pickerStyle(.segmented).disabled(copying)
        }
    }

    private func instructionPreview(_ result: WorkReviewPreparation) -> some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            WorkReviewAppliedRequirements(title: "Review requirements preview", snapshot: result.contract["review_requirements"])
            ScrollView {
                Text(result.instruction).checklistFont(.code).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 220)
            Text("Paste into a fresh, independent conversation. Copying starts no session or claim; the reviewer connects and claims this gate.")
                .foregroundStyle(.secondary).checklistFont(.caption)
        }
    }

    private var actions: some View {
        HStack {
            Button("Close") { if let onClose { onClose() } else { dismiss() } }.keyboardShortcut(.cancelAction)
            Spacer()
            if current != nil {
                CommitButton(copied ? "Copied" : "Copy instruction", key: "copy-review-instruction",
                             style: (true, false, !preparing && !copying), action: copy)
            } else if let provider, !preparing, issue != nil, issue != unavailable {
                Button("Retry preparation") { retry(provider) }
            }
        }
    }

    private var unavailable: String { "Review preparation is unavailable." }

    private func retry(_ selected: String) { Task { await prepare(selected) } }

    private func loadProviders() async {
        defer { loadingProviders = false }
        do {
            let scope = try await read.client.currentProjectScope(read.ticket.project)
            let allowed = try await read.preparationProviders(for: request)
            guard try await read.client.currentProjectScope(read.ticket.project) == scope else { throw ClientError.stale }
            guard visible, !Task.isCancelled else { return }
            self.scope = scope
            providers = allowed
            provider = allowed.first
            if allowed.isEmpty { issue = "No eligible reviewer provider is configured for this gate." }
        } catch let error as ClientError where error.isUnavailableProjection {
            if visible, !Task.isCancelled { issue = unavailable }
        } catch { if !Task.isCancelled { issue = workIssue(error) } }
    }

    private func prepare(_ selected: String) async {
        guard let scope, provider == selected, visible, !Task.isCancelled else { return }
        preparation = nil
        issue = nil
        copied = false
        preparing = true
        defer { if provider == selected && !Task.isCancelled { preparing = false } }
        do {
            let result = try await read.prepareReview(request, provider: selected, scope: scope)
            guard provider == selected, visible, !Task.isCancelled else { return }
            preparation = result
            if result == nil { issue = unavailable }
        } catch {
            if provider == selected, visible, !Task.isCancelled { issue = workIssue(error) }
        }
    }

    private func copy() { Task { await copyValidatedInstruction() } }

    private func copyValidatedInstruction() async {
        guard let scope, let shown = current, !copying else { return }
        copying = true
        copied = false
        defer { copying = false }
        do {
            let latest = try await read.prepareReview(request, provider: shown.provider, scope: scope)
            guard visible, provider == shown.provider else { return }
            preparation = latest
            guard latest == shown else {
                issue = latest == nil ? unavailable : "The review contract changed. Check the refreshed instruction before copying."
                return
            }
            NSPasteboard.general.clearContents()
            copied = NSPasteboard.general.setString(shown.instruction, forType: .string)
            issue = nil
        } catch {
            if visible { preparation = nil; issue = workIssue(error) }
        }
    }
}
