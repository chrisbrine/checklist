import ChecklistMedia
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

extension IntakeVisit {
    /// The transport removes only an unconfirmed, idle command after proving
    /// absence. A terminal record or another window's command must stay blocked.
    func resolveAbsence(_ record: IntakePending, arguments: Data) async throws -> AdminSnapshot {
        try await validate()
        if try await hasPending(includeUploads: true) { return try waiting() }
        let body = try JSONDecoder().decode(WatchValue.self, from: arguments)
        guard body["project_id"].string.opaqueID == api.project.opaqueID else { throw WatchIssue.changed }
        try await home(type: record.check.type?.id, round: record.check.round?.id)
        if let intake = record.check.intake, let round = record.check.round {
            try await direct(round.id)
            try await loadPlan(intake.id)
        } else if try await reopenEditor(record, body: body) {
            try await restoreOriginalDraft(record)
        }
        return try show(.stale, "The server has no record of this change. Check the refreshed values before submitting again.")
    }

    private func reopenEditor(_ record: IntakePending, body: WatchValue) async throws -> Bool {
        switch record.effect {
        case .item, .preview:
            try await direct(record.subject)
            try await editor(record.effect == .item ? .item : .source)
            if record.effect == .preview { try await restoreSource(body) }
        case .round, .reviseType:
            guard state.type["id"].string.opaqueID == record.subject.opaqueID, state.type["state"].string != "retired"
            else { return false }
            try await editor(record.effect == .round ? .round : .type)
        case .createType: try await editor(.type, creating: true)
        case .starter:
            try await editor(.starter, creating: true)
            guard let starter = MediaStarter.allCases.first(where: { $0.wireID == record.subject }) else { return false }
            state.starter = starter
            try await restore()
        default: return false
        }
        return true
    }

    private func restoreSource(_ body: WatchValue) async throws {
        if body["sources"] != .null { state.input = .files }
        else if body["tsv"] != .null { state.input = .tsv }
        state.fields = [:]
        try await restore()
    }

    private func restoreOriginalDraft(_ record: IntakePending) async throws {
        guard let scope, let digest = record.draftDigest, state.savedDraft == nil else { return }
        let client = api.client
        let target = try state.editor(project: api.project)
        let data = try await client.draftSnapshot(record.editor, in: scope).data
        try await validate()
        guard let data, data.ownerDigest == digest, target != record.editor else { return }
        if try await client.replaceIntakeDraft(data, at: target, in: scope, matching: nil) {
            try await validate()
            _ = try await client.replaceIntakeDraft(nil, at: record.editor, in: scope, matching: digest)
        }
        try await restore()
    }
}
