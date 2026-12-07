import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct CodexHandoffPanel: View {
    let handoff: CodexHandoff
    let client: ChecklistClient
    let selected: @MainActor () -> WatchValue?

    @State private var visible = false
    @State private var busy = false
    @State private var pending: String?
    @State private var draft: CodexComposerDraft?
    @State private var opened: UUID?
    @State private var issue: String?
    @State private var copied = false

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.row) {
            Text("Codex continuation").checklistFont(.captionStrong)
            Text(handoff.target.failure.label).checklistFont(.callout).foregroundStyle(.secondary)
            if let receipt = handoff.sendReceipt {
                sentReceipt(receipt)
            } else if let pending {
                Button("Recover Codex preparation") { Task { await recover(pending) } }.disabled(busy)
            } else if let draft {
                prepared(draft)
            } else {
                Button("Prepare Codex draft") { Task { await prepare() } }.disabled(busy)
            }
            if let issue { Text(issue).checklistFont(.caption).foregroundStyle(.secondary) }
        }
        .checklistCard(padding: Spacing.control)
        .onAppear { visible = true }
        .onDisappear { visible = false }
        .task { await restore() }
    }

    private var target: CodexHandoff.Target { handoff.target }
    private var journalScope: DraftScope { target.journalScope }
    private var current: CodexHandoff? {
        guard visible, let record = selected() else { return nil }
        return CodexHandoff(id: target.ticket, record: record)
    }

    private func action() throws -> OwnerAction {
        try target.action(using: client) {
            (try? target.requireCurrent(current)) != nil
        }
    }

    private func restore() async {
        guard !busy, handoff.sendReceipt == nil else { return }
        busy = true
        defer { busy = false }
        do { pending = try await client.featureCommand(for: journalScope)?.id }
        catch { issue = ownerIssue(error) }
    }

    private func prepare() async {
        guard !busy, pending == nil else { return }
        busy = true
        issue = nil
        defer { busy = false }
        do {
            pending = try await client.featureCommand(for: journalScope)?.id
            guard pending == nil else { return }
            let result = try await action().send(using: client, scope: client.currentScope(), feature: .init(scope: journalScope))
            try await show(result)
        } catch { issue = ownerIssue(error) }
    }

    private func recover(_ command: String) async {
        guard !busy else { return }
        busy = true
        issue = nil
        defer { busy = false }
        do {
            try target.requireCurrent(current)
            let result = try await action().retry(command, using: client, scope: client.currentScope(), feature: journalScope)
            try await show(result)
        } catch {
            issue = ownerIssue(error)
            pending = try? await client.featureCommand(for: journalScope)?.id
        }
    }

    private func show(_ result: OwnerResult) async throws {
        pending = result.id
        guard case .committed(let id, _) = result else {
            issue = "Codex preparation is pending. Recover the original result."
            return
        }
        try await client.retireFeature(journalScope, commandID: id)
        pending = nil
        try target.requireCurrent(current)
        draft = try CodexComposerDraft(result: result, target: target, origin: client.origin)
        opened = nil
    }

    private func prepared(_ draft: CodexComposerDraft) -> some View {
        VStack(alignment: .leading, spacing: Spacing.row) {
            ScrollView {
                Text(draft.prompt).textSelection(.enabled).checklistFont(.codeCallout)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 155)
            draftButtons(draft)
            Text(opened == draft.preparation ? "Draft opened. Press Send in Codex." : "Press Send in Codex when the draft opens.")
                .checklistFont(.caption).foregroundStyle(.secondary)
        }
    }

    private func draftButtons(_ draft: CodexComposerDraft) -> some View {
        HStack {
            Button(copied ? "Copied" : "Copy instruction") { Task { await use(draft, copy: true) } }
            Button("Open Codex draft") { Task { await use(draft, copy: false) } }
        }.disabled(busy)
    }

    private func sentReceipt(_ receipt: CodexHandoff.SendReceipt) -> some View {
        VStack(alignment: .leading, spacing: Spacing.row) {
            LabeledContent("Codex owner Send receipt", value: receipt.id.uuidString.lowercased())
                .checklistFont(.caption).textSelection(.enabled)
            Button("Open verified Codex conversation") { Task { await openConversation(receipt) } }.disabled(busy)
        }
    }

    private func use(_ draft: CodexComposerDraft, copy: Bool) async {
        await perform {
            try draft.target.requireCurrent(current)
            let fresh = try await readHandoff()
            try draft.target.requireCurrent(fresh)
            if copy {
                try NativeApplication.copy(draft.instruction(for: current))
                copied = true
            } else {
                try await NativeApplication.open(.codex, link: draft.url(for: current))
                opened = draft.preparation
            }
        }
    }

    private func openConversation(_ receipt: CodexHandoff.SendReceipt) async {
        await perform {
            guard current?.sendReceipt == receipt else { throw WatchIssue.changed }
            let fresh = try await readHandoff()
            guard fresh.target == target, current?.target == target, current?.sendReceipt == receipt else {
                throw WatchIssue.changed
            }
            try await NativeApplication.open(.codex, link: fresh.sentThreadURL(for: receipt))
        }
    }

    private func readHandoff() async throws -> CodexHandoff {
        let id = target.ticket
        let record = try await NativeTicketTarget.read(id, using: client)
        guard let handoff = CodexHandoff(id: id, record: record) else { throw WatchIssue.changed }
        return handoff
    }

    private func perform(_ action: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        issue = nil
        copied = false
        defer { busy = false }
        do { try await action() }
        catch let error as NativeApplication.Issue { issue = error.localizedDescription }
        catch { issue = ownerIssue(error) }
    }
}
