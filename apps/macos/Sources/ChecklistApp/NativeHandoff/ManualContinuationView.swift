import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct ManualContinuationView: View {
    let target: NativeTicketTarget
    let client: ChecklistClient
    let selected: @MainActor () -> WatchValue?

    @State private var provider: ContinuationProvider = .codex
    @State private var instruction: String?
    @State private var busy = false
    @State private var visible = false
    @State private var issue: String?
    @State private var notice: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.row) {
            Text("Continue in another conversation").checklistFont(.captionStrong)
            Picker("Provider", selection: $provider) {
                ForEach(ContinuationProvider.allCases) { provider in Text(provider.title).tag(provider) }
            }.disabled(busy)
            if let instruction { prepared(instruction) }
            else { prepareButton }
            if let issue { Text(issue).checklistFont(.caption).foregroundStyle(.secondary) }
            if let notice { Text(notice).checklistFont(.caption).foregroundStyle(.secondary) }
        }
        .checklistCard(padding: Spacing.control)
        .onAppear { visible = true }
        .onDisappear { visible = false }
    }

    private func prepared(_ instruction: String) -> some View {
        VStack(alignment: .leading, spacing: Spacing.row) {
            Text("Paste this instruction into a conversation that has Checklist access. Copying or opening the app starts no session or claim and leaves the instruction here.")
                .checklistFont(.callout)
            ScrollView {
                Text(instruction).textSelection(.enabled).checklistFont(.codeCallout)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 155)
            instructionButtons
        }
    }

    private var prepareButton: some View {
        Button("Prepare instruction") { Task { await prepare() } }.disabled(busy)
    }

    private var instructionButtons: some View {
        HStack {
            Button("Copy instruction") { Task { await useInstruction(copy: true) } }
            Button("Open \(provider.title) app") { Task { await useInstruction(copy: false) } }
        }.disabled(busy)
    }

    private func prepare() async {
        await perform {
            try await revalidate()
            instruction = try target.instruction(origin: client.origin)
        }
    }

    private func useInstruction(copy: Bool) async {
        guard let instruction else { return }
        let chosenProvider = provider
        await perform {
            try await revalidate()
            if copy {
                try NativeApplication.copy(instruction)
                notice = "Instruction copied."
            } else {
                try await NativeApplication.open(chosenProvider)
            }
        }
    }

    private func revalidate() async throws {
        try requireVisibleTarget()
        let fresh = try await NativeTicketTarget.read(target.ticket, using: client)
        try target.requireCurrent(NativeTicketTarget(id: target.ticket, record: fresh))
        try requireVisibleTarget()
    }

    private func requireVisibleTarget() throws {
        guard visible, let ticket = selected() else { throw WatchIssue.changed }
        try target.requireCurrent(NativeTicketTarget(id: target.ticket, record: ticket))
    }

    private func perform(_ action: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        issue = nil
        notice = nil
        defer { busy = false }
        do { try await action() }
        catch let error as NativeApplication.Issue { issue = error.localizedDescription }
        catch { issue = ownerIssue(error) }
    }
}
