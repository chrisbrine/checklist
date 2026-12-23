import ChecklistOwner
import ChecklistTransport
import Foundation
import SwiftUI

@MainActor package enum StoredMediaDecisions {
    struct Key: Hashable {
        let installation: InstallationScope
        let round: WatchID

        var draft: DraftScope {
            .init(projectID: round.project, form: "media:local-decisions:" + Data(round.id.utf8).ownerDigest)
        }
    }

    private struct Write {
        let id = UUID()
        let task: Task<Void, Error>
    }

    private static var writes: [Key: Write] = [:]
    package static let hooks = MediaDecisionDraftHooks(editor: editor, read: read)

    package static func read(_ client: ChecklistClient, _ round: WatchID) async throws -> [OpaqueID: WatchValue] {
        try await rows(client, key: Key(installation: client.currentProjectScope(round.project), round: round))
    }

    package static func editor(_ input: MediaDecisionDraftInput) -> AnyView {
        AnyView(Editor(input: input))
    }

    fileprivate static func rows(_ client: ChecklistClient, key: Key) async throws -> [OpaqueID: WatchValue] {
        let before = writes[key]
        try await before?.task.value
        let data = try await client.draft(for: key.draft)
        guard try await client.currentProjectScope(key.round.project) == key.installation,
              writes[key]?.id == before?.id else { throw ClientError.stale }
        return try decoded(data)
    }

    static func queue(
        _ client: ChecklistClient, key: Key, item: OpaqueID, value: WatchValue, committed: Bool
    ) -> Task<Void, Error> {
        let previous = writes[key]?.task
        let task = Task {
            _ = await previous?.result
            guard try await client.currentProjectScope(key.round.project) == key.installation else { throw ClientError.stale }
            try await client.updateDraft(key.draft) { data in
                var rows = try decoded(data)
                if committed, rows[item] != value { return data }
                let empty = value["note"].string?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty != false &&
                    value["winner_id"].string?.isEmpty != false
                rows[item] = empty || committed ? nil : value
                return rows.isEmpty ? nil : try JSONEncoder().encode(rows)
            }
        }
        writes[key] = Write(task: task)
        return task
    }

    private nonisolated static func decoded(_ data: Data?) throws -> [OpaqueID: WatchValue] {
        try data.map { try JSONDecoder().decode([OpaqueID: WatchValue].self, from: $0) } ?? [:]
    }
}

private struct Editor: View {
    let input: MediaDecisionDraftInput
    @State private var loaded: WatchValue?
    @State private var key: StoredMediaDecisions.Key?
    @State private var issue: String?
    /// The note as this view last read or saved it. Another one is the owner's typing that no read may replace.
    @State private var known = ""

    var body: some View {
        Color.clear.frame(height: 0).overlay(alignment: .bottom) {
            if let issue { Text(issue).padding(6).background(.regularMaterial) }
        }
        .allowsHitTesting(false)
        .task(id: Visit(fence: input.fence, visit: input.visit)) { await restore() }
        .onChange(of: draft) { _, latest in save(latest) }
        .onChange(of: input.committed) { _, committed in if committed { save(draft) } }
    }

    private struct Visit: Equatable {
        let fence: WatchValue?
        let visit: UUID?
    }

    private var target: WatchValue { input.fence?["items"].array.first ?? .null }

    private var draft: WatchValue {
        .object(["target_id": target["target_id"], "review_basis_signature": target["review_basis_signature"],
                 "note": .string(input.note.wrappedValue), "winner_id": .string(input.winner.wrappedValue)])
    }

    private func restore() async {
        let opening = draft
        loaded = nil
        key = nil
        issue = nil
        guard let fence = input.fence, let round = fence["round_id"].string else { return }
        do {
            let scope = try await input.client.currentProjectScope(input.item.project)
            let locator = StoredMediaDecisions.Key(installation: scope, round: .init(input.item.project, round))
            let saved = try await StoredMediaDecisions.rows(input.client, key: locator)[input.item.id.opaqueID]
            try Task.checkCancellation()
            let edited = opening != draft || known != input.note.wrappedValue
            if let saved, !edited { apply(saved, over: opening) }
            key = locator
            loaded = fence
            known = input.note.wrappedValue
            if edited { save(draft) }
        } catch is CancellationError {} catch {
            if !Task.isCancelled { issue = ownerIssue(error) }
        }
    }

    private func apply(_ saved: WatchValue, over opening: WatchValue) {
        input.note.wrappedValue = saved["note"].string ?? ""
        if opening["target_id"] == saved["target_id"], opening["review_basis_signature"] == saved["review_basis_signature"] {
            input.winner.wrappedValue = saved["winner_id"].string ?? ""
        }
    }

    private func save(_ value: WatchValue) {
        guard let key, let loaded, loaded == input.fence else { return }
        known = value["note"].string ?? ""
        let write = StoredMediaDecisions.queue(input.client, key: key, item: input.item.id.opaqueID,
                                               value: value, committed: input.committed)
        Task {
            do { try await write.value; issue = nil }
            catch { issue = ownerIssue(error) }
        }
    }
}
