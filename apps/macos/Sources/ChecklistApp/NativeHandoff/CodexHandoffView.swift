import AppKit
import ChecklistTransport
import SwiftUI

struct CodexHandoffView: View {
    let id: WatchID
    let model: WatchModel

    var body: some View {
        if let client = model.client, let handoff = selectedCodexHandoff(id, in: model) {
            CodexHandoffPanel(handoff: handoff, model: model, client: client)
                .id(handoff.target).id(ObjectIdentifier(client))
        }
    }
}

@MainActor private func selectedCodexHandoff(_ id: WatchID, in model: WatchModel) -> CodexHandoff? {
    guard model.status == .current, model.navigation.current?.destination == .ticket(id),
          let record = model.detail.value?.primary else { return nil }
    return CodexHandoff(id: id, record: record)
}

private struct CodexHandoffPanel: View {
    let handoff: CodexHandoff
    let model: WatchModel
    let client: ChecklistClient

    @State private var visible = false
    @State private var busy = false
    @State private var pending: String?
    @State private var draft: CodexComposerDraft?
    @State private var opened: UUID?
    @State private var issue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(handoff.target.failure.label).foregroundStyle(.secondary)
            if let receipt = handoff.sendReceipt {
                LabeledContent("Codex owner Send receipt", value: receipt.id.uuidString.lowercased())
                    .textSelection(.enabled)
            } else if let pending {
                Button("Recover Codex preparation") { Task { await recover(pending) } }.disabled(busy)
            } else if let draft {
                Text(draft.prompt).textSelection(.enabled)
                Button("Open Codex draft") { Task { await open(draft) } }.disabled(busy)
                Text(opened == draft.preparation ? "Draft opened. Press Send in Codex." : "Press Send in Codex when the draft opens.")
                    .foregroundStyle(.secondary)
            } else {
                Button("Prepare Codex draft") { Task { await prepare() } }.disabled(busy)
            }
            if let issue { Text(issue).foregroundStyle(.secondary) }
        }
        .onAppear { visible = true }
        .onDisappear { visible = false }
        .task { await restore() }
    }

    private var target: CodexHandoff.Target { handoff.target }
    private var journalScope: DraftScope { target.journalScope }
    private var current: CodexHandoff? {
        guard visible, model.client === client else { return nil }
        return selectedCodexHandoff(target.ticket, in: model)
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
        catch { issue = agentActionIssue(error) }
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
        } catch { issue = agentActionIssue(error) }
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
            issue = agentActionIssue(error)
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

    private func open(_ draft: CodexComposerDraft) async {
        guard !busy else { return }
        busy = true
        issue = nil
        defer { busy = false }
        do {
            try draft.target.requireCurrent(current)
            let id = draft.target.ticket
            let record = try await AgentTicket.read(id, using: client)
            try draft.target.requireCurrent(CodexHandoff(id: id, record: record))
            let url = try draft.url(for: current)
            guard let app = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.openai.codex") else {
                issue = "Codex is unavailable on this Mac. You can copy the draft."
                return
            }
            do {
                _ = try await NSWorkspace.shared.open([url], withApplicationAt: app, configuration: .init())
                opened = draft.preparation
            } catch { issue = "Codex could not open the draft. You can retry or copy it." }
        } catch { issue = agentActionIssue(error) }
    }
}
