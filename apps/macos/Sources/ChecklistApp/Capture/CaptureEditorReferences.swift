import ChecklistFileReferences
import ChecklistTransport
import Foundation

extension CaptureEditor {
    func chooseReference(_ pick: @MainActor () async -> URL?) async {
        guard canEdit, !draft.project.isEmpty else { return }
        guard draft.attachmentCount < 20 else { report(CaptureInputError.tooManyFiles); return }
        let project = draft.project
        let identity = draft.identity
        busy = true
        defer { busy = false }
        issue = nil
        do {
            let workspace = try await CaptureWorkspace.read(project, using: client)
            try Task.checkCancellation()
            guard let url = await pick() else { return }
            let selection = try await CaptureReference.select(url, in: workspace)
            try await selection.verify(project: project, using: client)
            guard draft.identity == identity, draft.project == project else { throw ClientError.stale }
            let before = draft.references
            draft.references = (before ?? []) + [selection]
            do { try await save() }
            catch { draft.references = before; throw error }
        } catch { report(error) }
    }

    var canRemoveReference: Bool { canEdit || (!busy && draft.created != nil) }

    func removeReference(_ reference: CaptureReference) async {
        guard canRemoveReference, draft.references?.contains(reference) == true else { return }
        busy = true
        defer { busy = false }
        let before = draft.references
        do {
            guard try await client.featureCommand(for: reference.feature) == nil else {
                issue = "Check the pending link before removing it."
                return
            }
            draft.references?.removeAll { $0.id == reference.id }
            try await save()
            issue = nil
        } catch {
            draft.references = before
            report(error)
        }
    }

    func publishReferences(_ ticket: WatchID) async throws -> Bool {
        try await finishReference()
        while let reference = draft.references?.first {
            try Task.checkCancellation()
            guard let revision = draft.created?.revision else { throw ClientError.stale }
            let result = try await reference.send(to: ticket, revision: revision, using: references)
            guard case let .committed(command, _) = result else {
                issue = "The link is pending. Check again to continue the same request."
                return false
            }
            draft.references?.removeFirst()
            draft.settledReference = .init(feature: reference.feature, command: command)
            try await finishReference()
        }
        return true
    }

    private func finishReference() async throws {
        guard let settled = draft.settledReference else { return }
        // Make the queue advance durable before retiring the transport receipt.
        try await save()
        if try await client.featureCommand(for: settled.feature) != nil {
            try await client.retireFeature(settled.feature, commandID: settled.command)
        }
        draft.settledReference = nil
        try await save()
    }
}
